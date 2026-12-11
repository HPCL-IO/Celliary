use async_trait::async_trait;
use celliary_agent::{
    Envelope, MemoryRunner, Node, NodeError, NodeParts, NodeSettings, StaticProbe, Transport,
};
use celliary_core::action::Draft;
use celliary_core::crypto::KeyPair;
use celliary_core::fixture::Fixture;
use celliary_core::hlc::{HlcClock, TimeSource};
use celliary_core::*;
use celliary_duty::Duty;
use celliary_journal::{Identity, Journal, JournalConfig, Store, WriteError};
use futures::future::join_all;
use parking_lot::RwLock;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

pub struct SimClock {
    base_ms: u64,
    start: tokio::time::Instant,
    skew_ms: AtomicI64,
}

impl SimClock {
    pub fn new(base_ms: u64) -> Self {
        Self {
            base_ms,
            start: tokio::time::Instant::now(),
            skew_ms: AtomicI64::new(0),
        }
    }

    pub fn set_skew(&self, ms: i64) {
        self.skew_ms.store(ms, Ordering::SeqCst);
    }

    pub fn skew(&self) -> i64 {
        self.skew_ms.load(Ordering::SeqCst)
    }

    pub fn true_ms(&self) -> u64 {
        self.base_ms + self.start.elapsed().as_millis() as u64
    }
}

impl TimeSource for SimClock {
    fn now_ms(&self) -> u64 {
        (self.true_ms() as i64 + self.skew()).max(0) as u64
    }
}

#[derive(Default)]
pub struct Net {
    nodes: RwLock<BTreeMap<String, (Arc<Node>, CellId)>>,
    latency: RwLock<BTreeMap<(CellId, CellId), u64>>,
    cuts: RwLock<BTreeSet<(CellId, CellId)>>,
    down: RwLock<BTreeSet<String>>,
    overlay: RwLock<BTreeSet<String>>,
    pub calls: AtomicU64,
    pub failures: AtomicU64,
    pub overlay_calls: AtomicU64,
}

fn pair(a: &CellId, b: &CellId) -> (CellId, CellId) {
    if a <= b {
        (a.clone(), b.clone())
    } else {
        (b.clone(), a.clone())
    }
}

impl Net {
    pub fn set_latency(&self, a: &CellId, b: &CellId, rtt_ms: u64) {
        self.latency.write().insert(pair(a, b), rtt_ms);
    }

    fn rtt(&self, a: &CellId, b: &CellId) -> u64 {
        self.latency
            .read()
            .get(&pair(a, b))
            .copied()
            .unwrap_or(if a == b { 1 } else { 40 })
    }

    pub fn cut(&self, a: &CellId, b: &CellId) {
        self.cuts.write().insert(pair(a, b));
    }

    pub fn heal(&self, a: &CellId, b: &CellId) {
        self.cuts.write().remove(&pair(a, b));
    }

    pub fn heal_all(&self) {
        self.cuts.write().clear();
    }

    pub fn alias_overlay(&self, endpoint: &str, address: &str) {
        let target = self.nodes.read().get(address).cloned();
        if let Some(target) = target {
            self.nodes.write().insert(endpoint.to_string(), target);
            self.overlay.write().insert(endpoint.to_string());
        }
    }

    pub fn set_down(&self, address: &str, down: bool) {
        if down {
            self.down.write().insert(address.to_string());
        } else {
            self.down.write().remove(address);
        }
    }

    fn reachable(&self, from: &str, from_cell: &CellId, to: &str, to_cell: &CellId) -> bool {
        let down = self.down.read();
        !down.contains(from)
            && !down.contains(to)
            && !self.cuts.read().contains(&pair(from_cell, to_cell))
    }
}

pub struct MemTransport {
    net: Arc<Net>,
    address: String,
    cell: CellId,
}

#[async_trait]
impl Transport for MemTransport {
    async fn call(&self, address: &str, envelope: Envelope) -> Result<Vec<u8>, NodeError> {
        self.net.calls.fetch_add(1, Ordering::Relaxed);
        if self.net.overlay.read().contains(address) {
            self.net.overlay_calls.fetch_add(1, Ordering::Relaxed);
        }
        let target = self.net.nodes.read().get(address).cloned();
        let Some((node, cell)) = target else {
            self.net.failures.fetch_add(1, Ordering::Relaxed);
            return Err(NodeError::Unreachable(format!("no server at {address}")));
        };
        let half = Duration::from_micros(self.net.rtt(&self.cell, &cell) * 500);
        if !self
            .net
            .reachable(&self.address, &self.cell, address, &cell)
        {
            tokio::time::sleep(Duration::from_secs(2)).await;
            self.net.failures.fetch_add(1, Ordering::Relaxed);
            return Err(NodeError::Unreachable(format!("{address} does not answer")));
        }
        tokio::time::sleep(half).await;
        let out = node.handle(envelope).await;
        tokio::time::sleep(half).await;
        if !self
            .net
            .reachable(&self.address, &self.cell, address, &cell)
        {
            return Err(NodeError::Unreachable(format!(
                "{address} stopped answering"
            )));
        }
        out
    }
}

pub type DutyFactory = dyn Fn(&ServerId, &CellId) -> Vec<Arc<dyn Duty>>;

pub struct SimNode {
    pub id: ServerId,
    pub cell: CellId,
    pub address: String,
    pub node: Arc<Node>,
    pub clock: Arc<SimClock>,
    pub runner: Arc<MemoryRunner>,
    pub probe: Arc<StaticProbe>,
}

pub struct Sim {
    pub net: Arc<Net>,
    pub nodes: BTreeMap<ServerId, SimNode>,
    pub root: KeyPair,
    pub owner: AdminId,
    pub cells: Vec<CellId>,
}

pub struct CellSpec {
    pub id: &'static str,
    pub zone: &'static str,
    pub city: &'static str,
    pub lat: f64,
    pub lon: f64,
}

pub const MADRID: CellSpec = CellSpec {
    id: "madrid",
    zone: "eu",
    city: "Madrid",
    lat: 40.4,
    lon: -3.7,
};
pub const FRANKFURT: CellSpec = CellSpec {
    id: "frankfurt",
    zone: "eu",
    city: "Frankfurt",
    lat: 50.1,
    lon: 8.7,
};
pub const VIRGINIA: CellSpec = CellSpec {
    id: "virginia",
    zone: "us",
    city: "Ashburn",
    lat: 39.0,
    lon: -77.5,
};

pub fn settings() -> NodeSettings {
    let mut s = NodeSettings {
        repair_clock: true,
        data_dir: Some("/sim".into()),
        simulated: true,
        ..NodeSettings::default()
    };
    s.plan.release.canary_ms = 60_000;
    s.plan.release.step_ms = 10_000;
    s.plan.release.wave_ms = 30_000;
    s.plan.release.wave_size = 1;
    s.plan.release.ready_timeout_ms = 60_000;
    s
}

impl Sim {
    pub fn build(cells: &[CellSpec], seed_everywhere: bool) -> Sim {
        Self::build_with(cells, seed_everywhere, settings())
    }

    pub fn build_with(cells: &[CellSpec], seed_everywhere: bool, settings: NodeSettings) -> Sim {
        Self::build_full(cells, seed_everywhere, settings, &|_, _| Vec::new())
    }

    pub fn build_full(
        cells: &[CellSpec],
        seed_everywhere: bool,
        settings: NodeSettings,
        duties: &DutyFactory,
    ) -> Sim {
        let mut f = Fixture::new("acme");
        let mut ids = Vec::new();
        for c in cells {
            ids.extend(f.standard_cell(c.id, c.zone, c.city, c.lat, c.lon));
        }
        let base = f.clock_ms + 1_000;
        let net = Arc::new(Net::default());
        let state = f.state();
        let first_address = state.servers[&ids[0]].address.clone();
        let mut nodes = BTreeMap::new();
        for id in &ids {
            let info = &state.servers[id];
            let clock = Arc::new(SimClock::new(base));
            let journal = Arc::new(
                Journal::open(
                    Store::memory(),
                    Arc::new(HlcClock::new(clock.clone())),
                    JournalConfig::new(f.root.public_b64()),
                    Some(Identity {
                        server: id.clone(),
                        cell: info.cell.clone(),
                        key: f.keys[id].clone(),
                    }),
                )
                .expect("journal opens"),
            );
            if seed_everywhere || id == &ids[0] {
                journal
                    .ingest(f.entries.clone(), base)
                    .expect("seed ingests");
            }
            let runner = Arc::new(MemoryRunner::new());
            let probe = Arc::new(StaticProbe::new(20, 30, 40));
            let transport = Arc::new(MemTransport {
                net: net.clone(),
                address: info.address.clone(),
                cell: info.cell.clone(),
            });
            let mut s = settings.clone();
            s.bootstrap = vec![first_address.clone()];
            let node = Node::new(NodeParts {
                duties: duties(id, &info.cell),
                journal,
                key: f.keys[id].clone(),
                transport,
                probe: probe.clone(),
                runner: runner.clone(),
                lease: None,
                telemetry: None,
                settings: s,
            })
            .expect("node starts");
            let _ = node.duty_routes();
            net.nodes
                .write()
                .insert(info.address.clone(), (node.clone(), info.cell.clone()));
            nodes.insert(
                id.clone(),
                SimNode {
                    id: id.clone(),
                    cell: info.cell.clone(),
                    address: info.address.clone(),
                    node,
                    clock,
                    runner,
                    probe,
                },
            );
        }
        let cells = cells
            .iter()
            .map(|c| CellId::new(c.id).expect("valid cell"))
            .collect();
        Sim {
            net,
            nodes,
            root: f.root.clone(),
            owner: AdminId::new("owner").expect("valid admin"),
            cells,
        }
    }

    pub fn node(&self, id: &str) -> &SimNode {
        &self.nodes[&ServerId::new(id).expect("valid server")]
    }

    pub fn cell(&self, id: &str) -> CellId {
        CellId::new(id).expect("valid cell")
    }

    fn up(&self) -> Vec<&SimNode> {
        let down = self.net.down.read().clone();
        self.nodes
            .values()
            .filter(|n| !down.contains(&n.address))
            .collect()
    }

    pub async fn round(&self) {
        let up = self.up();
        join_all(up.iter().map(|n| n.node.gossip())).await;
        join_all(up.iter().map(|n| n.node.probe())).await;
        join_all(up.iter().map(|n| n.node.control())).await;
        join_all(up.iter().map(|n| n.node.apply())).await;
    }

    pub async fn run_for(&self, ms: u64, step_ms: u64) {
        let end = tokio::time::Instant::now() + Duration::from_millis(ms);
        while tokio::time::Instant::now() < end {
            self.round().await;
            tokio::time::sleep(Duration::from_millis(step_ms)).await;
        }
    }

    pub async fn until(
        &self,
        max_ms: u64,
        step_ms: u64,
        mut done: impl FnMut(&Sim) -> bool,
    ) -> bool {
        let end = tokio::time::Instant::now() + Duration::from_millis(max_ms);
        while tokio::time::Instant::now() < end {
            self.round().await;
            if done(self) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(step_ms)).await;
        }
        false
    }

    pub fn stop(&self, id: &str) {
        let n = self.node(id);
        self.net.set_down(&n.address, true);
    }

    pub fn start(&self, id: &str) {
        let n = self.node(id);
        self.net.set_down(&n.address, false);
    }

    pub fn overlay_endpoint(&self, id: &str) -> String {
        let state = self.state_of(id);
        let info = &state.servers[&ServerId::new(id).expect("valid server")];
        celliary_net::overlay::NodeBook::build(&state)
            .endpoint(info, 7401)
            .expect("every server has an overlay address")
    }

    pub fn enrol_in_overlay(&self) {
        for (id, n) in &self.nodes {
            self.net
                .alias_overlay(&self.overlay_endpoint(id.as_str()), &n.address);
            n.node
                .journal
                .write(
                    Draft::new(Action::ZitiEnrolled {
                        server: id.clone(),
                        identity: format!("server.{id}"),
                    }),
                    Author::Node(id.clone()),
                    n.clock.now_ms(),
                )
                .expect("enrolment is written");
        }
    }

    pub fn write(&self, at: &str, action: Action) -> Result<Entry, WriteError> {
        self.write_draft(at, Draft::new(action))
    }

    pub fn write_draft(&self, at: &str, mut draft: Draft) -> Result<Entry, WriteError> {
        let n = self.node(at);
        if draft.action.needs_root() && draft.root_sigs.is_empty() {
            draft.root_sigs = vec![celliary_core::root_sign(&self.root, &draft.action)];
        }
        n.node
            .journal
            .write(draft, Author::Admin(self.owner.clone()), n.clock.now_ms())
    }

    pub fn converged(&self) -> bool {
        let up = self.up();
        let Some(first) = up.first() else { return true };
        let vv = first.node.journal.vv();
        up.iter().all(|n| n.node.journal.vv() == vv)
    }

    pub fn app_router(&self, id: &str) -> axum::Router {
        self.node(id)
            .node
            .duty_routes()
            .into_iter()
            .fold(axum::Router::new(), |all, r| all.merge(r))
    }

    pub fn unit_files(&self, id: &str) -> Vec<String> {
        self.node(id)
            .runner
            .units
            .lock()
            .values()
            .map(|(s, _)| s.unit.clone())
            .collect()
    }

    pub fn state_of(&self, id: &str) -> CombState {
        self.node(id).node.journal.state()
    }

    pub fn running(&self) -> BTreeMap<ServerId, Vec<String>> {
        self.nodes
            .iter()
            .map(|(id, n)| {
                let names: Vec<String> = n
                    .runner
                    .units
                    .lock()
                    .values()
                    .filter(|(s, _)| s.labels.contains_key("celliary.app"))
                    .map(|(s, _)| s.name.clone())
                    .collect();
                (id.clone(), names)
            })
            .filter(|(_, v)| !v.is_empty())
            .collect()
    }
}

pub const SHOP: &str = r#"
[app]
name = "shop"
cells = ["madrid"]

[component.web]
image = "registry.example/shop@sha256:01"
ports = { http = 8080 }
health = { http = "/ready" }
drain = "5s"

[component.web.scale]
min = 2
max = 4
"#;

pub fn level(id: &str) -> Action {
    Action::LevelCreate {
        level: LevelId::new(id).expect("valid level"),
        name: id.to_string(),
        kind: LevelKind::Production,
        priority: 10,
        servers: None,
        domain_prefix: None,
        resource_share: 100,
    }
}

pub fn deploy(level: &str, manifest: &str, version: &str) -> Action {
    let app = manifest
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("name = \"")
                .and_then(|r| r.strip_suffix('"'))
        })
        .expect("manifest names its app");
    Action::AppDeploy {
        level: LevelId::new(level).expect("valid level"),
        app: AppId::new(app).expect("valid app"),
        manifest: manifest.to_string(),
        version: version.to_string(),
    }
}
