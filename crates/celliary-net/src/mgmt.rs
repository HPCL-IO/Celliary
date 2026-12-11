use crate::NetError;
use crate::ziti::{
    EdgeRouterPolicy, PolicyType, Semantic, ServiceEdgeRouterPolicy, ServicePolicy, ZitiConfig,
    ZitiEdgeRouter, ZitiIdentity, ZitiService, ZitiState,
};
use parking_lot::Mutex;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

pub const TAG: &str = "celliary";
pub const DEVICE_TAG: &str = "celliary-device";
const MANAGEMENT: &str = "/edge/management/v1";
const PAGE: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Config,
    Service,
    Identity,
    EdgeRouter,
    ServicePolicy,
    EdgeRouterPolicy,
    ServiceEdgeRouterPolicy,
}

impl Kind {
    pub const ORDER: [Kind; 7] = [
        Kind::Config,
        Kind::Service,
        Kind::Identity,
        Kind::EdgeRouter,
        Kind::ServicePolicy,
        Kind::EdgeRouterPolicy,
        Kind::ServiceEdgeRouterPolicy,
    ];

    pub fn path(self) -> &'static str {
        match self {
            Kind::Config => "configs",
            Kind::Service => "services",
            Kind::Identity => "identities",
            Kind::EdgeRouter => "edge-routers",
            Kind::ServicePolicy => "service-policies",
            Kind::EdgeRouterPolicy => "edge-router-policies",
            Kind::ServiceEdgeRouterPolicy => "service-edge-router-policies",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ApiOp {
    Create {
        kind: Kind,
        name: String,
        body: Value,
    },
    Update {
        kind: Kind,
        name: String,
        body: Value,
    },
    Delete {
        kind: Kind,
        name: String,
    },
}

impl ApiOp {
    pub fn describe(&self) -> String {
        match self {
            ApiOp::Create { kind, name, .. } => format!("create {} {name}", kind.path()),
            ApiOp::Update { kind, name, .. } => format!("update {} {name}", kind.path()),
            ApiOp::Delete { kind, name } => format!("delete {} {name}", kind.path()),
        }
    }
}

fn tags() -> Value {
    json!({ TAG: "1" })
}

fn roles(items: &BTreeSet<String>) -> Value {
    json!(items.iter().collect::<Vec<_>>())
}

fn semantic(s: Semantic) -> &'static str {
    match s {
        Semantic::AnyOf => "AnyOf",
        Semantic::AllOf => "AllOf",
    }
}

trait ApiEntity: PartialEq {
    const KIND: Kind;
    fn create(&self, name: &str) -> Value;
    fn patch(&self) -> Value;
    fn recreate(&self, _current: &Self) -> bool {
        false
    }
}

impl ApiEntity for ZitiIdentity {
    const KIND: Kind = Kind::Identity;
    fn create(&self, name: &str) -> Value {
        json!({ "name": name, "type": "Default", "isAdmin": false,
                "roleAttributes": roles(&self.role_attributes), "enrollment": { "ott": true }, "tags": tags() })
    }
    fn patch(&self) -> Value {
        json!({ "roleAttributes": roles(&self.role_attributes) })
    }
}

impl ApiEntity for ZitiEdgeRouter {
    const KIND: Kind = Kind::EdgeRouter;
    fn create(&self, name: &str) -> Value {
        json!({ "name": name, "roleAttributes": roles(&self.role_attributes),
                "isTunnelerEnabled": false, "tags": tags() })
    }
    fn patch(&self) -> Value {
        json!({ "roleAttributes": roles(&self.role_attributes) })
    }
}

impl ApiEntity for ZitiConfig {
    const KIND: Kind = Kind::Config;
    fn create(&self, name: &str) -> Value {
        json!({ "name": name, "configTypeId": self.config_type, "data": self.data, "tags": tags() })
    }
    fn patch(&self) -> Value {
        json!({ "data": self.data })
    }
    fn recreate(&self, current: &Self) -> bool {
        self.config_type != current.config_type
    }
}

impl ApiEntity for ZitiService {
    const KIND: Kind = Kind::Service;
    fn create(&self, name: &str) -> Value {
        json!({ "name": name, "roleAttributes": roles(&self.role_attributes),
                "configs": roles(&self.configs), "encryptionRequired": true, "tags": tags() })
    }
    fn patch(&self) -> Value {
        json!({ "roleAttributes": roles(&self.role_attributes), "configs": roles(&self.configs) })
    }
}

impl ApiEntity for ServicePolicy {
    const KIND: Kind = Kind::ServicePolicy;
    fn create(&self, name: &str) -> Value {
        json!({ "name": name, "type": format!("{:?}", self.policy_type), "semantic": semantic(self.semantic),
                "identityRoles": roles(&self.identity_roles), "serviceRoles": roles(&self.service_roles),
                "postureCheckRoles": [], "tags": tags() })
    }
    fn patch(&self) -> Value {
        json!({ "identityRoles": roles(&self.identity_roles), "serviceRoles": roles(&self.service_roles) })
    }
    fn recreate(&self, current: &Self) -> bool {
        (self.policy_type, self.semantic) != (current.policy_type, current.semantic)
    }
}

impl ApiEntity for EdgeRouterPolicy {
    const KIND: Kind = Kind::EdgeRouterPolicy;
    fn create(&self, name: &str) -> Value {
        json!({ "name": name, "semantic": semantic(self.semantic),
                "identityRoles": roles(&self.identity_roles), "edgeRouterRoles": roles(&self.edge_router_roles),
                "tags": tags() })
    }
    fn patch(&self) -> Value {
        json!({ "identityRoles": roles(&self.identity_roles), "edgeRouterRoles": roles(&self.edge_router_roles) })
    }
    fn recreate(&self, current: &Self) -> bool {
        self.semantic != current.semantic
    }
}

impl ApiEntity for ServiceEdgeRouterPolicy {
    const KIND: Kind = Kind::ServiceEdgeRouterPolicy;
    fn create(&self, name: &str) -> Value {
        json!({ "name": name, "semantic": semantic(self.semantic),
                "serviceRoles": roles(&self.service_roles), "edgeRouterRoles": roles(&self.edge_router_roles),
                "tags": tags() })
    }
    fn patch(&self) -> Value {
        json!({ "serviceRoles": roles(&self.service_roles), "edgeRouterRoles": roles(&self.edge_router_roles) })
    }
    fn recreate(&self, current: &Self) -> bool {
        self.semantic != current.semantic
    }
}

#[derive(Default)]
struct ApiPlan {
    replace: Vec<Vec<ApiOp>>,
    apply: Vec<ApiOp>,
    remove: Vec<Vec<ApiOp>>,
}

impl ApiPlan {
    fn kind<T: ApiEntity>(&mut self, current: &BTreeMap<String, T>, desired: &BTreeMap<String, T>) {
        let (mut replace, mut remove) = (Vec::new(), Vec::new());
        let create = |name: &String, want: &T| ApiOp::Create {
            kind: T::KIND,
            name: name.clone(),
            body: want.create(name),
        };
        for (name, want) in desired {
            match current.get(name) {
                Some(have) if have == want => {}
                Some(have) if !want.recreate(have) => self.apply.push(ApiOp::Update {
                    kind: T::KIND,
                    name: name.clone(),
                    body: want.patch(),
                }),
                Some(_) => {
                    replace.push(ApiOp::Delete {
                        kind: T::KIND,
                        name: name.clone(),
                    });
                    self.apply.push(create(name, want));
                }
                None => self.apply.push(create(name, want)),
            }
        }
        for name in current.keys().filter(|n| !desired.contains_key(*n)) {
            remove.push(ApiOp::Delete {
                kind: T::KIND,
                name: name.clone(),
            });
        }
        self.replace.push(replace);
        self.remove.push(remove);
    }

    fn finish(self) -> Vec<ApiOp> {
        let replace = self.replace.into_iter().rev().flatten();
        let remove = self.remove.into_iter().rev().flatten();
        replace.chain(self.apply).chain(remove).collect()
    }
}

pub fn api_ops(current: &ZitiState, desired: &ZitiState) -> Vec<ApiOp> {
    let mut plan = ApiPlan::default();
    plan.kind(&current.configs, &desired.configs);
    plan.kind(&current.services, &desired.services);
    plan.kind(&current.identities, &desired.identities);
    plan.kind(&current.edge_routers, &desired.edge_routers);
    plan.kind(&current.service_policies, &desired.service_policies);
    plan.kind(&current.edge_router_policies, &desired.edge_router_policies);
    plan.kind(
        &current.service_edge_router_policies,
        &desired.service_edge_router_policies,
    );
    plan.finish()
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ids {
    pub names: BTreeMap<Kind, BTreeMap<String, String>>,
    pub config_types: BTreeMap<String, String>,
}

impl Ids {
    pub fn id(&self, kind: Kind, name: &str) -> Option<&String> {
        self.names.get(&kind)?.get(name)
    }

    fn name_of(&self, kind: Kind, id: &str) -> Option<&String> {
        self.names
            .get(&kind)?
            .iter()
            .find(|(_, v)| v.as_str() == id)
            .map(|(k, _)| k)
    }

    fn insert(&mut self, kind: Kind, name: &str, id: &str) {
        self.names
            .entry(kind)
            .or_default()
            .insert(name.to_string(), id.to_string());
    }

    fn remove(&mut self, kind: Kind, name: &str) {
        if let Some(m) = self.names.get_mut(&kind) {
            m.remove(name);
        }
    }

    pub fn resolve(&self, body: &mut Value) -> Result<(), String> {
        let Some(obj) = body.as_object_mut() else {
            return Ok(());
        };
        for (field, kind) in [
            ("identityRoles", Kind::Identity),
            ("serviceRoles", Kind::Service),
            ("edgeRouterRoles", Kind::EdgeRouter),
        ] {
            if let Some(Value::Array(items)) = obj.get_mut(field) {
                for item in items.iter_mut() {
                    if let Some(name) = item.as_str().and_then(|s| s.strip_prefix('@')) {
                        let id = self
                            .id(kind, name)
                            .ok_or_else(|| format!("{field} names {name}, which does not exist"))?;
                        *item = Value::String(format!("@{id}"));
                    }
                }
            }
        }
        if let Some(Value::Array(items)) = obj.get_mut("configs") {
            for item in items.iter_mut() {
                let name = item.as_str().unwrap_or_default().to_string();
                let id = self
                    .id(Kind::Config, &name)
                    .ok_or_else(|| format!("config {name} does not exist"))?;
                *item = Value::String(id.clone());
            }
        }
        if let Some(Value::String(t)) = obj.get_mut("configTypeId") {
            let id = self
                .config_types
                .get(t.as_str())
                .ok_or_else(|| format!("config type {t} does not exist"))?;
            *t = id.clone();
        }
        Ok(())
    }

    fn names_of(&self, kind: Kind, items: &Value) -> BTreeSet<String> {
        strings(items)
            .into_iter()
            .map(|r| match r.strip_prefix('@') {
                Some(id) => match self.name_of(kind, id) {
                    Some(name) => format!("@{name}"),
                    None => r,
                },
                None => r,
            })
            .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityInfo {
    pub id: String,
    pub enrolled: bool,
    pub online: bool,
    pub device: bool,
    pub managed: bool,
    pub enrollment: Option<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterInfo {
    pub id: String,
    pub online: bool,
    pub verified: bool,
    pub managed: bool,
    pub jwt: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub state: ZitiState,
    pub ids: Ids,
    pub identities: BTreeMap<String, IdentityInfo>,
    pub routers: BTreeMap<String, RouterInfo>,
    pub unmanaged: BTreeMap<Kind, BTreeSet<String>>,
}

fn strings(v: &Value) -> BTreeSet<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn tagged(v: &Value, tag: &str) -> bool {
    v.get("tags").and_then(|t| t.get(tag)).is_some()
}

fn parse_semantic(v: &Value) -> Semantic {
    match v.get("semantic").and_then(Value::as_str) {
        Some("AllOf") => Semantic::AllOf,
        _ => Semantic::AnyOf,
    }
}

pub fn snapshot(lists: &BTreeMap<Kind, Vec<Value>>, config_types: &[Value]) -> Snapshot {
    let mut snap = Snapshot::default();
    for t in config_types {
        snap.ids.config_types.insert(text(t, "name"), text(t, "id"));
    }
    let type_names: BTreeMap<String, String> = snap
        .ids
        .config_types
        .iter()
        .map(|(n, i)| (i.clone(), n.clone()))
        .collect();
    let empty = Vec::new();
    for kind in Kind::ORDER {
        for v in lists.get(&kind).unwrap_or(&empty) {
            snap.ids.insert(kind, &text(v, "name"), &text(v, "id"));
        }
    }
    for kind in Kind::ORDER {
        for v in lists.get(&kind).unwrap_or(&empty) {
            let name = text(v, "name");
            let managed = tagged(v, TAG);
            match kind {
                Kind::Identity => {
                    let ott = v.get("enrollment").and_then(|e| e.get("ott"));
                    snap.identities.insert(
                        name.clone(),
                        IdentityInfo {
                            id: text(v, "id"),
                            enrolled: v
                                .get("authenticators")
                                .and_then(|a| a.get("cert"))
                                .is_some(),
                            online: v
                                .get("hasEdgeRouterConnection")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            device: tagged(v, DEVICE_TAG),
                            managed,
                            enrollment: ott.map(|o| (text(o, "id"), text(o, "jwt"))),
                        },
                    );
                }
                Kind::EdgeRouter => {
                    let jwt = text(v, "enrollmentJwt");
                    snap.routers.insert(
                        name.clone(),
                        RouterInfo {
                            id: text(v, "id"),
                            online: v.get("isOnline").and_then(Value::as_bool).unwrap_or(false),
                            verified: v
                                .get("isVerified")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            managed,
                            jwt: (!jwt.is_empty()).then_some(jwt),
                        },
                    );
                }
                _ => {}
            }
            if !managed {
                snap.unmanaged.entry(kind).or_default().insert(name);
                continue;
            }
            let attrs = || strings(&v["roleAttributes"]);
            let st = &mut snap.state;
            match kind {
                Kind::Config => {
                    let type_id = text(v, "configTypeId");
                    st.configs.insert(
                        name,
                        ZitiConfig {
                            config_type: type_names.get(&type_id).cloned().unwrap_or(type_id),
                            data: v.get("data").cloned().unwrap_or(Value::Null),
                        },
                    );
                }
                Kind::Service => {
                    let configs = strings(&v["configs"])
                        .into_iter()
                        .map(|id| snap.ids.name_of(Kind::Config, &id).cloned().unwrap_or(id))
                        .collect();
                    st.services.insert(
                        name,
                        ZitiService {
                            role_attributes: attrs(),
                            configs,
                        },
                    );
                }
                Kind::Identity => {
                    st.identities.insert(
                        name,
                        ZitiIdentity {
                            role_attributes: attrs(),
                        },
                    );
                }
                Kind::EdgeRouter => {
                    st.edge_routers.insert(
                        name,
                        ZitiEdgeRouter {
                            role_attributes: attrs(),
                        },
                    );
                }
                Kind::ServicePolicy => {
                    let policy_type = if text(v, "type") == "Bind" {
                        PolicyType::Bind
                    } else {
                        PolicyType::Dial
                    };
                    st.service_policies.insert(
                        name,
                        ServicePolicy {
                            policy_type,
                            semantic: parse_semantic(v),
                            identity_roles: snap.ids.names_of(Kind::Identity, &v["identityRoles"]),
                            service_roles: snap.ids.names_of(Kind::Service, &v["serviceRoles"]),
                        },
                    );
                }
                Kind::EdgeRouterPolicy => {
                    st.edge_router_policies.insert(
                        name,
                        EdgeRouterPolicy {
                            semantic: parse_semantic(v),
                            identity_roles: snap.ids.names_of(Kind::Identity, &v["identityRoles"]),
                            edge_router_roles: snap
                                .ids
                                .names_of(Kind::EdgeRouter, &v["edgeRouterRoles"]),
                        },
                    );
                }
                Kind::ServiceEdgeRouterPolicy => {
                    st.service_edge_router_policies.insert(
                        name,
                        ServiceEdgeRouterPolicy {
                            semantic: parse_semantic(v),
                            service_roles: snap.ids.names_of(Kind::Service, &v["serviceRoles"]),
                            edge_router_roles: snap
                                .ids
                                .names_of(Kind::EdgeRouter, &v["edgeRouterRoles"]),
                        },
                    );
                }
            }
        }
    }
    snap
}

pub fn device_name(admin: &str, device: &str) -> String {
    format!("admin.{admin}.{device}")
}

pub fn with_devices(desired: &ZitiState, snap: &Snapshot) -> ZitiState {
    let mut out = desired.clone();
    for (name, info) in &snap.identities {
        if !(info.managed && info.device) {
            continue;
        }
        let owner = name
            .strip_prefix("admin.")
            .and_then(|rest| rest.split_once('.'))
            .map(|(admin, _)| format!("admin.{admin}"));
        if let Some(base) = owner.and_then(|o| desired.identities.get(&o)) {
            out.identities.insert(name.clone(), base.clone());
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
    pub done: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinkStat {
    pub a: String,
    pub b: String,
    pub latency_ms: Option<f64>,
    pub state: String,
}

pub fn parse_links(data: &[Value]) -> Vec<LinkStat> {
    let ns = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).filter(|x| *x > 0.0);
    data.iter()
        .map(|l| {
            let name = |k: &str| {
                l.get(k)
                    .map(|r| text(r, "name"))
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| text(l, k))
            };
            let lat = match (ns(l, "sourceLatency"), ns(l, "destLatency")) {
                (Some(a), Some(b)) => Some((a + b) / 2.0),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            };
            LinkStat {
                a: name("sourceRouter"),
                b: name("destRouter"),
                latency_ms: lat.map(|n| n / 1_000_000.0),
                state: text(l, "state"),
            }
        })
        .collect()
}

pub struct ZitiApi {
    base: String,
    http: reqwest::Client,
    user: String,
    password: String,
    session: Mutex<Option<String>>,
}

fn err(e: impl std::fmt::Display) -> NetError {
    NetError::Ziti(e.to_string())
}

fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut next = e.source();
    while let Some(cause) = next {
        out.push_str(": ");
        out.push_str(&cause.to_string());
        next = cause.source();
    }
    out
}

impl ZitiApi {
    pub fn new(base: &str, ca_pem: &[u8], user: &str, password: &str) -> Result<Self, NetError> {
        let ca = reqwest::Certificate::from_pem(ca_pem).map_err(err)?;
        let http = reqwest::Client::builder()
            .tls_certs_only([ca])
            .timeout(Duration::from_secs(20))
            .pool_idle_timeout(Duration::from_secs(5))
            .build()
            .map_err(err)?;
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            user: user.to_string(),
            password: password.to_string(),
            session: Mutex::new(None),
        })
    }

    async fn login(&self) -> Result<String, NetError> {
        let resp = self
            .http
            .post(format!(
                "{}{MANAGEMENT}/authenticate?method=password",
                self.base
            ))
            .json(&json!({ "username": self.user, "password": self.password }))
            .send()
            .await
            .map_err(err)?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(NetError::Ziti(format!(
                "sign-in to the controller failed: {status}"
            )));
        }
        let token = text(&body["data"], "token");
        if token.is_empty() {
            return Err(NetError::Ziti("the controller returned no session".into()));
        }
        *self.session.lock() = Some(token.clone());
        Ok(token)
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, NetError> {
        let url = if path.starts_with('/') {
            format!("{}{path}", self.base)
        } else {
            format!("{}{MANAGEMENT}/{path}", self.base)
        };
        for attempt in 0..2 {
            let current = self.session.lock().clone();
            let token = match current {
                Some(t) => t,
                None => self.login().await?,
            };
            let mut req = self
                .http
                .request(method.clone(), &url)
                .header("zt-session", token);
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) if attempt == 0 && !e.is_timeout() => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                Err(e) => return Err(NetError::Ziti(format!("{method} {path}: {}", chain(&e)))),
            };
            let status = resp.status();
            let value: Value = resp.json().await.unwrap_or(Value::Null);
            if status == reqwest::StatusCode::UNAUTHORIZED && attempt == 0 {
                *self.session.lock() = None;
                continue;
            }
            if !status.is_success() {
                let cause = value["error"]["cause"]["reason"]
                    .as_str()
                    .or(value["error"]["message"].as_str())
                    .unwrap_or("no detail");
                return Err(NetError::Ziti(format!(
                    "{method} {path}: {status}: {cause}"
                )));
            }
            return Ok(value);
        }
        Err(NetError::Ziti(format!("{method} {path}: not authorised")))
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Value>, NetError> {
        let mut out = Vec::new();
        loop {
            let sep = if path.contains('?') { '&' } else { '?' };
            let page = self
                .call(
                    Method::GET,
                    &format!("{path}{sep}limit={PAGE}&offset={}", out.len()),
                    None,
                )
                .await?;
            let items = page["data"].as_array().cloned().unwrap_or_default();
            let total = page["meta"]["pagination"]["totalCount"]
                .as_u64()
                .unwrap_or(0) as usize;
            let got = items.len();
            out.extend(items);
            if got == 0 || out.len() >= total {
                return Ok(out);
            }
        }
    }

    pub async fn snapshot(&self) -> Result<Snapshot, NetError> {
        let mut lists = BTreeMap::new();
        for kind in Kind::ORDER {
            lists.insert(kind, self.list(kind.path()).await?);
        }
        let types = self.list("config-types").await?;
        Ok(snapshot(&lists, &types))
    }

    async fn create(&self, kind: Kind, body: &Value) -> Result<String, NetError> {
        let v = self.call(Method::POST, kind.path(), Some(body)).await?;
        Ok(text(&v["data"], "id"))
    }

    pub async fn execute(&self, ops: &[ApiOp], ids: &mut Ids) -> ApplyReport {
        let mut report = ApplyReport::default();
        for op in ops {
            let result = match op {
                ApiOp::Create { kind, name, body } => {
                    let mut body = body.clone();
                    match ids.resolve(&mut body) {
                        Ok(()) => self.create(*kind, &body).await.map(|id| {
                            ids.insert(*kind, name, &id);
                        }),
                        Err(e) => Err(NetError::Ziti(e)),
                    }
                }
                ApiOp::Update { kind, name, body } => {
                    let mut body = body.clone();
                    match (ids.resolve(&mut body), ids.id(*kind, name).cloned()) {
                        (Ok(()), Some(id)) => self
                            .call(Method::PATCH, &format!("{}/{id}", kind.path()), Some(&body))
                            .await
                            .map(|_| ()),
                        (Err(e), _) => Err(NetError::Ziti(e)),
                        (_, None) => Err(NetError::Ziti(format!("{name} has no id"))),
                    }
                }
                ApiOp::Delete { kind, name } => match ids.id(*kind, name).cloned() {
                    Some(id) => self
                        .call(Method::DELETE, &format!("{}/{id}", kind.path()), None)
                        .await
                        .map(|_| ids.remove(*kind, name)),
                    None => Ok(()),
                },
            };
            match result {
                Ok(()) => report.done.push(op.describe()),
                Err(e) => report.errors.push(format!("{}: {e}", op.describe())),
            }
        }
        report
    }

    pub async fn apply(&self, desired: &ZitiState) -> Result<(ApplyReport, Snapshot), NetError> {
        let snap = self.snapshot().await?;
        let desired = with_devices(desired, &snap);
        let mut clash = Vec::new();
        for kind in Kind::ORDER {
            let unmanaged = snap.unmanaged.get(&kind);
            for name in names(&desired, kind) {
                if unmanaged.is_some_and(|u| u.contains(&name)) {
                    clash.push(format!(
                        "{} {name} exists and is not managed by Celliary",
                        kind.path()
                    ));
                }
            }
        }
        if !clash.is_empty() {
            return Err(NetError::Ziti(clash.join("; ")));
        }
        let ops = api_ops(&snap.state, &desired);
        let mut ids = snap.ids.clone();
        let report = self.execute(&ops, &mut ids).await;
        Ok((report, snap))
    }

    async fn fresh_identity_token(&self, name: &str) -> Result<String, NetError> {
        let snap = self.snapshot().await?;
        let info = snap
            .identities
            .get(name)
            .ok_or_else(|| NetError::Ziti(format!("identity {name} does not exist")))?;
        if let Some((id, _)) = &info.enrollment {
            self.call(Method::DELETE, &format!("enrollments/{id}"), None)
                .await?;
        }
        if info.enrolled {
            let auths = self
                .list(&format!("identities/{}/authenticators", info.id))
                .await?;
            for a in auths.iter().filter(|a| text(a, "method") == "cert") {
                self.call(
                    Method::DELETE,
                    &format!("authenticators/{}", text(a, "id")),
                    None,
                )
                .await?;
            }
        }
        let expires = time::OffsetDateTime::now_utc() + time::Duration::hours(2);
        let at = expires
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(err)?;
        let created = self
            .call(
                Method::POST,
                "enrollments",
                Some(&json!({ "method": "ott", "identityId": info.id, "expiresAt": at })),
            )
            .await?;
        let enrollment = text(&created["data"], "id");
        let detail = self
            .call(Method::GET, &format!("enrollments/{enrollment}"), None)
            .await?;
        let jwt = text(&detail["data"], "jwt");
        if jwt.is_empty() {
            return Err(NetError::Ziti(format!("no enrolment token for {name}")));
        }
        Ok(jwt)
    }

    async fn fresh_router_token(&self, name: &str) -> Result<String, NetError> {
        let snap = self.snapshot().await?;
        let info = snap
            .routers
            .get(name)
            .ok_or_else(|| NetError::Ziti(format!("router {name} does not exist")))?;
        self.call(
            Method::POST,
            &format!("edge-routers/{}/re-enroll", info.id),
            None,
        )
        .await?;
        let detail = self
            .call(Method::GET, &format!("edge-routers/{}", info.id), None)
            .await?;
        let jwt = text(&detail["data"], "enrollmentJwt");
        if jwt.is_empty() {
            return Err(NetError::Ziti(format!("no enrolment token for {name}")));
        }
        Ok(jwt)
    }

    pub async fn ensure(
        &self,
        kind: Kind,
        name: &str,
        desired: &ZitiState,
    ) -> Result<(), NetError> {
        let snap = self.snapshot().await?;
        if snap.ids.id(kind, name).is_some() {
            return Ok(());
        }
        let body = match kind {
            Kind::Identity => desired
                .identities
                .get(name)
                .map(|i| i.create(name))
                .unwrap_or_else(|| ZitiIdentity::default().create(name)),
            Kind::EdgeRouter => desired
                .edge_routers
                .get(name)
                .map(|r| r.create(name))
                .unwrap_or_else(|| ZitiEdgeRouter::default().create(name)),
            _ => return Err(NetError::Ziti(format!("cannot ensure {}", kind.path()))),
        };
        self.create(kind, &body).await.map(|_| ())
    }

    pub async fn enrolment(
        &self,
        identity: &str,
        router: &str,
        desired: &ZitiState,
    ) -> Result<(String, String), NetError> {
        self.ensure(Kind::Identity, identity, desired).await?;
        self.ensure(Kind::EdgeRouter, router, desired).await?;
        let router_jwt = self.fresh_router_token(router).await?;
        let identity_jwt = self.fresh_identity_token(identity).await?;
        Ok((router_jwt, identity_jwt))
    }

    pub async fn device_token(
        &self,
        name: &str,
        attributes: &BTreeSet<String>,
    ) -> Result<String, NetError> {
        let snap = self.snapshot().await?;
        match snap.identities.get(name) {
            Some(info) if info.enrolled => {
                return Err(NetError::Ziti(format!(
                    "device {name} is already enrolled; choose another device name"
                )));
            }
            Some(info) if !info.device => {
                return Err(NetError::Ziti(format!(
                    "identity {name} exists and is not an admin device"
                )));
            }
            Some(_) => {}
            None => {
                let body = json!({ "name": name, "type": "Default", "isAdmin": false,
                    "roleAttributes": roles(attributes), "enrollment": { "ott": true },
                    "tags": { TAG: "1", DEVICE_TAG: "1" } });
                self.create(Kind::Identity, &body).await?;
            }
        }
        self.fresh_identity_token(name).await
    }

    pub async fn links(&self) -> Result<Vec<LinkStat>, NetError> {
        Ok(parse_links(&self.list("/fabric/v1/links").await?))
    }

    pub async fn controllers(&self) -> Result<Vec<ControllerStatus>, NetError> {
        Ok(self
            .list("controllers")
            .await?
            .iter()
            .map(|c| ControllerStatus {
                name: text(c, "name"),
                address: text(c, "ctrlAddress"),
                online: c.get("isOnline").and_then(Value::as_bool).unwrap_or(false),
            })
            .collect())
    }
}

fn names(state: &ZitiState, kind: Kind) -> Vec<String> {
    match kind {
        Kind::Config => state.configs.keys().cloned().collect(),
        Kind::Service => state.services.keys().cloned().collect(),
        Kind::Identity => state.identities.keys().cloned().collect(),
        Kind::EdgeRouter => state.edge_routers.keys().cloned().collect(),
        Kind::ServicePolicy => state.service_policies.keys().cloned().collect(),
        Kind::EdgeRouterPolicy => state.edge_router_policies.keys().cloned().collect(),
        Kind::ServiceEdgeRouterPolicy => {
            state.service_edge_router_policies.keys().cloned().collect()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControllerStatus {
    pub name: String,
    pub address: String,
    pub online: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ziti::{ServicePolicy, ZitiIdentity};

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn desired() -> ZitiState {
        let mut s = ZitiState::default();
        s.configs.insert(
            "web.host".into(),
            ZitiConfig {
                config_type: "host.v1".into(),
                data: json!({ "address": "127.0.0.1" }),
            },
        );
        s.services.insert(
            "web".into(),
            ZitiService {
                role_attributes: set(&["level-prod"]),
                configs: set(&["web.host"]),
            },
        );
        s.identities.insert(
            "server.a".into(),
            ZitiIdentity {
                role_attributes: set(&["server"]),
            },
        );
        s.identities.insert(
            "admin.owner".into(),
            ZitiIdentity {
                role_attributes: set(&["admin", "scope-comb"]),
            },
        );
        s.service_policies.insert(
            "bind.web".into(),
            ServicePolicy::new(PolicyType::Bind, ["@server.a"], ["@web"]),
        );
        s
    }

    fn listed() -> BTreeMap<Kind, Vec<Value>> {
        BTreeMap::from([
            (
                Kind::Config,
                vec![
                    json!({ "id": "c1", "name": "web.host", "configTypeId": "t-host",
                    "data": { "address": "127.0.0.1" }, "tags": { "celliary": "1" } }),
                ],
            ),
            (
                Kind::Service,
                vec![
                    json!({ "id": "s1", "name": "web", "roleAttributes": ["level-prod"],
                    "configs": ["c1"], "tags": { "celliary": "1" } }),
                ],
            ),
            (
                Kind::Identity,
                vec![
                    json!({ "id": "i1", "name": "server.a", "roleAttributes": ["server"],
                        "authenticators": { "cert": { "id": "x" } }, "hasEdgeRouterConnection": true,
                        "enrollment": {}, "tags": { "celliary": "1" } }),
                    json!({ "id": "i2", "name": "admin.owner", "roleAttributes": ["admin", "scope-comb"],
                        "enrollment": { "ott": { "id": "e2", "jwt": "jwt-2" } }, "tags": { "celliary": "1" } }),
                    json!({ "id": "i3", "name": "admin.owner.laptop", "roleAttributes": ["admin"],
                        "authenticators": { "cert": {} }, "tags": { "celliary": "1", "celliary-device": "1" } }),
                    json!({ "id": "i4", "name": "admin.gone.phone", "roleAttributes": ["admin"],
                        "tags": { "celliary": "1", "celliary-device": "1" } }),
                    json!({ "id": "i0", "name": "Default Admin", "roleAttributes": null, "tags": {} }),
                ],
            ),
            (
                Kind::ServicePolicy,
                vec![
                    json!({ "id": "p1", "name": "bind.web", "type": "Bind", "semantic": "AnyOf",
                    "identityRoles": ["@i1"], "serviceRoles": ["@s1"], "tags": { "celliary": "1" } }),
                ],
            ),
        ])
    }

    fn types() -> Vec<Value> {
        vec![
            json!({ "id": "t-host", "name": "host.v1" }),
            json!({ "id": "t-int", "name": "intercept.v1" }),
        ]
    }

    #[test]
    fn reads_the_managed_state_back_with_names() {
        let snap = snapshot(&listed(), &types());
        assert_eq!(snap.state.configs["web.host"].config_type, "host.v1");
        assert_eq!(snap.state.services["web"].configs, set(&["web.host"]));
        assert_eq!(
            snap.state.service_policies["bind.web"],
            ServicePolicy::new(PolicyType::Bind, ["@server.a"], ["@web"])
        );
        assert!(!snap.state.identities.contains_key("Default Admin"));
        assert!(snap.unmanaged[&Kind::Identity].contains("Default Admin"));
        let a = &snap.identities["server.a"];
        assert!(a.enrolled && a.online && !a.device);
        assert_eq!(
            snap.identities["admin.owner"].enrollment,
            Some(("e2".into(), "jwt-2".into()))
        );
        assert!(snap.identities["admin.owner.laptop"].device);
    }

    #[test]
    fn devices_follow_their_admin_and_go_with_a_revoked_one() {
        let snap = snapshot(&listed(), &types());
        let want = with_devices(&desired(), &snap);
        assert_eq!(
            want.identities["admin.owner.laptop"].role_attributes,
            set(&["admin", "scope-comb"])
        );
        assert!(!want.identities.contains_key("admin.gone.phone"));
        let ops = api_ops(&snap.state, &want);
        assert_eq!(
            ops,
            vec![
                ApiOp::Update {
                    kind: Kind::Identity,
                    name: "admin.owner.laptop".into(),
                    body: json!({ "roleAttributes": ["admin", "scope-comb"] }),
                },
                ApiOp::Delete {
                    kind: Kind::Identity,
                    name: "admin.gone.phone".into()
                },
            ]
        );
    }

    #[test]
    fn an_unchanged_controller_needs_nothing() {
        let snap = snapshot(&listed(), &types());
        let mut want = desired();
        want.identities.insert(
            "admin.owner.laptop".into(),
            want.identities["admin.owner"].clone(),
        );
        let mut current = snap.state.clone();
        current.identities.remove("admin.gone.phone");
        current.identities.insert(
            "admin.owner.laptop".into(),
            want.identities["admin.owner"].clone(),
        );
        assert!(api_ops(&current, &want).is_empty());
    }

    #[test]
    fn creates_in_dependency_order_and_resolves_names_to_ids() {
        let ops = api_ops(&ZitiState::default(), &desired());
        let kinds: Vec<Kind> = ops
            .iter()
            .map(|o| match o {
                ApiOp::Create { kind, .. } => *kind,
                _ => panic!("{o:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                Kind::Config,
                Kind::Service,
                Kind::Identity,
                Kind::Identity,
                Kind::ServicePolicy
            ]
        );
        let mut ids = Ids::default();
        ids.config_types.insert("host.v1".into(), "t-host".into());
        ids.insert(Kind::Config, "web.host", "c1");
        ids.insert(Kind::Service, "web", "s1");
        ids.insert(Kind::Identity, "server.a", "i1");
        let mut body = match &ops[4] {
            ApiOp::Create { body, .. } => body.clone(),
            _ => unreachable!(),
        };
        ids.resolve(&mut body).unwrap();
        assert_eq!(body["identityRoles"], json!(["@i1"]));
        assert_eq!(body["serviceRoles"], json!(["@s1"]));
        assert_eq!(body["type"], "Bind");
        assert_eq!(body["tags"], json!({ "celliary": "1" }));
        let mut config = match &ops[0] {
            ApiOp::Create { body, .. } => body.clone(),
            _ => unreachable!(),
        };
        ids.resolve(&mut config).unwrap();
        assert_eq!(config["configTypeId"], "t-host");
        let mut service = match &ops[1] {
            ApiOp::Create { body, .. } => body.clone(),
            _ => unreachable!(),
        };
        ids.resolve(&mut service).unwrap();
        assert_eq!(service["configs"], json!(["c1"]));
        assert_eq!(service["encryptionRequired"], true);
        let mut missing = json!({ "identityRoles": ["@nobody"] });
        assert!(ids.resolve(&mut missing).is_err());
        let mut attrs = json!({ "identityRoles": ["#all", "#level-prod"] });
        ids.resolve(&mut attrs).unwrap();
        assert_eq!(attrs["identityRoles"], json!(["#all", "#level-prod"]));
    }

    #[test]
    fn a_changed_policy_type_is_replaced() {
        let snap = snapshot(&listed(), &types());
        let mut want = snap.state.clone();
        want.service_policies
            .get_mut("bind.web")
            .unwrap()
            .policy_type = PolicyType::Dial;
        let ops = api_ops(&snap.state, &want);
        assert!(
            matches!(&ops[0], ApiOp::Delete { kind: Kind::ServicePolicy, name } if name == "bind.web")
        );
        assert!(
            matches!(&ops[1], ApiOp::Create { kind: Kind::ServicePolicy, body, .. } if body["type"] == "Dial")
        );
    }

    #[test]
    fn reads_link_latencies() {
        let links = parse_links(&[
            json!({ "sourceRouter": { "name": "router.a" }, "destRouter": { "name": "router.b" },
                    "sourceLatency": 2_000_000, "destLatency": 4_000_000, "state": "Connected" }),
            json!({ "sourceRouter": { "name": "router.a" }, "destRouter": { "name": "router.c" },
                    "state": "Pending" }),
        ]);
        assert_eq!(links[0].latency_ms, Some(3.0));
        assert_eq!(
            (links[0].a.as_str(), links[0].b.as_str()),
            ("router.a", "router.b")
        );
        assert_eq!(links[1].latency_ms, None);
    }
}
