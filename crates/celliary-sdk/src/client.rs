use crate::cellmap::CellMap;
use crate::core::{ClaimOutcome, FeedOut, UnitInfo};
use crate::epoch::{Home, UnitView};
use crate::handoff::{Enqueued, ItemType};
use crate::ids::{Recipient, UnitRef};
use crate::names::{Holder, NameView};
use crate::relocation::{Relocation, digest};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use celliary_core::{CellId, ServerId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const ENV_URL: &str = "CELLIARY_AGENT_URL";
pub const ENV_TOKEN: &str = "CELLIARY_APP_TOKEN";
pub const ENV_LEVEL: &str = "CELLIARY_LEVEL";
pub const ENV_APP: &str = "CELLIARY_APP";
pub const ENV_CELL: &str = "CELLIARY_CELL";
pub const ENV_SERVER: &str = "CELLIARY_SERVER";

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ClientError {
    #[error("the unit lives in cell {} at epoch {}", home.cell, home.epoch)]
    Moved { home: Home },
    #[error("the unit is fenced by relocation {relocation}")]
    Fenced { relocation: String, retry_ms: u64 },
    #[error("the agent knows epoch {known} only")]
    Behind { known: u64, retry_ms: u64 },
    #[error("the name is held by {}/{} in cell {}", holder.kind, holder.unit, holder.cell)]
    Taken { holder: Holder },
    #[error("the unit already exists in cell {} at epoch {}", home.cell, home.epoch)]
    Exists { home: Home },
    #[error("too large: the limit is {limit} bytes")]
    TooLarge { limit: u64 },
    #[error("{code}: {message}")]
    Api {
        status: u16,
        code: String,
        message: String,
    },
    #[error("cannot reach the agent: {0}")]
    Transport(String),
    #[error("{0}")]
    Config(String),
    #[error("unexpected reply: {0}")]
    Decode(String),
}

impl ClientError {
    pub fn code(&self) -> &str {
        match self {
            ClientError::Moved { .. } => "moved",
            ClientError::Fenced { .. } => "fenced",
            ClientError::Behind { .. } => "behind",
            ClientError::Taken { .. } => "taken",
            ClientError::Exists { .. } => "exists",
            ClientError::TooLarge { .. } => "too_large",
            ClientError::Api { code, .. } => code,
            ClientError::Transport(_) => "transport",
            ClientError::Config(_) => "config",
            ClientError::Decode(_) => "decode",
        }
    }

    pub fn retryable(&self) -> bool {
        matches!(
            self,
            ClientError::Fenced { .. } | ClientError::Behind { .. } | ClientError::Transport(_)
        ) || matches!(self, ClientError::Api { code, .. } if code == "unavailable")
    }

    fn from_reply(status: u16, v: &Value) -> ClientError {
        let code = v["error"].as_str().unwrap_or("error").to_string();
        let message = v["message"].as_str().unwrap_or("").to_string();
        let d = &v["details"];
        let retry_ms = d["retry_ms"].as_u64().unwrap_or(1_000);
        fn parse<T: DeserializeOwned>(d: &Value, field: &str) -> Option<T> {
            serde_json::from_value(d[field].clone()).ok()
        }
        match code.as_str() {
            "moved" => parse(d, "home").map(|home| ClientError::Moved { home }),
            "exists" => parse(d, "home").map(|home| ClientError::Exists { home }),
            "taken" => parse(d, "holder").map(|holder| ClientError::Taken { holder }),
            "fenced" => Some(ClientError::Fenced {
                relocation: d["relocation"].as_str().unwrap_or("").to_string(),
                retry_ms,
            }),
            "behind" => Some(ClientError::Behind {
                known: d["known"].as_u64().unwrap_or(0),
                retry_ms,
            }),
            "too_large" => Some(ClientError::TooLarge {
                limit: d["limit"].as_u64().unwrap_or(0),
            }),
            _ => None,
        }
        .unwrap_or(ClientError::Api {
            status,
            code,
            message,
        })
    }
}

pub type ClientResult<T> = Result<T, ClientError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Env {
    pub agent_url: String,
    pub token: String,
    pub level: String,
    pub app: String,
    pub cell: Option<String>,
    pub server: Option<String>,
}

impl Env {
    pub fn from_env() -> ClientResult<Env> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> ClientResult<Env> {
        let need = |k: &str| {
            get(k).filter(|v| !v.is_empty()).ok_or_else(|| {
                ClientError::Config(format!(
                    "{k} is not set; is the application declared with units?"
                ))
            })
        };
        Ok(Env {
            agent_url: need(ENV_URL)?,
            token: need(ENV_TOKEN)?,
            level: need(ENV_LEVEL)?,
            app: need(ENV_APP)?,
            cell: get(ENV_CELL),
            server: get(ENV_SERVER),
        })
    }

    pub fn from_unit_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> ClientResult<Env> {
        let map: BTreeMap<String, String> = lines
            .into_iter()
            .filter_map(|l| l.trim().strip_prefix("Environment="))
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Self::from_lookup(|k| map.get(k).cloned())
    }
}

#[async_trait]
pub trait Transport: Send + Sync {
    async fn send(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> ClientResult<(u16, Value)>;
}

pub struct HttpTransport {
    base: String,
    http: reqwest::Client,
}

impl HttpTransport {
    pub fn new(base: &str) -> ClientResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| ClientError::Config(e.to_string()))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            http,
        })
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn send(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> ClientResult<(u16, Value)> {
        let m = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|e| ClientError::Config(e.to_string()))?;
        let mut req = self
            .http
            .request(m, format!("{}{path}", self.base))
            .bearer_auth(token);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        let v = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).map_err(|e| ClientError::Decode(e.to_string()))?
        };
        Ok((status, v))
    }
}

pub struct RouterTransport {
    router: axum::Router,
}

impl RouterTransport {
    pub fn new(router: axum::Router) -> Self {
        Self { router }
    }
}

#[async_trait]
impl Transport for RouterTransport {
    async fn send(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> ClientResult<(u16, Value)> {
        use tower::ServiceExt;
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"));
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                axum::body::Body::from(
                    serde_json::to_vec(&b).map_err(|e| ClientError::Decode(e.to_string()))?,
                )
            }
            None => axum::body::Body::empty(),
        };
        let req = req
            .body(body)
            .map_err(|e| ClientError::Config(e.to_string()))?;
        let resp = self
            .router
            .clone()
            .oneshot(req)
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        let v = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or_else(
                |_| json!({ "error": "decode", "message": String::from_utf8_lossy(&bytes) }),
            )
        };
        Ok((status, v))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoAmI {
    pub level: String,
    pub app: String,
    pub issuer: ServerId,
    pub server: ServerId,
    pub cell: CellId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    pub relocation: String,
    pub unit: UnitRef,
    pub epoch: u64,
    pub from: CellId,
    pub server: ServerId,
}

#[derive(Clone)]
pub struct Client {
    pub env: Env,
    transport: Arc<dyn Transport>,
}

fn seg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl Client {
    pub fn new(env: Env, transport: Arc<dyn Transport>) -> Self {
        Self { env, transport }
    }

    pub fn from_env() -> ClientResult<Self> {
        let env = Env::from_env()?;
        let t = HttpTransport::new(&env.agent_url)?;
        Ok(Self::new(env, Arc::new(t)))
    }

    pub fn http(env: Env) -> ClientResult<Self> {
        let t = HttpTransport::new(&env.agent_url)?;
        Ok(Self::new(env, Arc::new(t)))
    }

    async fn call<R: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> ClientResult<R> {
        let (status, v) = self
            .transport
            .send(method, &format!("/app/v1{path}"), &self.env.token, body)
            .await?;
        if !(200..300).contains(&status) {
            return Err(ClientError::from_reply(status, &v));
        }
        serde_json::from_value(v).map_err(|e| ClientError::Decode(e.to_string()))
    }

    pub async fn whoami(&self) -> ClientResult<WhoAmI> {
        self.call("GET", "/whoami", None).await
    }

    pub async fn units(&self, kind: Option<&str>) -> ClientResult<Vec<UnitView>> {
        let q = kind
            .map(|k| format!("?kind={}", seg(k)))
            .unwrap_or_default();
        let v: Value = self.call("GET", &format!("/units{q}"), None).await?;
        serde_json::from_value(v["units"].clone()).map_err(|e| ClientError::Decode(e.to_string()))
    }

    pub async fn unit(&self, unit: &UnitRef) -> ClientResult<UnitInfo> {
        self.call(
            "GET",
            &format!("/units/{}/{}", seg(&unit.kind), seg(&unit.unit)),
            None,
        )
        .await
    }

    pub async fn create(&self, unit: &UnitRef) -> ClientResult<UnitInfo> {
        self.call(
            "PUT",
            &format!("/units/{}/{}", seg(&unit.kind), seg(&unit.unit)),
            None,
        )
        .await
    }

    pub async fn guard(&self, unit: &UnitRef, epoch: u64) -> ClientResult<u64> {
        let v: Value = self
            .call(
                "POST",
                &format!("/units/{}/{}/guard", seg(&unit.kind), seg(&unit.unit)),
                Some(json!({ "epoch": epoch })),
            )
            .await?;
        v["epoch"]
            .as_u64()
            .ok_or_else(|| ClientError::Decode("no epoch".into()))
    }

    pub async fn relocate(&self, unit: &UnitRef, to: &CellId) -> ClientResult<Relocation> {
        self.call(
            "POST",
            &format!("/units/{}/{}/relocate", seg(&unit.kind), seg(&unit.unit)),
            Some(json!({ "to": to })),
        )
        .await
    }

    pub async fn failover(&self, unit: &UnitRef) -> ClientResult<UnitInfo> {
        self.call(
            "POST",
            &format!("/units/{}/{}/failover", seg(&unit.kind), seg(&unit.unit)),
            None,
        )
        .await
    }

    pub async fn relocation(&self, id: &str) -> ClientResult<Relocation> {
        self.call("GET", &format!("/relocations/{}", seg(id)), None)
            .await
    }

    pub async fn upload_bundle(&self, id: &str, bundle: &[u8]) -> ClientResult<()> {
        let _: Value = self
            .call(
                "POST",
                &format!("/relocations/{}/bundle", seg(id)),
                Some(json!({ "bundle": B64.encode(bundle), "digest": digest(bundle) })),
            )
            .await?;
        Ok(())
    }

    pub async fn imported(&self, id: &str, server: &ServerId) -> ClientResult<()> {
        let _: Value = self
            .call(
                "POST",
                &format!("/relocations/{}/imported", seg(id)),
                Some(json!({ "server": server })),
            )
            .await?;
        Ok(())
    }

    pub async fn abort(&self, id: &str) -> ClientResult<Relocation> {
        self.call("POST", &format!("/relocations/{}/abort", seg(id)), None)
            .await
    }

    pub async fn name(&self, space: &str, name: &str) -> ClientResult<NameView> {
        self.call("GET", &format!("/names/{}/{}", seg(space), seg(name)), None)
            .await
    }

    pub async fn claim(
        &self,
        space: &str,
        name: &str,
        unit: &UnitRef,
    ) -> ClientResult<ClaimOutcome> {
        self.call(
            "POST",
            &format!("/names/{}/{}/claim", seg(space), seg(name)),
            Some(json!({ "kind": unit.kind, "unit": unit.unit })),
        )
        .await
    }

    pub async fn release(&self, space: &str, name: &str, unit: &UnitRef) -> ClientResult<()> {
        let _: Value = self
            .call(
                "POST",
                &format!("/names/{}/{}/release", seg(space), seg(name)),
                Some(json!({ "kind": unit.kind, "unit": unit.unit })),
            )
            .await?;
        Ok(())
    }

    pub async fn handoff(&self, to: &Recipient, op: &str, body: Value) -> ClientResult<Enqueued> {
        self.call(
            "POST",
            "/handoff",
            Some(json!({ "to": to, "op": op, "body": body })),
        )
        .await
    }

    pub async fn merge(&self, to: &Recipient, op: &str, body: Value) -> ClientResult<Enqueued> {
        self.call(
            "POST",
            "/handoff",
            Some(json!({ "to": to, "op": op, "body": body, "merge": true })),
        )
        .await
    }

    pub async fn feed(&self, limit: usize) -> ClientResult<Vec<FeedOut>> {
        let v: Value = self
            .call("GET", &format!("/feed?limit={limit}"), None)
            .await?;
        serde_json::from_value(v["items"].clone()).map_err(|e| ClientError::Decode(e.to_string()))
    }

    pub async fn ack(&self, items: &[(ServerId, u64)]) -> ClientResult<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        let list: Vec<Value> = items
            .iter()
            .map(|(s, id)| json!({ "server": s, "id": id }))
            .collect();
        let v: Value = self
            .call("POST", "/feed/ack", Some(json!({ "items": list })))
            .await?;
        Ok(v["acked"].as_u64().unwrap_or(0) as usize)
    }

    pub async fn cellmap(&self) -> ClientResult<CellMap> {
        self.call("GET", "/cellmap", None).await
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub op: String,
    pub body: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LostUnit {
    pub unit: UnitRef,
    pub lost_epoch: u64,
    pub home: Home,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LostName {
    pub space: String,
    pub name: String,
    pub unit: UnitRef,
    pub winner: Holder,
}

#[async_trait]
pub trait Handler: Send + Sync {
    async fn export(&self, unit: &UnitRef, epoch: u64) -> Result<Vec<u8>, String>;

    async fn import(&self, import: &Import, bundle: &[u8]) -> Result<(), String>;

    async fn discard(&self, unit: &UnitRef, upto_epoch: u64) -> Result<(), String>;

    async fn receive(&self, item: &FeedOut) -> Result<(), String>;

    async fn diverged(&self, lost: &LostUnit) -> Result<Vec<Change>, String> {
        let _ = lost;
        Ok(Vec::new())
    }

    async fn merge(&self, item: &FeedOut) -> Result<(), String> {
        self.receive(item).await
    }

    async fn name_lost(&self, lost: &LostName) -> Result<(), String> {
        let _ = lost;
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StepReport {
    pub handled: usize,
    pub failed: Vec<String>,
}

#[derive(Clone)]
pub struct Worker {
    pub client: Client,
    kinds: BTreeMap<String, Arc<dyn Handler>>,
    cell: Option<Arc<dyn Handler>>,
    pub batch: usize,
}

impl Worker {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            kinds: BTreeMap::new(),
            cell: None,
            batch: 50,
        }
    }

    pub fn kind(mut self, kind: &str, handler: Arc<dyn Handler>) -> Self {
        self.kinds.insert(kind.to_string(), handler);
        self
    }

    pub fn cell_handler(mut self, handler: Arc<dyn Handler>) -> Self {
        self.cell = Some(handler);
        self
    }

    fn by_kind(&self, kind: &str) -> Result<&Arc<dyn Handler>, String> {
        self.kinds
            .get(kind)
            .ok_or_else(|| format!("no handler for units of kind {kind}"))
    }

    fn unit_in(body: &Value) -> Result<UnitRef, String> {
        let kind = body["kind"].as_str().ok_or("no kind")?;
        let unit = body["unit"].as_str().ok_or("no unit")?;
        UnitRef::new(kind, unit).map_err(|e| e.to_string())
    }

    async fn one(&self, item: &FeedOut) -> Result<(), String> {
        let b = &item.body;
        match item.kind {
            ItemType::Export => {
                let unit = Self::unit_in(b)?;
                let id = b["relocation"].as_str().ok_or("no relocation")?;
                let epoch = b["epoch"].as_u64().unwrap_or(0);
                let h = self.by_kind(&unit.kind)?;
                let bundle = h.export(&unit, epoch).await?;
                match self.client.upload_bundle(id, &bundle).await {
                    Ok(()) => Ok(()),
                    Err(ClientError::Api { code, .. })
                        if code == "conflict" || code == "not_found" =>
                    {
                        Ok(())
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            ItemType::Import => {
                let unit = Self::unit_in(b)?;
                let import = Import {
                    relocation: b["relocation"].as_str().ok_or("no relocation")?.to_string(),
                    unit: unit.clone(),
                    epoch: b["epoch"].as_u64().unwrap_or(0),
                    from: serde_json::from_value(b["from"].clone()).map_err(|e| e.to_string())?,
                    server: serde_json::from_value(b["server"].clone())
                        .map_err(|e| e.to_string())?,
                };
                let bundle = B64
                    .decode(b["bundle"].as_str().unwrap_or("").as_bytes())
                    .map_err(|e| e.to_string())?;
                let h = self.by_kind(&unit.kind)?;
                h.import(&import, &bundle).await?;
                match self
                    .client
                    .imported(&import.relocation, &import.server)
                    .await
                {
                    Ok(()) => Ok(()),
                    Err(ClientError::Api { code, .. })
                        if code == "conflict" || code == "not_found" =>
                    {
                        h.discard(&unit, import.epoch).await
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            ItemType::UnitLost => {
                let unit = Self::unit_in(b)?;
                let lost = LostUnit {
                    unit: unit.clone(),
                    lost_epoch: b["lost_epoch"].as_u64().unwrap_or(0),
                    home: serde_json::from_value(b["home"].clone()).map_err(|e| e.to_string())?,
                };
                let h = self.by_kind(&unit.kind)?;
                let changes = h.diverged(&lost).await?;
                let to = Recipient::Unit(unit.clone());
                for c in changes {
                    let op = format!("merge/{}/{}", lost.lost_epoch, c.op);
                    self.client
                        .merge(&to, &op, c.body)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                h.discard(&unit, lost.lost_epoch).await
            }
            ItemType::NameLost => {
                let unit = Self::unit_in(b)?;
                let lost = LostName {
                    space: b["space"].as_str().unwrap_or("").to_string(),
                    name: b["name"].as_str().unwrap_or("").to_string(),
                    unit: unit.clone(),
                    winner: serde_json::from_value(b["winner"].clone())
                        .map_err(|e| e.to_string())?,
                };
                self.by_kind(&unit.kind)?.name_lost(&lost).await
            }
            ItemType::Handoff | ItemType::Merge => {
                let h = match &item.recipient {
                    Recipient::Unit(u) => self.by_kind(&u.kind)?,
                    Recipient::Cell(_) => self
                        .cell
                        .as_ref()
                        .ok_or("no handler for items addressed to the cell")?,
                };
                if item.kind == ItemType::Merge {
                    h.merge(item).await
                } else {
                    h.receive(item).await
                }
            }
        }
    }

    pub async fn step(&self) -> ClientResult<StepReport> {
        let items = self.client.feed(self.batch).await?;
        let mut done = Vec::new();
        let mut report = StepReport::default();
        for item in &items {
            match self.one(item).await {
                Ok(()) => done.push((item.server.clone(), item.id)),
                Err(e) => report
                    .failed
                    .push(format!("{} {}: {e}", item.server, item.op)),
            }
        }
        report.handled = done.len();
        self.client.ack(&done).await?;
        Ok(report)
    }

    pub async fn drain(&self, max_steps: usize) -> ClientResult<StepReport> {
        let mut total = StepReport::default();
        for _ in 0..max_steps {
            let r = self.step().await?;
            let idle = r.handled == 0;
            total.handled += r.handled;
            total.failed.extend(r.failed);
            if idle {
                break;
            }
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_is_read_from_unit_lines() {
        let lines = [
            "Environment=CELLIARY_AGENT_URL=http://10.0.0.5:7401",
            "Environment=CELLIARY_APP_TOKEN=cat1.prod.chat.s.sig",
            "Environment=CELLIARY_LEVEL=prod",
            "Environment=CELLIARY_APP=chat",
            "Environment=CELLIARY_CELL=madrid",
            "Image=registry.example/chat",
        ];
        let e = Env::from_unit_lines(lines).unwrap();
        assert_eq!(e.agent_url, "http://10.0.0.5:7401");
        assert_eq!(e.cell.as_deref(), Some("madrid"));
        assert!(Env::from_unit_lines(["Image=x"]).is_err());
    }

    #[test]
    fn error_replies_become_typed_errors() {
        let v = json!({ "error": "moved", "message": "m", "details": { "home": { "cell": "madrid", "epoch": 9 } } });
        match ClientError::from_reply(409, &v) {
            ClientError::Moved { home } => assert_eq!(home.epoch, 9),
            other => panic!("{other:?}"),
        }
        let v = json!({ "error": "fenced", "message": "m", "details": { "epoch": 1, "relocation": "r", "retry_ms": 500 } });
        let e = ClientError::from_reply(423, &v);
        assert!(e.retryable());
        assert_eq!(e.code(), "fenced");
        let v = json!({ "error": "unavailable", "message": "m" });
        assert!(ClientError::from_reply(503, &v).retryable());
        let v = json!({ "error": "forbidden", "message": "m" });
        assert!(!ClientError::from_reply(403, &v).retryable());
    }

    #[test]
    fn path_segments_are_escaped() {
        assert_eq!(seg("a b/c"), "a%20b%2Fc");
        assert_eq!(seg("room-1.x"), "room-1.x");
    }
}
