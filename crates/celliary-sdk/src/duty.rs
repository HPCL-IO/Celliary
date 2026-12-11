use crate::core::{Core, ProofSource, agent_url};
use crate::ids::AppRef;
use crate::store::Db;
use crate::token;
use async_trait::async_trait;
use celliary_core::{CombState, ServerId, ServerInfo};
use celliary_duty::{AppSlot, Duty, DutyCtx, DutyError, DutyOutcome, NodeHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

pub const NAME: &str = "sdk";
pub const AGENT_PORT: u16 = 7401;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreChoice {
    #[default]
    Auto,
    Memory,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub tick_ms: u64,
    pub store: StoreChoice,
    pub agent_url: Option<String>,
    pub inject_all: bool,
    pub lease_ms: u64,
    pub retention_ms: u64,
    pub dedup_ms: u64,
    pub max_bundle_bytes: usize,
    pub max_item_bytes: usize,
    pub batch: usize,
    pub fence_timeout_ms: u64,
    pub export_timeout_ms: u64,
    pub settle_ms: u64,
    pub failover_batch: usize,
    pub orphan_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            tick_ms: 2_000,
            store: StoreChoice::Auto,
            agent_url: None,
            inject_all: false,
            lease_ms: 30_000,
            retention_ms: 24 * 3_600_000,
            dedup_ms: 7 * 24 * 3_600_000,
            max_bundle_bytes: 32 << 20,
            max_item_bytes: 1 << 20,
            batch: 100,
            fence_timeout_ms: 60_000,
            export_timeout_ms: 600_000,
            settle_ms: 600_000,
            failover_batch: 200,
            orphan_ms: 600_000,
        }
    }
}

pub fn duties(cfg: &Config) -> Vec<Arc<dyn Duty>> {
    if !cfg.enabled {
        return Vec::new();
    }
    vec![Arc::new(SdkDuty::new(cfg.clone()))]
}

#[derive(Clone)]
pub struct SdkDuty {
    pub core: Arc<Core>,
}

impl SdkDuty {
    pub fn new(cfg: Config) -> Self {
        Self {
            core: Arc::new(Core::new(cfg, None, None)),
        }
    }

    pub fn with(cfg: Config, store: Option<Db>, proofs: Option<ProofSource>) -> Self {
        Self {
            core: Arc::new(Core::new(cfg, store, proofs)),
        }
    }
}

pub fn declares_units(state: &CombState, app: &AppRef) -> bool {
    state
        .apps
        .get(&app.level)
        .and_then(|apps| apps.get(&app.app))
        .and_then(|info| celliary_manifest::parse(&info.manifest).ok())
        .is_some_and(|m| m.components.values().any(|c| c.unit.is_some()))
}

pub fn environment(
    cfg: &Config,
    key: &celliary_core::crypto::KeyPair,
    me: &ServerInfo,
    app: &AppRef,
) -> Vec<String> {
    let url = cfg
        .agent_url
        .clone()
        .unwrap_or_else(|| agent_url(&me.address));
    vec![
        format!("Environment=CELLIARY_AGENT_URL={url}"),
        format!(
            "Environment=CELLIARY_APP_TOKEN={}",
            token::issue(key, &me.id, app)
        ),
        format!("Environment=CELLIARY_LEVEL={}", app.level),
        format!("Environment=CELLIARY_APP={}", app.app),
        format!("Environment=CELLIARY_CELL={}", me.cell),
        format!("Environment=CELLIARY_SERVER={}", me.id),
    ]
}

#[async_trait]
impl Duty for SdkDuty {
    fn name(&self) -> &'static str {
        NAME
    }

    fn openings(&self, state: &CombState, server: &ServerId) -> Vec<celliary_duty::Opening> {
        let _ = (state, server);
        if !self.core.cfg.enabled {
            return Vec::new();
        }
        vec![celliary_duty::Opening::tcp(
            celliary_duty::OpenFrom::Containers,
            AGENT_PORT,
            "application api of the agent",
        )]
    }

    fn every_ms(&self) -> u64 {
        self.core.cfg.tick_ms.max(100)
    }

    async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome {
        self.core.tick(ctx).await
    }

    async fn handle(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        call: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        self.core.handle(node, from, call, body).await
    }

    async fn local(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        body: Value,
    ) -> Result<Value, DutyError> {
        self.core.local(node, call, body).await
    }

    fn container(&self, state: &CombState, server: &ServerId, slot: &AppSlot) -> Vec<String> {
        let app = AppRef::new(slot.level.clone(), slot.app.clone());
        if !self.core.cfg.inject_all && !declares_units(state, &app) {
            return Vec::new();
        }
        let (Some(key), Some(me)) = (self.core.key.get(), state.servers.get(server)) else {
            return Vec::new();
        };
        environment(&self.core.cfg, key, me, &app)
    }

    fn routes(&self, node: Arc<dyn NodeHandle>) -> Option<axum::Router> {
        self.core.remember(node.as_ref());
        let _ = self.core.node.set(node.clone());
        Some(crate::api::router(self.core.clone(), node))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_defaults_are_safe_and_parse_from_toml() {
        let c: Config = toml_like("enabled = false\ntick_ms = 500\nstore = \"memory\"");
        assert!(!c.enabled);
        assert_eq!(c.tick_ms, 500);
        assert_eq!(c.store, StoreChoice::Memory);
        assert!(duties(&c).is_empty());
        let d = Config::default();
        assert!(d.enabled);
        assert_eq!(duties(&d).len(), 1);
        assert_eq!(duties(&d)[0].name(), NAME);
    }

    fn toml_like(text: &str) -> Config {
        let mut v = serde_json::Map::new();
        for line in text.lines() {
            let (k, val) = line.split_once(" = ").unwrap();
            let parsed: Value = serde_json::from_str(val).unwrap_or(Value::String(val.into()));
            v.insert(k.to_string(), parsed);
        }
        serde_json::from_value(Value::Object(v)).unwrap()
    }

    #[test]
    fn agent_urls_follow_the_server_address() {
        assert_eq!(agent_url("10.0.0.5"), "http://10.0.0.5:7401");
        assert_eq!(agent_url("10.0.0.5:9000"), "http://10.0.0.5:9000");
        assert_eq!(agent_url("fd00::5"), "http://[fd00::5]:7401");
        assert_eq!(agent_url("agent.example:7401"), "http://agent.example:7401");
    }
}
