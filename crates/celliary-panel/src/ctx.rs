use crate::auth::AuthState;
use async_trait::async_trait;
use celliary_cell::{Demand, Placement, Policy, place};
use celliary_core::crypto::KeyPair;
use celliary_core::*;
use celliary_journal::Journal;
use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

pub type DemandFn = Arc<dyn Fn(&CombState) -> Vec<Demand> + Send + Sync>;
pub type NowFn = Arc<dyn Fn() -> u64 + Send + Sync>;
pub type Reports = Arc<RwLock<BTreeMap<ServerId, ServerReport>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObsError {
    BadRequest(String),
    Upstream(String),
}

impl From<String> for ObsError {
    fn from(s: String) -> Self {
        Self::BadRequest(s)
    }
}

impl From<&str> for ObsError {
    fn from(s: &str) -> Self {
        Self::BadRequest(s.to_string())
    }
}

#[async_trait]
pub trait Observability: Send + Sync {
    async fn query(&self, what: &str, params: &BTreeMap<String, String>)
    -> Result<Value, ObsError>;
}

#[async_trait]
pub trait RemoteLive: Send + Sync {
    async fn reports_of(&self, cell: &CellId) -> Option<BTreeMap<ServerId, ServerReport>>;
}

#[async_trait]
pub trait NodeTools: Send + Sync {
    async fn duty(&self, duty: &str, call: &str, body: Value) -> Result<Value, (u16, String)>;
    async fn duty_at(
        &self,
        _server: &ServerId,
        _duty: &str,
        _call: &str,
        _body: Value,
    ) -> Result<Value, (u16, String)> {
        Err((501, "this panel cannot call other servers".into()))
    }
}

pub trait ManifestTools: Send + Sync {
    fn validate(&self, format: &str, name: &str, text: &str) -> Value;
}

#[derive(Clone)]
pub struct Panel {
    pub journal: Arc<Journal>,
    pub reports: Reports,
    pub demands: DemandFn,
    pub node_key: KeyPair,
    pub now: NowFn,
    pub auth: Arc<Mutex<AuthState>>,
    pub policy: Policy,
    pub obs: Option<Arc<dyn Observability>>,
    pub remote: Option<Arc<dyn RemoteLive>>,
    pub manifests: Option<Arc<dyn ManifestTools>>,
    pub tools: Option<Arc<dyn NodeTools>>,
    pub ui_dir: Option<PathBuf>,
    pub token_ttl_ms: u64,
    pub passkeys: crate::auth::PasskeySettings,
}

impl Panel {
    pub fn new(
        journal: Arc<Journal>,
        node_key: KeyPair,
        reports: Reports,
        demands: DemandFn,
        now: NowFn,
    ) -> Self {
        Self {
            journal,
            reports,
            demands,
            node_key,
            now,
            auth: Arc::default(),
            policy: Policy::default(),
            obs: None,
            remote: None,
            manifests: None,
            tools: None,
            ui_dir: None,
            token_ttl_ms: 12 * 3_600_000,
            passkeys: Default::default(),
        }
    }

    pub fn now_ms(&self) -> u64 {
        (self.now)()
    }

    pub fn me(&self) -> Option<(ServerId, CellId)> {
        self.journal.identity()
    }

    pub fn placement(&self, state: &CombState) -> (Vec<Demand>, Placement) {
        let demands = (self.demands)(state);
        let placement = place(state, &demands);
        (demands, placement)
    }

    pub fn reports(&self) -> BTreeMap<ServerId, ServerReport> {
        self.reports.read().clone()
    }
}
