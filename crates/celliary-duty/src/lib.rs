use async_trait::async_trait;
use celliary_cell::{Demand, Placement};
use celliary_core::action::Draft;
use celliary_core::crypto::KeyPair;
use celliary_core::*;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitSpec {
    pub name: String,
    pub unit: String,
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub name: String,
    pub labels: BTreeMap<String, String>,
    pub up: bool,
    pub healthy: Option<bool>,
}

impl Running {
    pub fn label(&self, key: &str) -> Option<&str> {
        self.labels
            .get(&format!("celliary.{key}"))
            .map(String::as_str)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("{program} failed: {message}")]
    Command { program: String, message: String },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

#[async_trait]
pub trait Runner: Send + Sync {
    async fn running(&self) -> Result<Vec<Running>, RunError>;
    async fn start(&self, spec: &UnitSpec) -> Result<(), RunError>;
    async fn stop(&self, name: &str) -> Result<(), RunError>;
    async fn exec(&self, program: &str, args: &[&str]) -> Result<String, RunError>;
    async fn write(&self, path: &Path, content: &str) -> Result<(), RunError>;
}

#[async_trait]
pub trait SecretStore: Send + Sync {
    async fn read(&self, path: &str) -> Result<Option<BTreeMap<String, String>>, String>;
    async fn write(&self, path: &str, data: &BTreeMap<String, String>) -> Result<u64, String>;
    async fn delete(&self, path: &str) -> Result<(), String>;
    async fn list(&self, prefix: &str) -> Result<Vec<String>, String>;
}

type Versioned = (u64, BTreeMap<String, String>);

#[derive(Default)]
pub struct MemorySecretStore {
    data: Mutex<BTreeMap<String, Versioned>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl SecretStore for MemorySecretStore {
    async fn read(&self, path: &str) -> Result<Option<BTreeMap<String, String>>, String> {
        Ok(self.data.lock().get(path).map(|(_, d)| d.clone()))
    }

    async fn write(&self, path: &str, data: &BTreeMap<String, String>) -> Result<u64, String> {
        let mut all = self.data.lock();
        let version = all.get(path).map(|(v, _)| v + 1).unwrap_or(1);
        all.insert(path.to_string(), (version, data.clone()));
        Ok(version)
    }

    async fn delete(&self, path: &str) -> Result<(), String> {
        self.data.lock().remove(path);
        Ok(())
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .data
            .lock()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }
}

pub async fn get_or_create(
    store: &dyn SecretStore,
    path: &str,
    make: impl FnOnce() -> BTreeMap<String, String> + Send,
) -> Result<BTreeMap<String, String>, String> {
    if let Some(found) = store.read(path).await? {
        return Ok(found);
    }
    let data = make();
    store.write(path, &data).await?;
    Ok(data)
}

pub trait Drain: Send + Sync {
    fn start(&self);
    fn done(&self) -> bool;
    fn stop(&self);
}

#[async_trait]
pub trait NodeHandle: Send + Sync {
    fn server(&self) -> ServerId;
    fn cell(&self) -> CellId;
    fn now_ms(&self) -> u64;
    fn state(&self) -> CombState;
    fn is_controller(&self) -> bool;
    fn key(&self) -> KeyPair;
    fn data_dir(&self) -> Option<PathBuf>;
    fn simulated(&self) -> bool;
    fn runner(&self) -> Arc<dyn Runner>;
    fn secrets(&self) -> Option<Arc<dyn SecretStore>>;
    fn reports(&self) -> BTreeMap<ServerId, ServerReport>;
    fn write(&self, draft: Draft, as_controller: bool) -> Result<Entry, String>;
    fn entries(&self, kinds: &[&str], limit: usize) -> Vec<Entry> {
        let _ = (kinds, limit);
        Vec::new()
    }
    fn drain(&self) -> Option<Arc<dyn Drain>> {
        None
    }
    async fn call(
        &self,
        server: &ServerId,
        duty: &str,
        call: &str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, String>;
}

pub struct DutyCtx<'a> {
    pub node: &'a dyn NodeHandle,
    pub state: &'a CombState,
    pub server: &'a ServerId,
    pub cell: &'a CellId,
    pub placement: &'a Placement,
    pub demands: &'a [Demand],
    pub reports: &'a BTreeMap<ServerId, ServerReport>,
    pub unreachable: &'a [(CellId, Option<u64>)],
    pub controller: bool,
    pub now_ms: u64,
}

impl DutyCtx<'_> {
    pub fn me(&self) -> Option<&ServerInfo> {
        self.state.servers.get(self.server)
    }

    pub fn has_role(&self, role: Role) -> bool {
        self.me()
            .is_some_and(|s| s.has(role) && s.state == ServerState::Active)
    }
}

#[derive(Default, Debug)]
pub struct DutyOutcome {
    pub errors: Vec<String>,
    pub drafts: Vec<Draft>,
    pub controller_drafts: Vec<Draft>,
    pub services: Vec<ServiceReport>,
}

impl DutyOutcome {
    pub fn error(mut self, e: impl Into<String>) -> Self {
        self.errors.push(e.into());
        self
    }

    pub fn merge(&mut self, other: DutyOutcome) {
        self.errors.extend(other.errors);
        self.drafts.extend(other.drafts);
        self.controller_drafts.extend(other.controller_drafts);
        self.services.extend(other.services);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSlot {
    pub level: LevelId,
    pub app: AppId,
    pub component: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DutyCall {
    pub duty: String,
    pub call: String,
    #[serde(with = "body_b64")]
    pub body: Vec<u8>,
}

mod body_b64 {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(body: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(body))
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Body {
        Text(String),
        Bytes(Vec<u8>),
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        match Body::deserialize(d)? {
            Body::Text(t) => STANDARD.decode(t).map_err(serde::de::Error::custom),
            Body::Bytes(b) => Ok(b),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DutyError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("{0}")]
    Failed(String),
}

impl From<String> for DutyError {
    fn from(s: String) -> Self {
        Self::Failed(s)
    }
}

#[async_trait]
pub trait Duty: Send + Sync {
    fn name(&self) -> &'static str;

    fn every_ms(&self) -> u64 {
        10_000
    }

    async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome;

    async fn handle(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        call: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        let _ = (node, from, body);
        Err(DutyError::NotFound(format!("{}/{call}", self.name())))
    }

    async fn local(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        body: Value,
    ) -> Result<Value, DutyError> {
        let _ = (node, body);
        Err(DutyError::NotFound(format!("{}/{call}", self.name())))
    }

    fn container(&self, state: &CombState, server: &ServerId, slot: &AppSlot) -> Vec<String> {
        let _ = (state, server, slot);
        Vec::new()
    }

    fn routes(&self, node: Arc<dyn NodeHandle>) -> Option<axum::Router> {
        let _ = node;
        None
    }

    fn secret_store(&self) -> Option<Arc<dyn SecretStore>> {
        None
    }

    fn openings(&self, state: &CombState, server: &ServerId) -> Vec<Opening> {
        let _ = (state, server);
        Vec::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenFrom {
    Voters,
    Cell,
    Comb,
    Containers,
    Internet,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opening {
    pub from: OpenFrom,
    pub proto: celliary_core::Proto,
    pub low: u16,
    pub high: u16,
    pub note: String,
}

impl Opening {
    pub fn tcp(from: OpenFrom, port: u16, note: &str) -> Self {
        Self::range(from, celliary_core::Proto::Tcp, port, port, note)
    }

    pub fn udp(from: OpenFrom, port: u16, note: &str) -> Self {
        Self::range(from, celliary_core::Proto::Udp, port, port, note)
    }

    pub fn range(
        from: OpenFrom,
        proto: celliary_core::Proto,
        low: u16,
        high: u16,
        note: &str,
    ) -> Self {
        Self {
            from,
            proto,
            low: low.min(high),
            high: low.max(high),
            note: note.to_string(),
        }
    }

    pub fn ports(&self) -> String {
        if self.low == self.high {
            self.low.to_string()
        } else {
            format!("{}-{}", self.low, self.high)
        }
    }
}

pub fn system_labels(duty: &str, unit: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("celliary.system".to_string(), duty.to_string()),
        ("celliary.unit".to_string(), unit.to_string()),
    ])
}

pub async fn reconcile_units(
    runner: &dyn Runner,
    duty: &str,
    wanted: &[UnitSpec],
    applied: &Mutex<BTreeMap<String, String>>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let running = match runner.running().await {
        Ok(r) => r,
        Err(e) => return vec![format!("cannot list containers: {e}")],
    };
    let ours: BTreeMap<String, &Running> = running
        .iter()
        .filter(|r| r.label("system") == Some(duty))
        .map(|r| (r.name.clone(), r))
        .collect();
    for spec in wanted {
        let same = applied.lock().get(&spec.name) == Some(&spec.unit);
        let up = ours.get(&spec.name).is_some_and(|r| r.up);
        if same && up {
            continue;
        }
        if !same && ours.contains_key(&spec.name) {
            let _ = runner.stop(&spec.name).await;
        }
        match runner.start(spec).await {
            Ok(()) => {
                applied.lock().insert(spec.name.clone(), spec.unit.clone());
            }
            Err(e) => errors.push(format!("cannot start {}: {e}", spec.name)),
        }
    }
    for name in ours.keys() {
        if !wanted.iter().any(|w| &w.name == name) {
            match runner.stop(name).await {
                Ok(()) => {
                    applied.lock().remove(name);
                }
                Err(e) => errors.push(format!("cannot stop {name}: {e}")),
            }
        }
    }
    errors
}
