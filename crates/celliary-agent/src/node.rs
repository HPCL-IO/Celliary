use crate::clock::{ClockPolicy, ClockRepair, median, offset_from_peers};
use crate::probe::Probe;
use crate::runner::{Runner, UnitSpec};
use crate::transport::Transport;
use crate::wire::{Call, Envelope, NodeError, Pong, ReportsQuery};
use crate::workload::{self, Allocations, Workloads};
use async_trait::async_trait;
use celliary_cell::{
    Demand, Lease, Memory, Placement, PlanInput, Policy, demands_from_state, place, plan,
};
use celliary_core::crypto::KeyPair;
use celliary_core::*;
use celliary_duty::{AppSlot, Duty, DutyCall, DutyCtx, DutyError, NodeHandle, SecretStore};
use celliary_journal::{Journal, SyncRequest, SyncResponse, WriteError};
use celliary_panel::Reports;
use futures::future::join_all;
use parking_lot::{Mutex, RwLock};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

pub const ALLOCATIONS_KEY: &str = "agent/allocations";
const SYNC_ROUNDS: usize = 4;
const OTHER_CELL_PEERS: usize = 2;
const CLOCK_SAMPLES: usize = 5;
pub const OVERLAY_FALLBACK_MS: u64 = 60_000;
const ICMP_TIMEOUT_MS: u64 = 1_000;
pub const ENVOY_UNIT: &str = "celliary-envoy";
pub const ENVOY_IMAGE: &str = "docker.io/envoyproxy/envoy:distroless-v1.39.6";
pub const ENVOY_ADMIN: &str = "127.0.0.1:9901";
const ENVOY_DIR_INSIDE: &str = "/etc/celliary-envoy";

pub fn envoy_unit(host_dir: &std::path::Path) -> String {
    format!(
        "[Unit]\nDescription=Celliary Envoy\nAfter=network-online.target\n\n[Container]\nImage={ENVOY_IMAGE}\nContainerName={ENVOY_UNIT}\nNetwork=host\nVolume={}:{ENVOY_DIR_INSIDE}:ro,Z\nExec=-c {ENVOY_DIR_INSIDE}/{} --log-level warn\nLabel=celliary.system=envoy\n\n[Service]\nRestart=always\n\n[Install]\nWantedBy=multi-user.target\n",
        host_dir.display(),
        celliary_net::BOOTSTRAP_FILE
    )
}

pub fn estimate_offset(samples: &std::collections::VecDeque<(f64, i64)>) -> Option<i64> {
    let (rtt, offset) = samples.iter().min_by(|a, b| a.0.total_cmp(&b.0))?;
    let bound = (rtt / 2.0).ceil() as i64;
    Some(offset.signum() * (offset.abs() - bound).max(0))
}

#[async_trait]
pub trait Telemetry: Send + Sync {
    async fn push(&self, report: &ServerReport, state: &CombState) -> Result<(), String>;
}

#[derive(Clone, Debug, Default)]
pub struct NodeSettings {
    pub bootstrap: Vec<String>,
    pub data_dir: Option<PathBuf>,
    pub apply_firewall: bool,
    pub repair_clock: bool,
    pub probe_health: bool,
    pub plan: Policy,
    pub clock: ClockPolicy,
    pub listen_ip: Option<IpAddr>,
    pub simulated: bool,
    pub no_resource_limits: bool,
    pub overlay: bool,
}

pub struct NodeParts {
    pub duties: Vec<Arc<dyn Duty>>,
    pub journal: Arc<Journal>,
    pub key: KeyPair,
    pub transport: Arc<dyn Transport>,
    pub probe: Arc<dyn Probe>,
    pub runner: Arc<dyn Runner>,
    pub lease: Option<Arc<dyn Lease>>,
    pub telemetry: Option<Arc<dyn Telemetry>>,
    pub settings: NodeSettings,
}

#[derive(Default)]
struct NodeMemory {
    plan: Memory,
    seen: BTreeMap<ServerId, u64>,
    rtt: BTreeMap<ServerId, f64>,
    samples: BTreeMap<ServerId, std::collections::VecDeque<(f64, i64)>>,
    clock: ClockRepair,
    instances: Vec<InstanceReport>,
    errors: Vec<String>,
    tick: u64,
    envoy: Option<String>,
    envoy_started: bool,
    firewall: Option<String>,
    allocations: Option<String>,
    controller: bool,
    duty_runs: BTreeMap<&'static str, u64>,
    services: BTreeMap<&'static str, Vec<ServiceReport>>,
    duty_errors: BTreeMap<&'static str, Vec<String>>,
    overlay_fail: BTreeMap<ServerId, u64>,
    self_fail: Option<u64>,
}

#[derive(Default)]
pub struct DrainState {
    draining: std::sync::atomic::AtomicBool,
    released: std::sync::atomic::AtomicBool,
    busy: std::sync::atomic::AtomicBool,
}

impl DrainState {
    pub fn draining(&self) -> bool {
        self.draining.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn released(&self) -> bool {
        self.released.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl celliary_duty::Drain for DrainState {
    fn start(&self) {
        self.released
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.draining
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn done(&self) -> bool {
        self.draining() && self.released() && !self.busy.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn stop(&self) {
        self.draining
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.released
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

pub struct Node {
    pub journal: Arc<Journal>,
    pub server: ServerId,
    pub cell: CellId,
    pub reports: Reports,
    key: KeyPair,
    transport: Arc<dyn Transport>,
    probe: Arc<dyn Probe>,
    runner: Arc<dyn Runner>,
    lease: Option<Arc<dyn Lease>>,
    telemetry: Option<Arc<dyn Telemetry>>,
    settings: NodeSettings,
    mem: Mutex<NodeMemory>,
    workloads: tokio::sync::Mutex<Workloads>,
    duties: Vec<Arc<dyn Duty>>,
    secrets: Option<Arc<dyn SecretStore>>,
    me: std::sync::Weak<Node>,
    drain: Arc<DrainState>,
}

#[derive(Clone, Debug)]
struct Peer {
    id: ServerId,
    cell: CellId,
    address: String,
    direct: String,
    via_overlay: bool,
    overlay: Option<String>,
}

struct Routes {
    book: celliary_net::overlay::NodeBook,
    on: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GossipOutcome {
    pub reached: usize,
    pub failed: usize,
    pub added: usize,
}

impl Node {
    pub fn new(parts: NodeParts) -> Result<Arc<Self>, String> {
        let (server, cell) = parts
            .journal
            .identity()
            .ok_or("the journal has no identity")?;
        let alloc = parts
            .journal
            .store()
            .meta_get(ALLOCATIONS_KEY)
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<Allocations>(&b).ok())
            .unwrap_or_default();
        let mut workloads = Workloads::new(alloc);
        workloads.listen_ip = parts.settings.listen_ip;
        workloads.no_limits = parts.settings.no_resource_limits;
        let secrets = parts.duties.iter().find_map(|d| d.secret_store());
        Ok(Arc::new_cyclic(|me| Self {
            duties: parts.duties,
            secrets,
            me: me.clone(),
            journal: parts.journal,
            server,
            cell,
            reports: Arc::new(RwLock::new(BTreeMap::new())),
            key: parts.key,
            transport: parts.transport,
            probe: parts.probe,
            runner: parts.runner,
            lease: parts.lease,
            telemetry: parts.telemetry,
            settings: parts.settings,
            mem: Mutex::new(NodeMemory::default()),
            workloads: tokio::sync::Mutex::new(workloads),
            drain: Arc::new(DrainState::default()),
        }))
    }

    pub fn draining(&self) -> bool {
        self.drain.draining()
    }

    pub fn now(&self) -> u64 {
        self.journal.clock().physical_ms()
    }

    pub fn key(&self) -> &KeyPair {
        &self.key
    }

    pub fn settings(&self) -> &NodeSettings {
        &self.settings
    }

    pub fn is_controller(&self) -> bool {
        self.mem.lock().controller
    }

    pub fn clock_report(&self) -> ClockReport {
        self.mem.lock().clock.report.clone()
    }

    pub fn seal<T: serde::Serialize>(&self, call: Call, body: &T) -> Envelope {
        Envelope::seal(call, &self.server, &self.key, self.now(), body)
    }

    pub async fn handle(&self, env: Envelope) -> Result<Vec<u8>, NodeError> {
        let now = self.now();
        self.journal.with_state(|s| env.open(s, now).map(|_| ()))?;
        let json = |v: &dyn erased::Json| v.to_json();
        match env.call {
            Call::Sync => {
                let req: SyncRequest = env.parse()?;
                if req.from != env.from {
                    return Err(NodeError::Forbidden(
                        "sync request names another server".into(),
                    ));
                }
                let resp = self
                    .journal
                    .handle_sync(req, now)
                    .map_err(|e| NodeError::Internal(e.to_string()))?;
                Ok(json(&resp))
            }
            Call::Report => {
                let report: ServerReport = env.parse()?;
                if report.server != env.from {
                    return Err(NodeError::Forbidden("report of another server".into()));
                }
                self.reports.write().insert(report.server.clone(), report);
                Ok(b"{}".to_vec())
            }
            Call::Reports => {
                let q: ReportsQuery = env.parse()?;
                let list: BTreeMap<ServerId, ServerReport> = self
                    .reports
                    .read()
                    .iter()
                    .filter(|(_, r)| r.cell == q.cell)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                Ok(json(&list))
            }
            Call::Duty => {
                let call: DutyCall = env.parse()?;
                let from = self
                    .journal
                    .with_state(|s| s.servers.get(&env.from).cloned())
                    .ok_or_else(|| NodeError::Unknown(env.from.clone()))?;
                let duty = self
                    .duties
                    .iter()
                    .find(|d| d.name() == call.duty)
                    .ok_or_else(|| NodeError::NotFound(format!("duty {}", call.duty)))?;
                duty.handle(self, &from, &call.call, &call.body)
                    .await
                    .map_err(|e| match e {
                        DutyError::NotFound(m) => NodeError::NotFound(m),
                        DutyError::Forbidden(m) => NodeError::Forbidden(m),
                        DutyError::BadRequest(m) => NodeError::BadRequest(m),
                        DutyError::Failed(m) => NodeError::Internal(m),
                    })
            }
            Call::Ping => Ok(json(&Pong {
                server: self.server.clone(),
                cell: self.cell.clone(),
                wall_ms: now,
                version: env!("CARGO_PKG_VERSION").to_string(),
                entries: self.journal.len(),
            })),
        }
    }

    fn routes(&self, state: &CombState, now: u64) -> Routes {
        let me_ready = state
            .servers
            .get(&self.server)
            .is_some_and(celliary_net::overlay::ready);
        let broken = self
            .mem
            .lock()
            .self_fail
            .is_some_and(|t| now.saturating_sub(t) >= OVERLAY_FALLBACK_MS);
        Routes {
            book: celliary_net::overlay::NodeBook::build(state),
            on: self.settings.overlay && me_ready && !broken,
        }
    }

    pub fn on_overlay(&self) -> bool {
        let state = self.journal.state();
        self.routes(&state, self.now()).on
    }

    fn peer(&self, s: &ServerInfo, routes: &Routes, now: u64) -> Peer {
        let overlay = (routes.on && celliary_net::overlay::ready(s))
            .then(|| routes.book.endpoint(s, crate::config::DEFAULT_AGENT_PORT))
            .flatten();
        let failing = self
            .mem
            .lock()
            .overlay_fail
            .get(&s.id)
            .is_some_and(|t| now.saturating_sub(*t) >= OVERLAY_FALLBACK_MS);
        let via_overlay = overlay.is_some() && !failing;
        Peer {
            id: s.id.clone(),
            cell: s.cell.clone(),
            address: match (&overlay, via_overlay) {
                (Some(o), true) => o.clone(),
                _ => s.address.clone(),
            },
            direct: s.address.clone(),
            via_overlay,
            overlay,
        }
    }

    fn note_overlay(&self, peer: &ServerId, ok: bool, now: u64) {
        let mut m = self.mem.lock();
        if ok {
            m.overlay_fail.remove(peer);
        } else {
            m.overlay_fail.entry(peer.clone()).or_insert(now);
        }
    }

    pub fn firewall_input(
        &self,
        state: &CombState,
        now: u64,
    ) -> Result<celliary_net::FirewallInput, String> {
        let mut input = celliary_net::FirewallInput::from_comb(state, &self.server)
            .map_err(|e| e.to_string())?;
        input.openings = self
            .duties
            .iter()
            .flat_map(|d| d.openings(state, &self.server))
            .collect();
        input.overlay = self.routes(state, now).on;
        for peer in self.overlay_fallbacks() {
            if let Some(ip) = state
                .servers
                .get(&peer)
                .and_then(|s| celliary_net::server_ip(s).ok())
            {
                input.bootstrap_peers.insert(ip);
            }
        }
        Ok(input)
    }

    pub fn overlay_fallbacks(&self) -> Vec<ServerId> {
        let now = self.now();
        self.mem
            .lock()
            .overlay_fail
            .iter()
            .filter(|(_, t)| now.saturating_sub(**t) >= OVERLAY_FALLBACK_MS)
            .map(|(s, _)| s.clone())
            .collect()
    }

    async fn call_peer(&self, peer: &Peer, env: Envelope) -> Result<Vec<u8>, NodeError> {
        let result = self.transport.call(&peer.address, env).await;
        if peer.via_overlay {
            let ok = !matches!(result, Err(NodeError::Unreachable(_)));
            self.note_overlay(&peer.id, ok, self.now());
        }
        result
    }

    async fn check_overlay(&self, state: &CombState, routes: &Routes) {
        if !self.settings.overlay {
            return;
        }
        let Some(me) = state.servers.get(&self.server) else {
            return;
        };
        if me.ziti.is_none() || me.state == ServerState::Removed {
            return;
        }
        let Some(endpoint) = routes.book.endpoint(me, crate::config::DEFAULT_AGENT_PORT) else {
            return;
        };
        let ok = match self
            .transport
            .call(&endpoint, self.seal(Call::Ping, &()))
            .await
        {
            Ok(bytes) => {
                serde_json::from_slice::<Pong>(&bytes).is_ok_and(|p| p.server == self.server)
            }
            Err(e) => {
                tracing::debug!(error = %e, "the node API does not answer over OpenZiti yet");
                false
            }
        };
        let now = self.now();
        {
            let mut m = self.mem.lock();
            if ok {
                m.self_fail = None;
            } else {
                m.self_fail.get_or_insert(now);
            }
        }
        if ok && !me.overlay {
            let draft = celliary_core::action::Draft::new(Action::OverlayReady {
                server: self.server.clone(),
            });
            if let Err(e) = self
                .journal
                .write(draft, Author::Node(self.server.clone()), now)
            {
                tracing::warn!(error = %e, "cannot record that this server is on OpenZiti");
            }
        }
    }

    fn peers(
        &self,
        state: &CombState,
        tick: u64,
        include_dead: bool,
        routes: &Routes,
        now: u64,
    ) -> Vec<Peer> {
        let usable = |s: &&ServerInfo| {
            s.id != self.server && s.state != ServerState::Removed && !s.address.is_empty()
        };
        let alive = |s: &&ServerInfo| include_dead || !matches!(s.state, ServerState::Dead { .. });
        let mut out: Vec<Peer> = state
            .servers
            .values()
            .filter(usable)
            .filter(alive)
            .filter(|s| s.cell == self.cell)
            .map(|s| self.peer(s, routes, now))
            .collect();
        let mut by_cell: BTreeMap<&CellId, Vec<&ServerInfo>> = BTreeMap::new();
        for s in state
            .servers
            .values()
            .filter(usable)
            .filter(|s| s.cell != self.cell && !matches!(s.state, ServerState::Dead { .. }))
        {
            by_cell.entry(&s.cell).or_default().push(s);
        }
        for list in by_cell.values_mut() {
            list.sort_by_key(|s| (!s.has(Role::Voter), s.id.clone()));
            let n = list.len();
            let take = OTHER_CELL_PEERS.min(n);
            for i in 0..take {
                let s = list[(tick as usize + i) % n];
                out.push(self.peer(s, routes, now));
            }
        }
        out
    }

    async fn sync_with(&self, peer: &Peer) -> Result<usize, NodeError> {
        let mut added = 0;
        for _ in 0..SYNC_ROUNDS {
            let req = self
                .journal
                .sync_request(&peer.id)
                .ok_or_else(|| NodeError::Internal("no identity".into()))?;
            let bytes = self.call_peer(peer, self.seal(Call::Sync, &req)).await?;
            let resp: SyncResponse =
                serde_json::from_slice(&bytes).map_err(|e| NodeError::BadRequest(e.to_string()))?;
            let more = resp.more;
            added += self
                .journal
                .apply_response(resp, self.now())
                .map_err(|e| NodeError::Internal(e.to_string()))?
                .added;
            if !more {
                break;
            }
        }
        Ok(added)
    }

    async fn bootstrap(&self) -> GossipOutcome {
        let mut out = GossipOutcome::default();
        for address in &self.settings.bootstrap {
            let req = SyncRequest {
                from: self.server.clone(),
                cell: self.cell.clone(),
                vv: self.journal.vv(),
                entries: Vec::new(),
            };
            match self
                .transport
                .call(address, self.seal(Call::Sync, &req))
                .await
            {
                Ok(bytes) => match serde_json::from_slice::<SyncResponse>(&bytes) {
                    Ok(resp) => {
                        out.reached += 1;
                        out.added += self
                            .journal
                            .apply_response(resp, self.now())
                            .map(|r| r.added)
                            .unwrap_or(0);
                    }
                    Err(_) => out.failed += 1,
                },
                Err(e) => {
                    tracing::debug!(%address, error = %e, "bootstrap peer did not answer");
                    out.failed += 1;
                }
            }
        }
        out
    }

    pub async fn gossip(&self) -> GossipOutcome {
        let tick = {
            let mut m = self.mem.lock();
            m.tick += 1;
            m.tick
        };
        let state = self.journal.state();
        let routes = self.routes(&state, self.now());
        let peers = self.peers(&state, tick, tick % 5 == 0, &routes, self.now());
        if peers.is_empty() {
            return self.bootstrap().await;
        }
        let results = join_all(peers.iter().map(|p| self.sync_with(p))).await;
        let now = self.now();
        let mut out = GossipOutcome::default();
        for (p, r) in peers.iter().zip(results) {
            match r {
                Ok(n) => {
                    out.reached += 1;
                    out.added += n;
                }
                Err(e) => {
                    tracing::debug!(peer = %p.id, error = %e, "sync failed");
                    self.journal.note_failure(&p.id, &p.cell, now);
                    out.failed += 1;
                }
            }
        }
        if out.added > 0 || !self.journal.parked().is_empty() {
            let _ = self.journal.retry_parked(now);
        }
        out
    }

    pub async fn probe(&self) -> ServerReport {
        let state = self.journal.state();
        let tick = self.mem.lock().tick;
        let routes = self.routes(&state, self.now());
        self.check_overlay(&state, &routes).await;
        let routes = self.routes(&state, self.now());
        let peers = self.peers(&state, tick, true, &routes, self.now());
        let pings = join_all(peers.iter().map(|p| async move {
            if !p.via_overlay
                && let Some(endpoint) = &p.overlay
            {
                let back = self
                    .transport
                    .call(endpoint, self.seal(Call::Ping, &()))
                    .await
                    .is_ok();
                self.note_overlay(&p.id, back, self.now());
            }
            let icmp = async {
                match (
                    p.via_overlay,
                    p.direct.parse::<IpAddr>().ok().or_else(|| {
                        p.direct
                            .parse::<std::net::SocketAddr>()
                            .ok()
                            .map(|a| a.ip())
                    }),
                ) {
                    (true, Some(ip)) => {
                        crate::icmp::rtt_ms(ip, std::time::Duration::from_millis(ICMP_TIMEOUT_MS))
                            .await
                    }
                    _ => None,
                }
            };
            let call = async {
                let t0 = self.now();
                let r = self.call_peer(p, self.seal(Call::Ping, &())).await;
                let t2 = self.now();
                (t0, t2, r)
            };
            let ((t0, t2, r), direct) = futures::join!(call, icmp);
            (
                p,
                t0,
                t2,
                direct,
                r.ok().and_then(|b| serde_json::from_slice::<Pong>(&b).ok()),
            )
        }))
        .await;
        let now = self.now();
        let mut fresh_own: Vec<i64> = Vec::new();
        let mut other: BTreeMap<CellId, (f64, Vec<i64>)> = BTreeMap::new();
        {
            let mut m = self.mem.lock();
            for (p, t0, t2, direct, pong) in &pings {
                let Some(pong) = pong else { continue };
                if pong.server != p.id {
                    continue;
                }
                let call_rtt = t2.saturating_sub(*t0) as f64;
                let rtt = direct.unwrap_or(call_rtt);
                let raw = pong.wall_ms as i64 - ((*t0 + *t2) / 2) as i64;
                m.seen.insert(p.id.clone(), now);
                m.rtt.insert(p.id.clone(), rtt);
                let window = m.samples.entry(p.id.clone()).or_default();
                window.push_back((call_rtt, raw));
                while window.len() > CLOCK_SAMPLES {
                    window.pop_front();
                }
                let offset = estimate_offset(window).unwrap_or(raw);
                if p.cell == self.cell {
                    fresh_own.push(offset);
                } else {
                    let e = other
                        .entry(p.cell.clone())
                        .or_insert((f64::MAX, Vec::new()));
                    e.0 = e.0.min(rtt);
                    e.1.push(offset);
                }
            }
            let known: BTreeSet<&ServerId> = state.servers.keys().collect();
            m.overlay_fail.retain(|k, _| known.contains(k));
            m.seen.retain(|k, _| known.contains(k));
            m.rtt.retain(|k, _| known.contains(k));
            m.samples.retain(|k, _| known.contains(k));
        }
        let quarantined = state.servers.get(&self.server).is_some_and(|s| matches!(&s.state, ServerState::Quarantined { reason, .. } if reason.starts_with("clock")));
        let step = {
            let mut m = self.mem.lock();
            m.clock
                .update(
                    offset_from_peers(&fresh_own),
                    quarantined,
                    now,
                    &self.settings.clock,
                )
                .map(|s| (s.name, s.program, s.args))
        };
        let mut errors: Vec<String> = Vec::new();
        if let Some((name, program, args)) = step {
            if self.settings.repair_clock {
                if let Err(e) = self.runner.exec(program, args).await {
                    errors.push(format!("clock repair, {name}: {e}"));
                }
                if name == "check time sources" {
                    self.fall_back_to_cell_time(&state).await;
                }
            } else {
                errors.push(format!("clock is off; repair step due: {name}"));
            }
        }
        let clock = {
            let m = self.mem.lock();
            self.journal
                .set_clock_ok(m.clock.writes_allowed(&self.settings.clock));
            m.clock.report.clone()
        };
        let sample = self.probe.sample(now);
        let (seen, rtt, instances, mut errs, services) = {
            let m = self.mem.lock();
            (
                m.seen.clone(),
                m.rtt.clone(),
                m.instances.clone(),
                m.errors.clone(),
                m.services.values().flatten().cloned().collect::<Vec<_>>(),
            )
        };
        errs.extend(errors);
        let report = ServerReport {
            server: self.server.clone(),
            cell: self.cell.clone(),
            at_ms: now,
            version: env!("CARGO_PKG_VERSION").to_string(),
            observation: ServerObservation {
                clock_offset_ms: clock.offset_ms,
                ..sample.observation
            },
            net_in_bps: sample.net_in_bps,
            net_out_bps: sample.net_out_bps,
            seen,
            rtt_ms: rtt,
            cell_rtt_ms: other.iter().map(|(c, (r, _))| (c.clone(), *r)).collect(),
            cell_clock_offsets_ms: other
                .iter()
                .filter_map(|(c, (_, o))| median(o).map(|m| (c.clone(), m + clock.offset_ms)))
                .collect(),
            clock,
            instances,
            top: sample.top,
            errors: errs,
            services,
            draining: self.drain.draining(),
        };
        self.reports
            .write()
            .insert(self.server.clone(), report.clone());
        let voters: Vec<Peer> = state
            .cell_servers(&self.cell)
            .filter(|s| {
                s.id != self.server
                    && s.has(Role::Voter)
                    && s.state != ServerState::Removed
                    && !s.address.is_empty()
            })
            .map(|s| self.peer(s, &routes, now))
            .collect();
        let env = self.seal(Call::Report, &report);
        join_all(voters.iter().map(|v| self.call_peer(v, env.clone()))).await;
        if let Some(t) = &self.telemetry
            && let Err(e) = t.push(&report, &state).await
        {
            tracing::debug!(error = %e, "telemetry push failed");
        }
        report
    }

    async fn fall_back_to_cell_time(&self, state: &CombState) {
        let lines: Vec<String> = state
            .cell_servers(&self.cell)
            .filter(|s| s.id != self.server && s.state == ServerState::Active)
            .filter_map(|s| celliary_net::server_ip(s).ok())
            .map(|ip| format!("server {ip} iburst"))
            .collect();
        if lines.is_empty() {
            return;
        }
        let path = PathBuf::from("/etc/chrony/conf.d/celliary-cell.conf");
        if self
            .runner
            .write(&path, &(lines.join("\n") + "\n"))
            .await
            .is_ok()
        {
            let _ = self.runner.exec("chronyc", &["reload", "sources"]).await;
        }
    }

    fn elected(&self, state: &CombState, now: u64) -> bool {
        let seen = self.mem.lock().seen.clone();
        let dead_after = self.settings.plan.dead_after_ms;
        let draining: BTreeSet<ServerId> = self
            .reports
            .read()
            .values()
            .filter(|r| r.draining && now.saturating_sub(r.at_ms) <= dead_after)
            .map(|r| r.server.clone())
            .collect();
        state
            .cell_servers(&self.cell)
            .filter(|s| s.has(Role::Voter) && s.state == ServerState::Active)
            .filter(|s| !draining.contains(&s.id))
            .filter(|s| {
                s.id == self.server
                    || seen
                        .get(&s.id)
                        .is_some_and(|t| now.saturating_sub(*t) <= dead_after)
            })
            .map(|s| s.id.clone())
            .min()
            .is_some_and(|id| id == self.server)
    }

    pub async fn control(&self) -> Vec<Entry> {
        let now = self.now();
        if self.drain.draining() {
            if !self.drain.released() {
                if let Some(lease) = &self.lease
                    && let Err(e) = lease.release(self.server.as_str()).await
                {
                    tracing::warn!(error = %e, "cannot release the controller lease before the restart");
                }
                self.mem.lock().controller = false;
                self.drain
                    .released
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            return Vec::new();
        }
        let state = self.journal.state();
        let voter = state
            .servers
            .get(&self.server)
            .is_some_and(|s| s.has(Role::Voter) && s.state == ServerState::Active);
        let holder = voter
            && match &self.lease {
                Some(lease) => lease.hold(self.server.as_str(), now).await.unwrap_or(false),
                None => self.elected(&state, now),
            };
        self.mem.lock().controller = holder;
        if !holder {
            return Vec::new();
        }
        let reports: BTreeMap<ServerId, ServerReport> = {
            let all = self.reports.read();
            state
                .cell_servers(&self.cell)
                .filter_map(|s| all.get(&s.id).map(|r| (s.id.clone(), r.clone())))
                .collect()
        };
        let demands = demands_from_state(&state);
        let placement = place(&state, &demands);
        let split = self.journal.split_view(now);
        let unreachable: Vec<(CellId, Option<u64>)> = split
            .unreachable
            .iter()
            .map(|u| (u.cell.clone(), u.since_ms))
            .collect();
        let drafts = {
            let mut m = self.mem.lock();
            let input = PlanInput {
                state: &state,
                cell: &self.cell,
                reports: &reports,
                demands: &demands,
                placement: &placement,
                unreachable: &unreachable,
                now_ms: now,
            };
            plan(&input, &self.settings.plan, &mut m.plan)
        };
        let mut written = Vec::new();
        for d in drafts {
            let kind = d.action.kind();
            match self
                .journal
                .write(d, Author::Controller(self.cell.clone()), now)
            {
                Ok(e) => written.push(e),
                Err(WriteError::Rejected(reason)) => {
                    tracing::debug!(kind, %reason, "controller action rejected")
                }
                Err(e) => tracing::warn!(kind, error = %e, "controller action not written"),
            }
        }
        written
    }

    pub async fn apply(&self) -> Vec<String> {
        if self.drain.draining() && !self.settings.simulated {
            return Vec::new();
        }
        self.drain
            .busy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let out = self.apply_now().await;
        self.drain
            .busy
            .store(false, std::sync::atomic::Ordering::SeqCst);
        out
    }

    async fn apply_now(&self) -> Vec<String> {
        let now = self.now();
        let state = self.journal.state();
        let demands = demands_from_state(&state);
        let placement = place(&state, &demands);
        let (desired, mut errors) = workload::desired(
            &state,
            &self.server,
            &self.cell,
            &placement,
            &demands,
            &self.settings.plan.release,
        );
        let running = match self.runner.running().await {
            Ok(r) => r,
            Err(e) => {
                errors.push(format!("cannot list containers: {e}"));
                self.mem.lock().errors = errors.clone();
                return errors;
            }
        };
        let mut wl = self.workloads.lock().await;
        wl.book = celliary_net::book::port_book(&state);
        wl.extras = desired
            .iter()
            .map(|d| {
                let slot = AppSlot {
                    level: d.level.clone(),
                    app: d.app.clone(),
                    component: d.component.clone(),
                    version: d.version.clone(),
                };
                (
                    d.key(),
                    self.duties
                        .iter()
                        .flat_map(|x| x.container(&state, &self.server, &slot))
                        .collect(),
                )
            })
            .collect();
        let probes = if self.settings.probe_health {
            probe_health(&wl.health_targets(&desired)).await
        } else {
            BTreeMap::new()
        };
        let ops = wl.reconcile(
            &desired,
            &running,
            &probes,
            self.settings.plan.release.ready_timeout_ms,
            now,
        );
        for name in &ops.stop {
            if let Err(e) = self.runner.stop(name).await {
                errors.push(format!("cannot stop {name}: {e}"));
            }
        }
        for spec in &ops.start {
            if let Err(e) = self.runner.start(spec).await {
                errors.push(format!("cannot start {}: {e}", spec.name));
            }
        }
        errors.extend(ops.errors);
        let alloc = serde_json::to_string(&wl.alloc).unwrap_or_default();
        drop(wl);
        let changed_alloc = self.mem.lock().allocations.as_deref() != Some(alloc.as_str());
        if changed_alloc {
            if let Err(e) = self
                .journal
                .store()
                .meta_put(ALLOCATIONS_KEY, alloc.as_bytes())
            {
                errors.push(format!("cannot save port allocations: {e}"));
            }
            self.mem.lock().allocations = Some(alloc);
        }
        if let Some(dir) = &self.settings.data_dir {
            match (
                celliary_net::lds_json(&ops.routes),
                celliary_net::cds_json(&ops.routes),
            ) {
                (Ok(lds), Ok(cds)) => {
                    let both = format!("{lds}\n{cds}");
                    if self.mem.lock().envoy.as_deref() != Some(both.as_str()) {
                        let envoy = dir.join("envoy");
                        let a = self
                            .runner
                            .write(&envoy.join(celliary_net::CDS_FILE), &cds)
                            .await;
                        let b = self
                            .runner
                            .write(&envoy.join(celliary_net::LDS_FILE), &lds)
                            .await;
                        match a.and(b) {
                            Ok(()) => self.mem.lock().envoy = Some(both),
                            Err(e) => errors.push(format!("cannot write Envoy configuration: {e}")),
                        }
                    }
                    if !self.mem.lock().envoy_started {
                        let envoy = dir.join("envoy");
                        let admin = ENVOY_ADMIN.parse().expect("valid address");
                        let bootstrap = celliary_net::bootstrap_json(
                            self.server.as_str(),
                            self.cell.as_str(),
                            ENVOY_DIR_INSIDE,
                            admin,
                        );
                        let spec = UnitSpec {
                            name: ENVOY_UNIT.into(),
                            unit: envoy_unit(&envoy),
                            labels: BTreeMap::new(),
                        };
                        let started = match self
                            .runner
                            .write(&envoy.join(celliary_net::BOOTSTRAP_FILE), &bootstrap)
                            .await
                        {
                            Ok(()) => self.runner.start(&spec).await,
                            Err(e) => Err(e),
                        };
                        match started {
                            Ok(()) => self.mem.lock().envoy_started = true,
                            Err(e) => errors.push(format!("cannot start Envoy: {e}")),
                        }
                    }
                }
                (Err(e), _) | (_, Err(e)) => errors.push(format!("Envoy configuration: {e}")),
            }
            if self.settings.apply_firewall {
                match self.firewall_input(&state, now) {
                    Ok(input) => {
                        let rules = celliary_net::nft_ruleset(&input, now);
                        if self.mem.lock().firewall.as_deref() != Some(rules.as_str()) {
                            let path = dir.join("nft").join("celliary.nft");
                            let path_text = path.to_string_lossy().into_owned();
                            let applied = match self.runner.write(&path, &rules).await {
                                Ok(()) => self
                                    .runner
                                    .exec("nft", &["-f", &path_text])
                                    .await
                                    .map(|_| ()),
                                Err(e) => Err(e),
                            };
                            match applied {
                                Ok(()) => self.mem.lock().firewall = Some(rules),
                                Err(e) => errors.push(format!("cannot apply the firewall: {e}")),
                            }
                        }
                    }
                    Err(e) => errors.push(format!("firewall: {e}")),
                }
            }
        }
        errors.extend(self.run_duties(&state, &placement, &demands, now).await);
        let mut m = self.mem.lock();
        m.instances = ops.instances;
        m.errors = errors.clone();
        errors
    }

    async fn run_duties(
        &self,
        state: &CombState,
        placement: &Placement,
        demands: &[Demand],
        now: u64,
    ) -> Vec<String> {
        let due: Vec<Arc<dyn Duty>> = {
            let m = self.mem.lock();
            self.duties
                .iter()
                .filter(|d| {
                    m.duty_runs
                        .get(d.name())
                        .is_none_or(|t| now.saturating_sub(*t) >= d.every_ms())
                })
                .cloned()
                .collect()
        };
        if due.is_empty() {
            return self
                .mem
                .lock()
                .duty_errors
                .values()
                .flatten()
                .cloned()
                .collect();
        }
        let reports: BTreeMap<ServerId, ServerReport> = {
            let all = self.reports.read();
            state
                .cell_servers(&self.cell)
                .filter_map(|s| all.get(&s.id).map(|r| (s.id.clone(), r.clone())))
                .collect()
        };
        let split = self.journal.split_view(now);
        let unreachable: Vec<(CellId, Option<u64>)> = split
            .unreachable
            .iter()
            .map(|u| (u.cell.clone(), u.since_ms))
            .collect();
        let controller = self.is_controller();
        let ctx = DutyCtx {
            node: self,
            state,
            server: &self.server,
            cell: &self.cell,
            placement,
            demands,
            reports: &reports,
            unreachable: &unreachable,
            controller,
            now_ms: now,
        };
        for duty in due {
            let outcome = duty.tick(&ctx).await;
            let mut errors = outcome.errors;
            for d in outcome.drafts {
                if let Err(e) = self
                    .journal
                    .write(d, Author::Node(self.server.clone()), now)
                {
                    errors.push(format!("{}: entry not written: {e}", duty.name()));
                }
            }
            if controller {
                for d in outcome.controller_drafts {
                    if let Err(e) =
                        self.journal
                            .write(d, Author::Controller(self.cell.clone()), now)
                    {
                        errors.push(format!(
                            "{}: controller entry not written: {e}",
                            duty.name()
                        ));
                    }
                }
            }
            let mut m = self.mem.lock();
            m.duty_runs.insert(duty.name(), now);
            m.services.insert(duty.name(), outcome.services);
            m.duty_errors.insert(
                duty.name(),
                errors
                    .into_iter()
                    .map(|e| format!("{}: {e}", duty.name()))
                    .collect(),
            );
        }
        self.mem
            .lock()
            .duty_errors
            .values()
            .flatten()
            .cloned()
            .collect()
    }

    pub fn duties(&self) -> &[Arc<dyn Duty>] {
        &self.duties
    }

    pub async fn duty_local(
        &self,
        duty: &str,
        call: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, DutyError> {
        let d = self
            .duties
            .iter()
            .find(|d| d.name() == duty)
            .ok_or_else(|| DutyError::NotFound(format!("duty {duty}")))?;
        d.local(self, call, body).await
    }

    pub fn duty_routes(&self) -> Vec<axum::Router> {
        let Some(me) = self.me.upgrade() else {
            return Vec::new();
        };
        self.duties
            .iter()
            .filter_map(|d| d.routes(me.clone() as Arc<dyn NodeHandle>))
            .collect()
    }

    pub async fn remote_reports(&self, cell: &CellId) -> Option<BTreeMap<ServerId, ServerReport>> {
        if cell == &self.cell {
            return Some(
                self.reports
                    .read()
                    .iter()
                    .filter(|(_, r)| &r.cell == cell)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            );
        }
        let state = self.journal.state();
        let now = self.now();
        let routes = self.routes(&state, now);
        let mut voters: Vec<&ServerInfo> = state
            .cell_servers(cell)
            .filter(|s| {
                s.has(Role::Voter) && s.state == ServerState::Active && !s.address.is_empty()
            })
            .collect();
        voters.sort_by_key(|s| s.id.clone());
        for v in voters {
            let env = self.seal(Call::Reports, &ReportsQuery { cell: cell.clone() });
            let peer = self.peer(v, &routes, now);
            if let Ok(bytes) = self.call_peer(&peer, env).await
                && let Ok(list) = serde_json::from_slice(&bytes)
            {
                return Some(list);
            }
        }
        None
    }
}

async fn probe_health(targets: &[(String, u16, Option<String>)]) -> BTreeMap<String, bool> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .expect("http client");
    let checks = targets.iter().map(|(name, port, path)| {
        let client = client.clone();
        async move {
            let ok = match path {
                Some(path) => client
                    .get(format!("http://127.0.0.1:{port}{path}"))
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success()),
                None => tokio::net::TcpStream::connect(("127.0.0.1", *port))
                    .await
                    .is_ok(),
            };
            (name.clone(), ok)
        }
    });
    join_all(checks).await.into_iter().collect()
}

mod erased {
    pub trait Json {
        fn to_json(&self) -> Vec<u8>;
    }

    impl<T: serde::Serialize> Json for T {
        fn to_json(&self) -> Vec<u8> {
            serde_json::to_vec(self).expect("responses serialize")
        }
    }
}

pub struct NodeRemote(pub Arc<Node>);

#[async_trait]
impl celliary_panel::RemoteLive for NodeRemote {
    async fn reports_of(&self, cell: &CellId) -> Option<BTreeMap<ServerId, ServerReport>> {
        self.0.remote_reports(cell).await
    }
}

#[async_trait]
impl NodeHandle for Node {
    fn server(&self) -> ServerId {
        self.server.clone()
    }

    fn cell(&self) -> CellId {
        self.cell.clone()
    }

    fn now_ms(&self) -> u64 {
        self.now()
    }

    fn state(&self) -> CombState {
        self.journal.state()
    }

    fn is_controller(&self) -> bool {
        Node::is_controller(self)
    }

    fn key(&self) -> KeyPair {
        self.key.clone()
    }

    fn data_dir(&self) -> Option<PathBuf> {
        self.settings.data_dir.clone()
    }

    fn simulated(&self) -> bool {
        self.settings.simulated
    }

    fn runner(&self) -> Arc<dyn Runner> {
        self.runner.clone()
    }

    fn secrets(&self) -> Option<Arc<dyn SecretStore>> {
        self.secrets.clone()
    }

    fn reports(&self) -> BTreeMap<ServerId, ServerReport> {
        self.reports.read().clone()
    }

    fn drain(&self) -> Option<Arc<dyn celliary_duty::Drain>> {
        Some(self.drain.clone())
    }

    fn write(
        &self,
        draft: celliary_core::action::Draft,
        as_controller: bool,
    ) -> Result<Entry, String> {
        let author = if as_controller {
            Author::Controller(self.cell.clone())
        } else {
            Author::Node(self.server.clone())
        };
        self.journal
            .write(draft, author, self.now())
            .map_err(|e| e.to_string())
    }

    fn entries(&self, kinds: &[&str], limit: usize) -> Vec<Entry> {
        let mut out = self
            .journal
            .page(None, limit, |e| kinds.contains(&e.action.kind()));
        out.reverse();
        out
    }

    async fn call(
        &self,
        server: &ServerId,
        duty: &str,
        call: &str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        let state = self.journal.state();
        let info = state
            .servers
            .get(server)
            .ok_or_else(|| format!("unknown server {server}"))?;
        let now = self.now();
        let routes = self.routes(&state, now);
        let peer = self.peer(info, &routes, now);
        let req = DutyCall {
            duty: duty.to_string(),
            call: call.to_string(),
            body,
        };
        self.call_peer(&peer, self.seal(Call::Duty, &req))
            .await
            .map_err(|e| e.to_string())
    }
}

pub struct NodeToolsOf(pub Arc<Node>);

#[async_trait]
impl celliary_panel::NodeTools for NodeToolsOf {
    async fn duty(
        &self,
        duty: &str,
        call: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, (u16, String)> {
        self.0
            .duty_local(duty, call, body)
            .await
            .map_err(|e| match e {
                DutyError::NotFound(m) => (404, m),
                DutyError::Forbidden(m) => (403, m),
                DutyError::BadRequest(m) => (400, m),
                DutyError::Failed(m) => (502, m),
            })
    }

    async fn duty_at(
        &self,
        server: &ServerId,
        duty: &str,
        call: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, (u16, String)> {
        let bytes = serde_json::to_vec(&body).map_err(|e| (400, e.to_string()))?;
        let out = NodeHandle::call(&*self.0, server, duty, call, bytes)
            .await
            .map_err(|e| (502, format!("{server}: {e}")))?;
        serde_json::from_slice(&out).map_err(|e| (502, format!("{server}: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn the_offset_uses_the_fastest_sample_and_its_uncertainty() {
        let w: VecDeque<(f64, i64)> = VecDeque::from([(500.0, -256), (40.0, -30), (900.0, 400)]);
        assert_eq!(estimate_offset(&w), Some(-10));
        let w: VecDeque<(f64, i64)> = VecDeque::from([(2.0, 5_000)]);
        assert_eq!(estimate_offset(&w), Some(4_999));
        let w: VecDeque<(f64, i64)> = VecDeque::from([(600.0, -256)]);
        assert_eq!(estimate_offset(&w), Some(0));
        assert_eq!(estimate_offset(&VecDeque::new()), None);
    }
}
