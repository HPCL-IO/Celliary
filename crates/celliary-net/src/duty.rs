use crate::cluster::{ControllerSeat, controller_seats};
use crate::face::FaceTracker;
use crate::mgmt::{ApplyReport, ControllerStatus, LinkStat, Snapshot, ZitiApi, device_name};
use crate::seal::{OpenKey, Sealed, seal};
use crate::tunnels::{
    HANDSHAKE_FRESH_S, PathBook, PortRange, carried_ranges, carrying_commands,
    class_route_commands, clear_rule_command, decide, default_class_ports, down_command,
    parse_handshakes, parse_interfaces, stale_peers, wanted_tunnels,
};
use crate::units::{
    CONTROLLER_UNIT, ControllerMode, Images, ROUTER_UNIT, RouterConfig, TUNNEL_UNIT, ZitiDirs,
    ZitiPorts, controller_unit, hostport, router_config, router_unit, tunnel_unit,
};
use crate::wireguard::WgKeyPair;
use crate::ziti::{
    ComponentPlacement, ZitiOptions, ZitiState, admin_identity, check_level_isolation,
    desired_state, router_name, server_identity,
};
use crate::{NetError, TunnelPolicy};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use celliary_cell::Placement;
use celliary_core::action::Draft;
use celliary_core::{
    Action, AdminId, AdminRole, CellId, CombState, Scope, ServerId, ServerInfo, ServerState,
    ServiceReport, valid,
};
use celliary_duty::{
    Duty, DutyCtx, DutyError, DutyOutcome, NodeHandle, Runner, UnitSpec, reconcile_units,
    system_labels,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const NAME: &str = "net";
pub const ADMIN_SECRET: &str = "net/ziti/admin";
const ADMIN_USER: &str = "admin";
const FACES_EVERY_MS: u64 = 60_000;
const LINKS_EVERY_MS: u64 = 10_000;
const RETRY_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TunnelerMode {
    #[default]
    Run,
    RunHost,
}

impl TunnelerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TunnelerMode::Run => "run",
            TunnelerMode::RunHost => "run-host",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub images: Images,
    pub ports: ZitiPorts,
    pub trust_domain: Option<String>,
    pub tunneler: TunnelerMode,
    pub wireguard: bool,
    pub dns_suffix: String,
    pub panel_port: u16,
    pub apply_every_ms: u64,
    pub class_ports: Option<BTreeMap<String, Vec<PortRange>>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            images: Images::default(),
            ports: ZitiPorts::default(),
            trust_domain: None,
            tunneler: TunnelerMode::Run,
            wireguard: true,
            dns_suffix: "celliary".into(),
            panel_port: 7400,
            apply_every_ms: 60_000,
            class_ports: None,
        }
    }
}

pub fn duties(cfg: &Config) -> Vec<Arc<dyn Duty>> {
    if cfg.enabled {
        vec![Arc::new(NetDuty::new(cfg.clone()))]
    } else {
        Vec::new()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyStatus {
    pub at_ms: u64,
    pub changes: usize,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterMember {
    pub id: String,
    pub address: String,
    pub leader: bool,
    pub connected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterStatus {
    pub name: String,
    pub online: bool,
    pub enrolled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityStatus {
    pub name: String,
    pub enrolled: bool,
    pub online: bool,
    pub device: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZitiStatus {
    pub simulated: bool,
    pub applier: Option<ServerId>,
    pub seats: Vec<ControllerSeat>,
    pub controllers: Vec<ControllerStatus>,
    pub cluster: Vec<ClusterMember>,
    pub routers: Vec<RouterStatus>,
    pub identities: Vec<IdentityStatus>,
    pub services: Vec<String>,
    pub enrolled_servers: Vec<ServerId>,
    pub last_apply: Option<ApplyStatus>,
    pub errors: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct KeyRequest {
    key: String,
}

#[derive(Serialize, Deserialize)]
struct EnrolTokens {
    router: String,
    identity: String,
}

#[derive(Serialize, Deserialize)]
struct CaAnswer {
    sealed: Option<Sealed>,
}

#[derive(Serialize, Deserialize)]
struct CaBundle {
    cert: String,
    key: String,
    password: String,
}

#[derive(Serialize, Deserialize)]
struct DeviceRequest {
    key: String,
    admin: AdminId,
    device: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceToken {
    pub identity: String,
    pub jwt: String,
}

#[derive(Default)]
struct Mem {
    wg: Option<WgKeyPair>,
    faces: FaceTracker,
    faces_at: u64,
    face_seen: BTreeMap<ServerId, u64>,
    paths: PathBook,
    links_at: u64,
    enrol_after: u64,
    join_after: u64,
    api: Option<(String, Arc<ZitiApi>)>,
    desired: Option<ZitiState>,
    busy: bool,
    apply_at: u64,
    last_apply: Option<ApplyStatus>,
    cluster: Vec<ClusterMember>,
    tunnels: BTreeMap<String, String>,
    listed: bool,
    class_routes: Option<String>,
}

#[derive(Default)]
struct Inner {
    units: Mutex<BTreeMap<String, String>>,
    mem: Mutex<Mem>,
}

pub struct NetDuty {
    cfg: Config,
    inner: Arc<Inner>,
}

fn applier(state: &CombState, seats: &[ControllerSeat]) -> Option<ControllerSeat> {
    seats
        .iter()
        .find(|s| {
            state
                .servers
                .get(&s.server)
                .is_some_and(|i| i.state == ServerState::Active)
        })
        .or(seats.first())
        .cloned()
}

fn trust_domain(cfg: &Config, state: &CombState) -> String {
    cfg.trust_domain.clone().unwrap_or_else(|| {
        let comb = state
            .comb
            .as_ref()
            .map(|c| c.id.to_string())
            .unwrap_or_else(|| "comb".into());
        format!("celliary-{comb}")
    })
}

pub fn placements(state: &CombState, placement: &Placement) -> Vec<ComponentPlacement> {
    let mut grouped: BTreeMap<(String, String, String), BTreeSet<ServerId>> = BTreeMap::new();
    let mut ids = BTreeMap::new();
    for a in &placement.assignments {
        let key = (a.level.to_string(), a.app.to_string(), a.component.clone());
        ids.insert(key.clone(), (a.level.clone(), a.app.clone()));
        grouped.entry(key).or_default().insert(a.server.clone());
    }
    let book = crate::book::port_book(state);
    let mut out = Vec::new();
    for (key, servers) in grouped {
        let (level, app) = ids[&key].clone();
        let Some(info) = state.apps.get(&level).and_then(|m| m.get(&app)) else {
            continue;
        };
        let Ok(manifest) = celliary_manifest::parse(&info.manifest) else {
            continue;
        };
        let Some(component) = manifest.components.get(&key.2) else {
            continue;
        };
        let ports: BTreeSet<u16> = component.ports.values().map(|p| p.port).collect();
        if ports.is_empty() {
            continue;
        }
        let routed: BTreeMap<u16, u16> = component
            .ports
            .iter()
            .filter(|(_, p)| p.protocol != celliary_manifest::Protocol::Udp)
            .filter_map(|(name, p)| {
                book.get(&crate::book::book_key(&level, &app, &key.2, name))
                    .map(|b| (p.port, *b))
            })
            .collect();
        out.push(ComponentPlacement {
            level,
            app,
            component: key.2,
            servers,
            ports,
            public: component.public.is_some(),
            book: routed,
        });
    }
    out
}

pub fn parse_cluster(text: &str) -> Vec<ClusterMember> {
    text.lines()
        .filter(|l| l.contains('│'))
        .filter_map(|l| {
            let cells: Vec<&str> = l
                .split('│')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect();
            if cells.len() < 6 || cells[0] == "ID" {
                return None;
            }
            Some(ClusterMember {
                id: cells[0].to_string(),
                address: cells[1].to_string(),
                leader: cells[3] == "true",
                connected: cells[5] == "true",
            })
        })
        .collect()
}

pub fn generate_password() -> String {
    let mut raw = [0u8; 24];
    getrandom::fill(&mut raw).expect("the operating system provides randomness");
    URL_SAFE_NO_PAD.encode(raw)
}

async fn write_private(path: &Path, content: &[u8]) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("celliary-tmp");
    let _ = tokio::fs::remove_file(&tmp).await;
    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts
        .open(&tmp)
        .await
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    file.write_all(content)
        .await
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| format!("{}: {e}", path.display()))
}

async fn write_public(path: &Path, content: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("celliary-tmp");
    tokio::fs::write(&tmp, content)
        .await
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| format!("{}: {e}", path.display()))
}

async fn read_text(path: &Path) -> Option<String> {
    tokio::fs::read_to_string(path).await.ok()
}

async fn root_ca(dirs: &ZitiDirs) -> Option<(String, String)> {
    let joined = dirs.join_pki().join("root");
    for (cert, key) in [
        (dirs.controller_ca(), dirs.controller_ca_key()),
        (joined.join("certs/root.cert"), joined.join("keys/root.key")),
    ] {
        if let (Some(c), Some(k)) = (read_text(&cert).await, read_text(&key).await) {
            return Some((c, k));
        }
    }
    None
}

fn wg_key_file(data: &Path) -> PathBuf {
    data.join("net").join("wg.key")
}

fn to_bytes<T: Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

fn bad(e: impl std::fmt::Display) -> DutyError {
    DutyError::BadRequest(e.to_string())
}

fn failed(e: impl std::fmt::Display) -> DutyError {
    DutyError::Failed(e.to_string())
}

fn device_attributes(
    state: &CombState,
    desired: Option<&ZitiState>,
    admin: &AdminId,
) -> BTreeSet<String> {
    let name = admin_identity(admin);
    desired
        .and_then(|d| d.identities.get(&name))
        .map(|i| i.role_attributes.clone())
        .unwrap_or_else(|| {
            let scope = match state.admins.get(admin).map(|a| &a.scope) {
                Some(Scope::Zone(z)) => format!("scope-zone-{z}"),
                Some(Scope::Level(l)) => format!("scope-level-{l}"),
                _ => "scope-comb".into(),
            };
            BTreeSet::from(["admin".to_string(), scope])
        })
}

pub fn comb_admin(state: &CombState, admin: &AdminId) -> Result<(), DutyError> {
    let info = state
        .admins
        .get(admin)
        .ok_or_else(|| DutyError::Forbidden(format!("no admin {admin}")))?;
    if info.revoked.is_some() || info.role != AdminRole::Admin || info.scope != Scope::Comb {
        return Err(DutyError::Forbidden(
            "only a comb-wide admin may enrol a device".into(),
        ));
    }
    Ok(())
}

impl NetDuty {
    pub fn new(cfg: Config) -> Self {
        Self {
            cfg,
            inner: Arc::default(),
        }
    }

    fn options(&self) -> ZitiOptions {
        ZitiOptions {
            panel_port: self.cfg.panel_port,
            dns_suffix: self.cfg.dns_suffix.clone(),
            ..ZitiOptions::default()
        }
    }

    async fn wg_key(&self, node: &dyn NodeHandle) -> Result<WgKeyPair, String> {
        if let Some(k) = self.inner.mem.lock().wg.clone() {
            return Ok(k);
        }
        let key = match node.data_dir().filter(|_| !node.simulated()) {
            Some(data) => {
                let path = wg_key_file(&data);
                match read_text(&path).await {
                    Some(text) => WgKeyPair::from_private(&text)
                        .map_err(|e| format!("{}: {e}", path.display()))?,
                    None => {
                        let key = WgKeyPair::generate();
                        write_private(&path, format!("{}\n", key.private_key).as_bytes()).await?;
                        key
                    }
                }
            }
            None => WgKeyPair::generate(),
        };
        self.inner.mem.lock().wg = Some(key.clone());
        Ok(key)
    }

    fn observe_faces(&self, ctx: &DutyCtx<'_>) -> BTreeSet<CellId> {
        let mut m = self.inner.mem.lock();
        for (server, report) in ctx.reports {
            if m.face_seen
                .get(server)
                .is_some_and(|at| *at >= report.at_ms)
            {
                continue;
            }
            m.face_seen.insert(server.clone(), report.at_ms);
            for (cell, rtt) in &report.cell_rtt_ms {
                m.faces.observe(ctx.cell, cell, *rtt, report.at_ms);
            }
        }
        if ctx.now_ms.saturating_sub(m.faces_at) >= FACES_EVERY_MS {
            m.faces.recompute(ctx.now_ms);
            m.faces_at = ctx.now_ms;
        }
        m.faces
            .faces(ctx.cell)
            .into_iter()
            .map(|f| f.cell)
            .filter(|c| ctx.state.cells.contains_key(c))
            .collect()
    }

    async fn password(
        &self,
        node: &dyn NodeHandle,
        dirs: &ZitiDirs,
    ) -> Result<Option<String>, String> {
        match node.secrets() {
            Some(store) => Ok(store
                .read(ADMIN_SECRET)
                .await?
                .and_then(|m| m.get("password").cloned())),
            None => Ok(read_text(&dirs.root().join("admin.secret"))
                .await
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())),
        }
    }

    async fn store_password(
        &self,
        node: &dyn NodeHandle,
        dirs: &ZitiDirs,
        password: &str,
    ) -> Result<(), String> {
        match node.secrets() {
            Some(store) => store
                .write(
                    ADMIN_SECRET,
                    &BTreeMap::from([("password".to_string(), password.to_string())]),
                )
                .await
                .map(|_| ()),
            None => write_private(&dirs.root().join("admin.secret"), password.as_bytes()).await,
        }
    }

    async fn ask(
        &self,
        node: &dyn NodeHandle,
        target: &ServerId,
        call: &str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        if target == &node.server() {
            let state = node.state();
            let me = state
                .servers
                .get(target)
                .cloned()
                .ok_or_else(|| format!("unknown server {target}"))?;
            return self
                .answer(node, &me, call, &body)
                .await
                .map_err(|e| e.to_string());
        }
        node.call(target, NAME, call, body).await
    }

    fn sender_key(state: &CombState, server: &ServerId) -> Result<String, String> {
        state
            .servers
            .get(server)
            .map(|s| s.public_key.clone())
            .ok_or_else(|| format!("unknown server {server}"))
    }

    async fn api(&self, node: &dyn NodeHandle) -> Result<Arc<ZitiApi>, DutyError> {
        let data = node
            .data_dir()
            .ok_or_else(|| failed("this server has no data directory"))?;
        let dirs = ZitiDirs::new(&data);
        let ca = root_ca(&dirs)
            .await
            .map(|(cert, _)| cert.into_bytes())
            .ok_or_else(|| {
                DutyError::NotFound("the OpenZiti controller here is not ready".into())
            })?;
        let password = self
            .password(node, &dirs)
            .await
            .map_err(failed)?
            .ok_or_else(|| failed("the OpenZiti admin password is not known here"))?;
        let tag = format!(
            "{}:{}",
            crate::units::digest(&password),
            crate::units::digest(&String::from_utf8_lossy(&ca))
        );
        if let Some((t, api)) = &self.inner.mem.lock().api
            && t == &tag
        {
            return Ok(api.clone());
        }
        let api = Arc::new(
            ZitiApi::new(
                &format!(
                    "https://{}",
                    hostport("127.0.0.1", self.cfg.ports.controller)
                ),
                &ca,
                ADMIN_USER,
                &password,
            )
            .map_err(failed)?,
        );
        self.inner.mem.lock().api = Some((tag, api.clone()));
        Ok(api)
    }

    fn is_applier(&self, node: &dyn NodeHandle, state: &CombState) -> bool {
        applier(state, &controller_seats(state)).is_some_and(|a| a.server == node.server())
    }

    async fn answer(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        call: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        let state = node.state();
        if from.state == ServerState::Removed || !state.servers.contains_key(&from.id) {
            return Err(DutyError::Forbidden(format!("{} is not a member", from.id)));
        }
        if node.simulated() {
            return Err(DutyError::NotFound(
                "simulated mode runs no OpenZiti controller".into(),
            ));
        }
        match call {
            "ca" => {
                if !controller_seats(&state).iter().any(|s| s.server == from.id) {
                    return Err(DutyError::Forbidden(format!(
                        "{} holds no OpenZiti controller seat",
                        from.id
                    )));
                }
                let req: KeyRequest = serde_json::from_slice(body).map_err(bad)?;
                let sealed = self.ca_bundle(node, &req.key, &from.id).await?;
                Ok(to_bytes(&CaAnswer { sealed }))
            }
            "enrol" => {
                self.only_applier(node, &state)?;
                let req: KeyRequest = serde_json::from_slice(body).map_err(bad)?;
                let api = self.api(node).await?;
                let desired = self.inner.mem.lock().desired.clone().unwrap_or_default();
                let (router, identity) = api
                    .enrolment(&server_identity(&from.id), &router_name(&from.id), &desired)
                    .await
                    .map_err(failed)?;
                let tokens =
                    serde_json::to_vec(&EnrolTokens { router, identity }).map_err(failed)?;
                let sealed = seal(
                    &req.key,
                    &tokens,
                    &node.key(),
                    &format!("enrol/{}", from.id),
                )
                .map_err(bad)?;
                Ok(to_bytes(&sealed))
            }
            "device" => {
                self.only_applier(node, &state)?;
                if !from.has(celliary_core::Role::Voter) {
                    return Err(DutyError::Forbidden("only voters serve the panel".into()));
                }
                let req: DeviceRequest = serde_json::from_slice(body).map_err(bad)?;
                comb_admin(&state, &req.admin)?;
                if !valid(&req.device) {
                    return Err(bad(format!("{:?} is not a valid device name", req.device)));
                }
                let name = device_name(req.admin.as_str(), &req.device);
                let desired = self.inner.mem.lock().desired.clone();
                let attrs = device_attributes(&state, desired.as_ref(), &req.admin);
                let api = self.api(node).await?;
                let jwt = api.device_token(&name, &attrs).await.map_err(failed)?;
                let token = serde_json::to_vec(&DeviceToken {
                    identity: name,
                    jwt,
                })
                .map_err(failed)?;
                let context = format!("device/{}/{}", req.admin, req.device);
                let sealed = seal(&req.key, &token, &node.key(), &context).map_err(bad)?;
                Ok(to_bytes(&sealed))
            }
            "links" => {
                self.only_applier(node, &state)?;
                let api = self.api(node).await?;
                let links = api.links().await.map_err(failed)?;
                Ok(to_bytes(&links))
            }
            "status" => {
                self.only_applier(node, &state)?;
                Ok(to_bytes(&self.live_status(node, &state).await))
            }
            other => Err(DutyError::NotFound(format!("{NAME}/{other}"))),
        }
    }

    fn only_applier(&self, node: &dyn NodeHandle, state: &CombState) -> Result<(), DutyError> {
        if self.is_applier(node, state) {
            Ok(())
        } else {
            Err(DutyError::NotFound(
                "this server does not manage the OpenZiti network".into(),
            ))
        }
    }

    async fn ca_bundle(
        &self,
        node: &dyn NodeHandle,
        key: &str,
        to: &ServerId,
    ) -> Result<Option<Sealed>, DutyError> {
        let Some(data) = node.data_dir() else {
            return Ok(None);
        };
        let dirs = ZitiDirs::new(&data);
        let Some((cert, root_key)) = root_ca(&dirs).await else {
            return Ok(None);
        };
        let Some(password) = self.password(node, &dirs).await.map_err(failed)? else {
            return Ok(None);
        };
        let bundle = serde_json::to_vec(&CaBundle {
            cert,
            key: root_key,
            password,
        })
        .map_err(failed)?;
        seal(key, &bundle, &node.key(), &format!("ca/{to}"))
            .map(Some)
            .map_err(bad)
    }

    async fn live_status(&self, node: &dyn NodeHandle, state: &CombState) -> ZitiStatus {
        let mut status = self.base_status(node, state);
        match self.api(node).await {
            Ok(api) => {
                match api.snapshot().await {
                    Ok(snap) => fill_snapshot(&mut status, &snap),
                    Err(e) => status.errors.push(e.to_string()),
                }
                match api.controllers().await {
                    Ok(c) => status.controllers = c,
                    Err(e) => status.errors.push(e.to_string()),
                }
            }
            Err(e) => status.errors.push(e.to_string()),
        }
        status
    }

    fn base_status(&self, node: &dyn NodeHandle, state: &CombState) -> ZitiStatus {
        let seats = controller_seats(state);
        let m = self.inner.mem.lock();
        ZitiStatus {
            simulated: node.simulated(),
            applier: applier(state, &seats).map(|s| s.server),
            seats,
            cluster: m.cluster.clone(),
            enrolled_servers: state
                .servers
                .values()
                .filter(|s| s.ziti.is_some() && s.state != ServerState::Removed)
                .map(|s| s.id.clone())
                .collect(),
            last_apply: m.last_apply.clone(),
            ..ZitiStatus::default()
        }
    }

    fn simulated_status(&self, node: &dyn NodeHandle, state: &CombState) -> ZitiStatus {
        let mut status = self.base_status(node, state);
        let desired = self.inner.mem.lock().desired.clone();
        if let Some(d) = desired {
            status.services = d.services.keys().cloned().collect();
            status.routers = d
                .edge_routers
                .keys()
                .map(|name| {
                    let enrolled = name
                        .strip_prefix("router.")
                        .and_then(|s| ServerId::new(s).ok())
                        .and_then(|s| state.servers.get(&s))
                        .is_some_and(|s| s.ziti.is_some());
                    RouterStatus {
                        name: name.clone(),
                        online: enrolled,
                        enrolled,
                    }
                })
                .collect();
            status.identities = d
                .identities
                .keys()
                .map(|name| {
                    let enrolled = name
                        .strip_prefix("server.")
                        .and_then(|s| ServerId::new(s).ok())
                        .and_then(|s| state.servers.get(&s))
                        .is_some_and(|s| s.ziti.as_deref() == Some(name.as_str()));
                    IdentityStatus {
                        name: name.clone(),
                        enrolled,
                        online: enrolled,
                        device: false,
                    }
                })
                .collect();
        }
        status
    }

    async fn status(&self, node: &dyn NodeHandle) -> Result<ZitiStatus, DutyError> {
        let state = node.state();
        if node.simulated() {
            return Ok(self.simulated_status(node, &state));
        }
        let seats = controller_seats(&state);
        let Some(target) = applier(&state, &seats) else {
            let mut status = self.base_status(node, &state);
            status
                .errors
                .push("no server can hold an OpenZiti controller yet".into());
            return Ok(status);
        };
        match self.ask(node, &target.server, "status", Vec::new()).await {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(failed),
            Err(e) => {
                let mut status = self.base_status(node, &state);
                status
                    .errors
                    .push(format!("cannot reach {}: {e}", target.server));
                Ok(status)
            }
        }
    }

    async fn device_token(
        &self,
        node: &dyn NodeHandle,
        admin: AdminId,
        device: String,
    ) -> Result<DeviceToken, DutyError> {
        let state = node.state();
        comb_admin(&state, &admin)?;
        if !valid(&device) {
            return Err(bad(format!("{device:?} is not a valid device name")));
        }
        if node.simulated() {
            return Err(bad(
                "this comb runs in simulated mode and has no OpenZiti controller",
            ));
        }
        let target = applier(&state, &controller_seats(&state))
            .ok_or_else(|| failed("no server holds an OpenZiti controller yet"))?;
        let key = OpenKey::generate();
        let body = serde_json::to_vec(&DeviceRequest {
            key: key.public().to_string(),
            admin: admin.clone(),
            device: device.clone(),
        })
        .map_err(failed)?;
        let reply = self
            .ask(node, &target.server, "device", body)
            .await
            .map_err(failed)?;
        let sealed: Sealed = serde_json::from_slice(&reply).map_err(failed)?;
        let sender = Self::sender_key(&state, &target.server).map_err(failed)?;
        let plain = key
            .open(&sealed, &sender, &format!("device/{admin}/{device}"))
            .map_err(failed)?;
        serde_json::from_slice(&plain).map_err(failed)
    }

    async fn controller(
        &self,
        ctx: &DutyCtx<'_>,
        dirs: &ZitiDirs,
        seat: &ControllerSeat,
        seats: &[ControllerSeat],
    ) -> Result<Option<UnitSpec>, String> {
        let mode = match read_text(&dirs.mode_file())
            .await
            .and_then(|m| ControllerMode::parse(&m))
        {
            Some(mode) => mode,
            None => match self.choose_mode(ctx, dirs, seats).await? {
                Some(mode) => mode,
                None => return Ok(None),
            },
        };
        let unit = controller_unit(
            &self.cfg.images,
            dirs,
            seat,
            mode,
            &trust_domain(&self.cfg, ctx.state),
            &self.cfg.ports,
        );
        let mut labels = system_labels(NAME, "ziti-controller");
        labels.insert("celliary.mode".into(), mode.as_str().into());
        Ok(Some(UnitSpec {
            name: CONTROLLER_UNIT.into(),
            unit,
            labels,
        }))
    }

    async fn choose_mode(
        &self,
        ctx: &DutyCtx<'_>,
        dirs: &ZitiDirs,
        seats: &[ControllerSeat],
    ) -> Result<Option<ControllerMode>, String> {
        let node = ctx.node;
        if ctx.now_ms < self.inner.mem.lock().join_after {
            return Ok(None);
        }
        let me = node.server();
        let others: Vec<&ControllerSeat> = seats.iter().filter(|s| s.server != me).collect();
        let mut unanswered = 0;
        for seat in &others {
            let key = OpenKey::generate();
            let body = serde_json::to_vec(&KeyRequest {
                key: key.public().to_string(),
            })
            .map_err(|e| e.to_string())?;
            let reply = match node.call(&seat.server, NAME, "ca", body).await {
                Ok(r) => r,
                Err(_) => {
                    unanswered += 1;
                    continue;
                }
            };
            let Ok(CaAnswer {
                sealed: Some(sealed),
            }) = serde_json::from_slice(&reply)
            else {
                continue;
            };
            let sender = Self::sender_key(ctx.state, &seat.server)?;
            let plain = key
                .open(&sealed, &sender, &format!("ca/{me}"))
                .map_err(|e| e.to_string())?;
            let bundle: CaBundle = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
            write_public(&dirs.join_pki().join("root/certs/root.cert"), &bundle.cert).await?;
            write_private(
                &dirs.join_pki().join("root/keys/root.key"),
                bundle.key.as_bytes(),
            )
            .await?;
            self.store_password(node, dirs, &bundle.password).await?;
            write_public(&dirs.mode_file(), ControllerMode::Join.as_str()).await?;
            return Ok(Some(ControllerMode::Join));
        }
        let first = seats.first().is_some_and(|s| s.server == me);
        let fresh = !ctx
            .state
            .servers
            .values()
            .any(|s| s.ziti.is_some() && s.state != ServerState::Removed);
        if first && fresh && unanswered == 0 {
            let password = match self.password(node, dirs).await? {
                Some(p) => p,
                None => {
                    let p = generate_password();
                    self.store_password(node, dirs, &p).await?;
                    p
                }
            };
            write_private(
                &dirs.controller_env(),
                format!("ZITI_PWD={password}\n").as_bytes(),
            )
            .await?;
            tokio::fs::create_dir_all(dirs.controller())
                .await
                .map_err(|e| e.to_string())?;
            write_public(&dirs.mode_file(), ControllerMode::Bootstrap.as_str()).await?;
            return Ok(Some(ControllerMode::Bootstrap));
        }
        self.inner.mem.lock().join_after = ctx.now_ms + RETRY_MS / 2;
        Ok(None)
    }

    async fn retire_controller(&self, dirs: &ZitiDirs, now_ms: u64) -> Result<(), String> {
        let dir = dirs.controller();
        if tokio::fs::metadata(&dir).await.is_err() {
            return Ok(());
        }
        let retired = dirs.root().join(format!("controller.retired-{now_ms}"));
        tokio::fs::rename(&dir, &retired)
            .await
            .map_err(|e| format!("cannot retire the old controller: {e}"))?;
        let _ = tokio::fs::remove_file(dirs.controller_env()).await;
        Ok(())
    }

    fn start_apply(
        &self,
        ctx: &DutyCtx<'_>,
        api: Arc<ZitiApi>,
        desired: ZitiState,
        seats: Vec<ControllerSeat>,
        env: PathBuf,
    ) {
        {
            let mut m = self.inner.mem.lock();
            if m.busy || ctx.now_ms.saturating_sub(m.apply_at) < self.cfg.apply_every_ms {
                return;
            }
            m.busy = true;
            m.apply_at = ctx.now_ms;
        }
        let inner = self.inner.clone();
        let runner = ctx.node.runner();
        let port = self.cfg.ports.controller;
        let me = ctx.node.server();
        let now = ctx.now_ms;
        tokio::spawn(async move {
            let (report, errors) = match api.apply(&desired).await {
                Ok((report, _)) => {
                    if read_text(&env).await.is_some_and(|t| !t.trim().is_empty()) {
                        let _ = write_private(&env, b"").await;
                    }
                    (report, Vec::new())
                }
                Err(e) => (ApplyReport::default(), vec![e.to_string()]),
            };
            let (cluster, mut cluster_errors) = sync_cluster(&*runner, &seats, &me, port).await;
            let mut all = errors;
            all.extend(report.errors.iter().cloned());
            all.append(&mut cluster_errors);
            let mut m = inner.mem.lock();
            m.busy = false;
            m.cluster = cluster;
            m.last_apply = Some(ApplyStatus {
                at_ms: now,
                changes: report.done.len(),
                errors: all,
            });
        });
    }

    async fn enrol(
        &self,
        ctx: &DutyCtx<'_>,
        dirs: &ZitiDirs,
        target: &ControllerSeat,
        config: &str,
    ) -> Result<(), String> {
        let node = ctx.node;
        let me = node.server();
        let key = OpenKey::generate();
        let body = serde_json::to_vec(&KeyRequest {
            key: key.public().to_string(),
        })
        .map_err(|e| e.to_string())?;
        let reply = self.ask(node, &target.server, "enrol", body).await?;
        let sealed: Sealed = serde_json::from_slice(&reply).map_err(|e| e.to_string())?;
        let sender = Self::sender_key(ctx.state, &target.server)?;
        let plain = key
            .open(&sealed, &sender, &format!("enrol/{me}"))
            .map_err(|e| e.to_string())?;
        let tokens: EnrolTokens = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
        write_public(&dirs.router_config(), config).await?;
        let router_jwt = dirs.router().join("enrol.jwt");
        let tunnel_jwt = dirs.tunnel().join("server.jwt");
        write_private(&router_jwt, tokens.router.as_bytes()).await?;
        write_private(&tunnel_jwt, tokens.identity.as_bytes()).await?;
        let runner = node.runner();
        let router_dir = format!("{}:/ziti-router:Z,U", dirs.router().display());
        let tunnel_dir = format!("{}:/ziti-edge-tunnel:Z", dirs.tunnel().display());
        let image = self.cfg.images.router.as_str();
        let result = async {
            runner
                .exec(
                    "podman",
                    &[
                        "run",
                        "--rm",
                        "--network",
                        "host",
                        "-v",
                        &router_dir,
                        "--entrypoint",
                        "ziti",
                        image,
                        "router",
                        "enroll",
                        "/ziti-router/config.yml",
                        "--jwt",
                        "/ziti-router/enrol.jwt",
                    ],
                )
                .await
                .map_err(|e| format!("router enrolment failed: {e}"))?;
            runner
                .exec(
                    "podman",
                    &[
                        "run",
                        "--rm",
                        "--network",
                        "host",
                        "--user",
                        "0",
                        "-v",
                        &tunnel_dir,
                        "--entrypoint",
                        "ziti",
                        image,
                        "edge",
                        "enroll",
                        "--jwt",
                        "/ziti-edge-tunnel/server.jwt",
                        "--out",
                        "/ziti-edge-tunnel/server.json",
                    ],
                )
                .await
                .map_err(|e| format!("identity enrolment failed: {e}"))?;
            Ok::<(), String>(())
        }
        .await;
        let _ = tokio::fs::remove_file(&router_jwt).await;
        let _ = tokio::fs::remove_file(&tunnel_jwt).await;
        result
    }

    async fn real(
        &self,
        ctx: &DutyCtx<'_>,
        me: &ServerInfo,
        seats: &[ControllerSeat],
        faces: BTreeSet<CellId>,
        out: &mut DutyOutcome,
    ) {
        let node = ctx.node;
        let Some(data) = node.data_dir() else {
            out.errors
                .push("OpenZiti needs a data directory on this server".into());
            return;
        };
        let dirs = ZitiDirs::new(&data);
        let mut wanted = Vec::new();
        let seat = seats.iter().find(|s| s.server == me.id);
        match seat {
            Some(seat) => match self.controller(ctx, &dirs, seat, seats).await {
                Ok(Some(spec)) => wanted.push(spec),
                Ok(None) => {}
                Err(e) => out.errors.push(format!("controller: {e}")),
            },
            None if !seats.is_empty() => {
                if let Err(e) = self.retire_controller(&dirs, ctx.now_ms).await {
                    out.errors.push(e);
                }
            }
            None => {}
        }
        let applier = applier(ctx.state, seats);
        if applier.as_ref().is_some_and(|a| a.server == me.id) && root_ca(&dirs).await.is_some() {
            self.applier_tick(ctx, &dirs, seats, out).await;
        }
        let Ok(host) = crate::firewall::server_ip(me) else {
            out.errors
                .push(format!("{} has no IP address for OpenZiti", me.id));
            return;
        };
        let config = router_config(&RouterConfig {
            server: me.id.clone(),
            cell: me.cell.clone(),
            host: host.to_string(),
            controllers: seats
                .iter()
                .map(|s| hostport(&s.host, self.cfg.ports.controller))
                .collect(),
            faces,
            ports: self.cfg.ports.clone(),
        });
        let enrolled = tokio::fs::metadata(dirs.router_cert()).await.is_ok()
            && tokio::fs::metadata(dirs.tunnel_identity()).await.is_ok();
        if !enrolled {
            let due = ctx.now_ms >= self.inner.mem.lock().enrol_after;
            if let (Some(target), true) = (applier.as_ref(), due)
                && let Err(e) = self.enrol(ctx, &dirs, target, &config).await
            {
                self.inner.mem.lock().enrol_after = ctx.now_ms + RETRY_MS;
                out.errors.push(format!("enrolment: {e}"));
            }
        }
        let enrolled = enrolled
            || (tokio::fs::metadata(dirs.router_cert()).await.is_ok()
                && tokio::fs::metadata(dirs.tunnel_identity()).await.is_ok());
        if enrolled {
            if read_text(&dirs.router_config()).await.as_deref() != Some(config.as_str())
                && let Err(e) = write_public(&dirs.router_config(), &config).await
            {
                out.errors.push(e);
            }
            wanted.push(UnitSpec {
                name: ROUTER_UNIT.into(),
                unit: router_unit(&self.cfg.images, &dirs, &config),
                labels: system_labels(NAME, "ziti-router"),
            });
            wanted.push(UnitSpec {
                name: TUNNEL_UNIT.into(),
                unit: tunnel_unit(&self.cfg.images, &dirs, self.cfg.tunneler.as_str()),
                labels: system_labels(NAME, "ziti-tunnel"),
            });
            let identity = server_identity(&me.id);
            if me.ziti.as_deref() != Some(identity.as_str()) {
                out.drafts.push(Draft::new(Action::ZitiEnrolled {
                    server: me.id.clone(),
                    identity,
                }));
            }
        }
        let runner = node.runner();
        out.errors
            .extend(reconcile_units(&*runner, NAME, &wanted, &self.inner.units).await);
        if let Ok(running) = runner.running().await {
            for r in running.iter().filter(|r| r.label("system") == Some(NAME)) {
                let role = r.label("unit").unwrap_or_default().to_string();
                out.services.push(ServiceReport {
                    name: r.name.clone(),
                    kind: "openziti".into(),
                    healthy: r.up && r.healthy != Some(false),
                    role,
                    detail: if r.up {
                        "running".into()
                    } else {
                        "stopped".into()
                    },
                });
            }
        }
    }

    async fn applier_tick(
        &self,
        ctx: &DutyCtx<'_>,
        dirs: &ZitiDirs,
        seats: &[ControllerSeat],
        out: &mut DutyOutcome,
    ) {
        let desired = self.inner.mem.lock().desired.clone();
        let Some(desired) = desired else {
            return;
        };
        if let Err(violations) = check_level_isolation(&desired) {
            out.errors.push(format!(
                "the OpenZiti policies would connect levels, nothing applied: {violations:?}"
            ));
            return;
        }
        match self.api(ctx.node).await {
            Ok(api) => self.start_apply(ctx, api, desired, seats.to_vec(), dirs.controller_env()),
            Err(e) => out.errors.push(e.to_string()),
        }
        let last = self.inner.mem.lock().last_apply.clone();
        if let Some(last) = last {
            out.services.push(ServiceReport {
                name: "ziti-policies".into(),
                kind: "openziti".into(),
                healthy: last.errors.is_empty(),
                role: "applier".into(),
                detail: if last.errors.is_empty() {
                    format!("{} changes applied", last.changes)
                } else {
                    last.errors.join("; ")
                },
            });
        }
    }

    async fn decide_tunnels(&self, ctx: &DutyCtx<'_>, out: &mut DutyOutcome) {
        let node = ctx.node;
        let due = {
            let mut m = self.inner.mem.lock();
            m.paths.observe_reports(ctx.reports);
            ctx.now_ms.saturating_sub(m.links_at) >= LINKS_EVERY_MS
        };
        let voters_with_keys = ctx
            .state
            .cell_servers(ctx.cell)
            .filter(|s| s.has(celliary_core::Role::Voter) && s.wg_public.is_some())
            .count();
        if due && !node.simulated() && voters_with_keys >= 2 {
            self.inner.mem.lock().links_at = ctx.now_ms;
            if let Some(target) = applier(ctx.state, &controller_seats(ctx.state)) {
                match self.ask(node, &target.server, "links", Vec::new()).await {
                    Ok(bytes) => match serde_json::from_slice::<Vec<LinkStat>>(&bytes) {
                        Ok(links) => self
                            .inner
                            .mem
                            .lock()
                            .paths
                            .observe_links(&links, ctx.now_ms),
                        Err(e) => out.errors.push(format!("router links: {e}")),
                    },
                    Err(e) => out.errors.push(format!("router links: {e}")),
                }
            }
        }
        let decisions = {
            let m = self.inner.mem.lock();
            decide(ctx.state, ctx.cell, &m.paths, &TunnelPolicy::default())
        };
        for d in decisions {
            out.controller_drafts.push(Draft::new(Action::TunnelSet {
                a: d.a,
                b: d.b,
                classes: d.classes,
            }));
        }
    }

    async fn apply_tunnels(&self, ctx: &DutyCtx<'_>, me: &ServerInfo, out: &mut DutyOutcome) {
        let node = ctx.node;
        let wanted = wanted_tunnels(ctx.state, &me.id);
        let (listed, applied) = {
            let m = self.inner.mem.lock();
            (m.listed, !m.tunnels.is_empty())
        };
        if wanted.is_empty() && listed && !applied {
            return;
        }
        let Some(data) = node.data_dir() else {
            return;
        };
        let key_file = wg_key_file(&data).to_string_lossy().into_owned();
        let class_ports = self
            .cfg
            .class_ports
            .clone()
            .unwrap_or_else(default_class_ports);
        let my_ip = crate::firewall::server_ip(me).ok();
        let runner = node.runner();
        let existing = match runner
            .exec("ip", &["-o", "link", "show", "type", "wireguard"])
            .await
        {
            Ok(text) => parse_interfaces(&text),
            Err(e) => {
                self.inner.mem.lock().listed = true;
                if !wanted.is_empty() {
                    out.errors
                        .push(format!("cannot list WireGuard interfaces: {e}"));
                }
                return;
            }
        };
        self.inner.mem.lock().listed = true;
        let mut keep = BTreeSet::new();
        for t in &wanted {
            let dev = t.side.interface();
            keep.insert(dev.clone());
            let ranges = carried_ranges(t, &class_ports);
            let carry = !ranges.is_empty() && my_ip.is_some();
            let signature = serde_json::to_string(&(t, &ranges)).unwrap_or_default();
            let done = existing.contains(&dev)
                && self.inner.mem.lock().tunnels.get(&dev) == Some(&signature);
            if !done {
                let mut ok = true;
                for (program, args) in
                    carrying_commands(t, &key_file, existing.contains(&dev), carry)
                {
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    if let Err(e) = runner.exec(&program, &args).await {
                        out.errors
                            .push(format!("tunnel to {}: {program}: {e}", t.side.peer));
                        ok = false;
                        break;
                    }
                }
                if ok {
                    if let Ok(peers) = runner.exec("wg", &["show", &dev, "peers"]).await {
                        for stale in stale_peers(&peers, &t.peer_public) {
                            let _ = runner
                                .exec("wg", &["set", &dev, "peer", &stale, "remove"])
                                .await;
                        }
                    }
                    self.inner.mem.lock().tunnels.insert(dev.clone(), signature);
                }
            }
            let seen = runner
                .exec("wg", &["show", &dev, "latest-handshakes"])
                .await
                .map(|t| parse_handshakes(&t))
                .unwrap_or_default();
            let now_s = ctx.now_ms / 1000;
            let last = seen.get(&t.peer_public).copied().unwrap_or(0);
            let fresh = last > 0 && now_s.saturating_sub(last) < HANDSHAKE_FRESH_S;
            out.services.push(ServiceReport {
                name: format!("wg-{}", t.side.peer),
                kind: "wireguard".into(),
                healthy: fresh,
                role: t.classes.iter().cloned().collect::<Vec<_>>().join(","),
                detail: if last == 0 {
                    format!("{dev} {} no handshake yet", t.side.address)
                } else {
                    format!(
                        "{dev} {} handshake {}s ago",
                        t.side.address,
                        now_s.saturating_sub(last)
                    )
                },
            });
        }
        for dev in existing.difference(&keep) {
            let (program, args) = down_command(dev);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match runner.exec(&program, &args).await {
                Ok(_) => {
                    self.inner.mem.lock().tunnels.remove(dev);
                }
                Err(e) => out.errors.push(format!("cannot remove {dev}: {e}")),
            }
        }
        self.inner
            .mem
            .lock()
            .tunnels
            .retain(|dev, _| keep.contains(dev));
        let Some(my_ip) = my_ip else {
            return;
        };
        let plan: Vec<(String, Vec<String>)> = wanted
            .iter()
            .flat_map(|t| class_route_commands(t, my_ip, &carried_ranges(t, &class_ports)))
            .collect();
        let signature = serde_json::to_string(&plan).unwrap_or_default();
        if self.inner.mem.lock().class_routes.as_deref() == Some(signature.as_str()) {
            return;
        }
        for v6 in [false, true] {
            let (program, args) = clear_rule_command(v6);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            for _ in 0..512 {
                if runner.exec(&program, &args).await.is_err() {
                    break;
                }
            }
        }
        let mut ok = true;
        for (program, args) in &plan {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            if let Err(e) = runner.exec(program, &args).await
                && args.get(1..3) != Some(&["route", "flush"][..])
            {
                out.errors
                    .push(format!("tunnel routes: {program} {}: {e}", args.join(" ")));
                ok = false;
            }
        }
        if ok {
            self.inner.mem.lock().class_routes = Some(signature);
        }
    }
}

fn fill_snapshot(status: &mut ZitiStatus, snap: &Snapshot) {
    status.services = snap.state.services.keys().cloned().collect();
    status.routers = snap
        .routers
        .iter()
        .filter(|(_, r)| r.managed)
        .map(|(name, r)| RouterStatus {
            name: name.clone(),
            online: r.online,
            enrolled: r.verified,
        })
        .collect();
    status.identities = snap
        .identities
        .iter()
        .filter(|(_, i)| i.managed)
        .map(|(name, i)| IdentityStatus {
            name: name.clone(),
            enrolled: i.enrolled,
            online: i.online,
            device: i.device,
        })
        .collect();
}

async fn cluster_list(runner: &dyn Runner) -> Result<Vec<ClusterMember>, String> {
    runner
        .exec(
            "podman",
            &["exec", CONTROLLER_UNIT, "ziti", "agent", "cluster", "list"],
        )
        .await
        .map(|t| parse_cluster(&t))
        .map_err(|e| e.to_string())
}

async fn sync_cluster(
    runner: &dyn Runner,
    seats: &[ControllerSeat],
    me: &ServerId,
    port: u16,
) -> (Vec<ClusterMember>, Vec<String>) {
    let members = match cluster_list(runner).await {
        Ok(m) => m,
        Err(e) => return (Vec::new(), vec![format!("cannot list controllers: {e}")]),
    };
    let mut errors = Vec::new();
    let mut changed = false;
    let wanted: BTreeSet<&str> = seats.iter().map(|s| s.node.as_str()).collect();
    for seat in seats.iter().filter(|s| &s.server != me) {
        if members.iter().any(|m| m.id == seat.node) {
            continue;
        }
        let address = format!("tls:{}", hostport(&seat.host, port));
        match runner
            .exec(
                "podman",
                &[
                    "exec",
                    CONTROLLER_UNIT,
                    "ziti",
                    "agent",
                    "cluster",
                    "add",
                    &address,
                ],
            )
            .await
        {
            Ok(_) => changed = true,
            Err(e) => errors.push(format!("cannot add controller {}: {e}", seat.node)),
        }
    }
    let mine = crate::cluster::controller_node(me);
    for member in &members {
        if member.id == mine
            || wanted.contains(member.id.as_str())
            || !member.id.starts_with("ctrl-")
        {
            continue;
        }
        match runner
            .exec(
                "podman",
                &[
                    "exec",
                    CONTROLLER_UNIT,
                    "ziti",
                    "agent",
                    "cluster",
                    "remove",
                    &member.id,
                ],
            )
            .await
        {
            Ok(_) => changed = true,
            Err(e) => errors.push(format!("cannot remove controller {}: {e}", member.id)),
        }
    }
    if changed && let Ok(m) = cluster_list(runner).await {
        return (m, errors);
    }
    (members, errors)
}

#[async_trait]
impl Duty for NetDuty {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome {
        let mut out = DutyOutcome::default();
        let Some(me) = ctx
            .me()
            .filter(|m| m.state != ServerState::Removed)
            .cloned()
        else {
            return out;
        };
        let node = ctx.node;
        match self.wg_key(node).await {
            Ok(key) => {
                if me.wg_public.as_deref() != Some(key.public_key.as_str()) {
                    out.drafts.push(Draft::new(Action::WgKeySet {
                        server: me.id.clone(),
                        public_key: key.public_key,
                    }));
                }
            }
            Err(e) => out.errors.push(format!("WireGuard key: {e}")),
        }
        let faces = self.observe_faces(ctx);
        out.services.push(ServiceReport {
            name: "ziti-faces".into(),
            kind: "faces".into(),
            healthy: true,
            role: me.cell.to_string(),
            detail: faces
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
        });
        let seats = controller_seats(ctx.state);
        let applier = applier(ctx.state, &seats);
        if applier.as_ref().is_some_and(|a| a.server == me.id) || node.simulated() {
            let comps = placements(ctx.state, ctx.placement);
            match desired_state(ctx.state, &comps, &self.options()) {
                Ok(d) => self.inner.mem.lock().desired = Some(d),
                Err(e) => out.errors.push(format!("OpenZiti desired state: {e}")),
            }
        }
        if node.simulated() {
            let identity = server_identity(&me.id);
            if !seats.is_empty() && me.ziti.as_deref() != Some(identity.as_str()) {
                out.drafts.push(Draft::new(Action::ZitiEnrolled {
                    server: me.id.clone(),
                    identity,
                }));
            }
        } else {
            self.real(ctx, &me, &seats, faces, &mut out).await;
        }
        if ctx.controller {
            self.decide_tunnels(ctx, &mut out).await;
        }
        if !node.simulated() && self.cfg.wireguard {
            self.apply_tunnels(ctx, &me, &mut out).await;
        }
        out
    }

    async fn handle(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        call: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        self.answer(node, from, call, body).await
    }

    async fn local(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        body: Value,
    ) -> Result<Value, DutyError> {
        match call {
            "status" => {
                let status = self.status(node).await?;
                serde_json::to_value(status).map_err(failed)
            }
            "device_token" => {
                let admin = body
                    .get("admin")
                    .and_then(Value::as_str)
                    .ok_or_else(|| bad("admin is missing"))?;
                let admin = AdminId::new(admin).map_err(bad)?;
                let device = body
                    .get("device")
                    .and_then(Value::as_str)
                    .ok_or_else(|| bad("device is missing"))?
                    .to_string();
                let token = self.device_token(node, admin, device).await?;
                Ok(json!({ "identity": token.identity, "jwt": token.jwt }))
            }
            other => Err(DutyError::NotFound(format!("{NAME}/{other}"))),
        }
    }
}

impl From<NetError> for DutyError {
    fn from(e: NetError) -> Self {
        DutyError::Failed(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_cell::Assignment;
    use celliary_core::fixture::Fixture;
    use celliary_core::{AppId, Author, LevelId, LevelKind};

    #[test]
    fn reads_the_cluster_table() {
        let text = "╭──────────┬─────────────────────────────┬───────┬────────┬─────────┬───────────┬───────────╮\n\
│ ID       │ ADDRESS                     │ VOTER │ LEADER │ VERSION │ CONNECTED │ PREFERRED │\n\
├──────────┼─────────────────────────────┼───────┼────────┼─────────┼───────────┼───────────┤\n\
│ ctrl-one │ tls:celliary-net-ctrl1:1280 │ true  │ true   │ v2.0.9  │ true      │ false     │\n\
│ ctrl-two │ tls:10.0.0.12:1280          │ true  │ false  │ v2.0.9  │ false     │ false     │\n\
╰──────────┴─────────────────────────────┴───────┴────────┴─────────┴───────────┴───────────╯\n";
        assert_eq!(
            parse_cluster(text),
            vec![
                ClusterMember {
                    id: "ctrl-one".into(),
                    address: "tls:celliary-net-ctrl1:1280".into(),
                    leader: true,
                    connected: true,
                },
                ClusterMember {
                    id: "ctrl-two".into(),
                    address: "tls:10.0.0.12:1280".into(),
                    leader: false,
                    connected: false,
                },
            ]
        );
        assert!(parse_cluster("no table here").is_empty());
    }

    #[test]
    fn placements_carry_manifest_ports_and_servers() {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("mad", "eu", "Madrid", 40.4, -3.7);
        f.root_write(Action::LevelCreate {
            level: LevelId::new("prod").unwrap(),
            name: "Production".into(),
            kind: LevelKind::Production,
            priority: 0,
            servers: None,
            domain_prefix: None,
            resource_share: 100,
        });
        f.write(
            &mad[0],
            Author::Admin(AdminId::new("owner").unwrap()),
            Action::AppDeploy {
                level: LevelId::new("prod").unwrap(),
                app: AppId::new("shop").unwrap(),
                manifest: "[app]\nname = \"shop\"\ncells = [\"mad\"]\n\n[component.web]\nimage = \"x@sha256:1\"\nports = { http = 8080, admin = 9090 }\n\n[component.worker]\nimage = \"x@sha256:2\"\n".into(),
                version: "1".into(),
            },
        );
        let state = f.state();
        let assign = |component: &str, server: &ServerId, slot| Assignment {
            level: LevelId::new("prod").unwrap(),
            app: AppId::new("shop").unwrap(),
            component: component.into(),
            cell: CellId::new("mad").unwrap(),
            server: server.clone(),
            slot,
        };
        let placement = Placement {
            assignments: vec![
                assign("web", &mad[0], 0),
                assign("web", &mad[2], 1),
                assign("worker", &mad[1], 0),
            ],
            unplaced: Vec::new(),
        };
        let placed = placements(&state, &placement);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].service_name(), "prod.shop.web");
        assert_eq!(placed[0].ports, BTreeSet::from([8080, 9090]));
        assert_eq!(
            placed[0].servers,
            BTreeSet::from([mad[0].clone(), mad[2].clone()])
        );
        assert!(!placed[0].public);
        let desired = desired_state(&state, &placed, &ZitiOptions::default()).unwrap();
        assert!(check_level_isolation(&desired).is_ok());
    }

    #[test]
    fn passwords_are_long_and_fresh() {
        let (a, b) = (generate_password(), generate_password());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        assert!(
            a.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
    }

    #[test]
    fn config_has_defaults_and_ignores_unknown_fields() {
        let cfg: Config = serde_json::from_value(json!({})).unwrap();
        assert_eq!(cfg, Config::default());
        assert!(cfg.enabled && cfg.wireguard);
        let cfg: Config = serde_json::from_value(
            json!({ "tunneler": "run-host", "ports": { "controller": 1281 }, "images": { "router": "r:1" } }),
        )
        .unwrap();
        assert_eq!(cfg.tunneler, TunnelerMode::RunHost);
        assert_eq!(cfg.ports.controller, 1281);
        assert_eq!(cfg.ports.edge, 3022);
        assert_eq!(cfg.images.router, "r:1");
        assert_eq!(
            serde_json::from_value::<Config>(json!({ "nope": 1 })).unwrap(),
            Config::default()
        );
        assert!(
            duties(&Config {
                enabled: false,
                ..Config::default()
            })
            .is_empty()
        );
        assert_eq!(duties(&Config::default())[0].name(), "net");
    }
}
