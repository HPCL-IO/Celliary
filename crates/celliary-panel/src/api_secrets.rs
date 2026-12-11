use crate::api::{duty, write_as};
use crate::auth::Authed;
use crate::ctx::Panel;
use crate::error::{ApiError, ApiResult};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode};
use axum::routing::{MethodRouter, delete, get, post, put};
use celliary_core::action::Draft;
use celliary_core::rbac::{allowed, in_scope};
use celliary_core::*;
use serde::Deserialize;
use serde_json::{Value, json};

pub const DUTY: &str = "secrets";
pub const RENEW_PREFIX: &str = "certificate: ";
pub const MAX_VALUE: usize = 64 * 1024;

pub fn routes() -> Vec<(Method, &'static str, MethodRouter<Panel>)> {
    vec![
        (Method::GET, "/api/v1/secrets", get(list)),
        (
            Method::PUT,
            "/api/v1/secrets/{level}/{app}/{name}",
            put(set),
        ),
        (
            Method::DELETE,
            "/api/v1/secrets/{level}/{app}/{name}",
            delete(remove),
        ),
        (Method::POST, "/api/v1/secrets/rotate", post(rotate)),
        (Method::GET, "/api/v1/vault", get(vault)),
        (Method::GET, "/api/v1/certs", get(certs)),
        (Method::PUT, "/api/v1/certs/{domain}", put(set_cert)),
        (Method::POST, "/api/v1/certs/{domain}/renew", post(renew)),
        (Method::GET, "/api/v1/dns", get(dns)),
        (Method::PUT, "/api/v1/dns", put(set_dns)),
        (Method::GET, "/api/v1/dns/records", get(dns_records)),
        (Method::PUT, "/api/v1/s3-keys/{name}", put(set_s3_keys)),
    ]
}

fn written(p: &Panel, e: &Entry, extra: Value) -> Value {
    let mut out = json!({ "entry": e.id, "hlc": e.hlc, "committed": p.journal.committed(&e.id) });
    if let (Some(o), Value::Object(x)) = (out.as_object_mut(), extra) {
        o.extend(x);
    }
    out
}

fn check(p: &Panel, admin: &AdminInfo, action: &Action) -> ApiResult<()> {
    if allowed(admin, action, &p.journal.state()) {
        Ok(())
    } else {
        Err(ApiError::forbidden(format!(
            "admin {} may not perform {}",
            admin.id,
            action.kind()
        )))
    }
}

fn target(level: String, app: String, name: String) -> ApiResult<(LevelId, Option<AppId>, String)> {
    let level = LevelId::new(level).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let app = match app.as_str() {
        "-" => None,
        a => Some(AppId::new(a).map_err(|e| ApiError::bad_request(e.to_string()))?),
    };
    if !celliary_core::id::valid(&name) {
        return Err(ApiError::bad_request(format!(
            "{name:?} is not a valid secret name"
        )));
    }
    Ok((level, app, name))
}

pub async fn list(State(p): State<Panel>, Authed(admin, _): Authed) -> ApiResult<Json<Value>> {
    let state = p.journal.state();
    let all = duty(&p, DUTY, "secrets", json!({})).await?;
    let visible: Vec<Value> = all
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| {
            let level = s["level"].as_str().and_then(|l| LevelId::new(l).ok());
            let app = s["app"].as_str().and_then(|a| AppId::new(a).ok());
            let name = s["name"].as_str().unwrap_or_default().to_string();
            level.is_some_and(|level| {
                in_scope(
                    &admin.scope,
                    &Action::SecretSet {
                        level,
                        app,
                        name,
                        version: 0,
                    },
                    &state,
                )
            })
        })
        .collect();
    Ok(Json(Value::Array(visible)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretValue {
    pub value: String,
}

pub async fn set(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path((level, app, name)): Path<(String, String, String)>,
    Json(req): Json<SecretValue>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (level, app, name) = target(level, app, name)?;
    if req.value.is_empty() || req.value.len() > MAX_VALUE {
        return Err(ApiError::bad_request(
            "the value must have 1 to 65536 bytes",
        ));
    }
    let probe = Action::SecretSet {
        level: level.clone(),
        app: app.clone(),
        name: name.clone(),
        version: 0,
    };
    check(&p, &admin, &probe)?;
    let done = duty(
        &p,
        DUTY,
        "set",
        json!({ "level": level, "app": app, "name": name, "value": req.value }),
    )
    .await?;
    let version = done["version"]
        .as_u64()
        .ok_or_else(|| ApiError::internal("the secrets duty returned no version"))?;
    let e = write_as(
        &p,
        &admin,
        Draft::new(Action::SecretSet {
            level,
            app,
            name,
            version,
        }),
    )?;
    Ok((
        StatusCode::CREATED,
        Json(written(
            &p,
            &e,
            json!({ "version": version, "cells": done["cells"] }),
        )),
    ))
}

pub async fn remove(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path((level, app, name)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let (level, app, name) = target(level, app, name)?;
    let action = Action::SecretRemove {
        level: level.clone(),
        app: app.clone(),
        name: name.clone(),
    };
    check(&p, &admin, &action)?;
    let cells = duty(
        &p,
        DUTY,
        "delete",
        json!({ "level": level, "app": app, "name": name }),
    )
    .await?;
    let e = write_as(&p, &admin, Draft::new(action))?;
    Ok(Json(written(&p, &e, json!({ "cells": cells }))))
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct RotateRequest {
    pub scope: Option<Scope>,
    pub reason: Option<String>,
}

pub async fn rotate(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    body: Option<Json<RotateRequest>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let scope = req.scope.unwrap_or_else(|| admin.scope.clone());
    let note = req.reason.unwrap_or_default();
    if note.len() > 200 {
        return Err(ApiError::bad_request(
            "the reason is longer than 200 characters",
        ));
    }
    let reason = if note.trim().is_empty() {
        format!("manual: {}", admin.id)
    } else {
        format!("manual: {}: {}", admin.id, note.trim())
    };
    let action = Action::SecretsRotate { scope, reason };
    check(&p, &admin, &action)?;
    let e = write_as(&p, &admin, Draft::new(action))?;
    Ok((StatusCode::CREATED, Json(written(&p, &e, json!({})))))
}

#[derive(Deserialize)]
pub struct VaultQuery {
    pub cell: Option<String>,
}

pub const VAULT_STATUS_CALL: &str = "vault-status";

pub async fn vault(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<VaultQuery>,
) -> ApiResult<Json<Value>> {
    let state = p.journal.state();
    let own = p.me().map(|(_, c)| c);
    let wanted = match q.cell.as_deref() {
        Some(c) => Some(CellId::new(c).map_err(|e| ApiError::bad_request(e.to_string()))?),
        None => None,
    };
    if let Some(cell) = wanted.filter(|c| Some(c) != own.as_ref()) {
        return remote_vault(&p, &state, cell).await.map(Json);
    }
    let mut status = duty(&p, DUTY, "status", json!({})).await?;
    let voters = vault_voters(&state, &p.reports());
    if let Some(o) = status.as_object_mut() {
        o.insert("voters".into(), Value::Array(voters));
    }
    Ok(Json(status))
}

async fn remote_vault(p: &Panel, state: &CombState, cell: CellId) -> ApiResult<Value> {
    if !state.cells.contains_key(&cell) {
        return Err(ApiError::not_found(format!("no cell {cell}")));
    }
    let tools = p
        .tools
        .clone()
        .ok_or_else(|| ApiError::unavailable("this panel cannot call other servers"))?;
    let mut voters: Vec<&ServerInfo> = state
        .servers
        .values()
        .filter(|s| s.cell == cell && s.has(Role::Voter) && s.state == ServerState::Active)
        .collect();
    voters.sort_by_key(|s| s.id.clone());
    let mut errors = Vec::new();
    let mut status = None;
    for v in voters {
        match tools
            .duty_at(&v.id, DUTY, VAULT_STATUS_CALL, json!({}))
            .await
        {
            Ok(s) => {
                status = Some(s);
                break;
            }
            Err((_, e)) => errors.push(e),
        }
    }
    let mut status = status.ok_or_else(|| {
        ApiError::unavailable(format!(
            "no voter of {cell} answered: {}",
            if errors.is_empty() {
                "it has no active voter".to_string()
            } else {
                errors.join("; ")
            }
        ))
    })?;
    let reports = match &p.remote {
        Some(r) => r.reports_of(&cell).await.unwrap_or_default(),
        None => Default::default(),
    };
    if let Some(o) = status.as_object_mut() {
        o.insert("voters".into(), Value::Array(vault_voters(state, &reports)));
        o.insert("remote".into(), Value::Bool(true));
    }
    Ok(status)
}

fn vault_voters(
    state: &CombState,
    reports: &std::collections::BTreeMap<ServerId, ServerReport>,
) -> Vec<Value> {
    reports
        .values()
        .filter(|r| {
            state
                .servers
                .get(&r.server)
                .is_some_and(|s| s.has(Role::Voter))
        })
        .filter_map(|r| {
            r.services
                .iter()
                .find(|s| s.kind == DUTY && s.name == "openbao")
                .map(|s| {
                    json!({
                        "server": r.server,
                        "cell": r.cell,
                        "healthy": s.healthy,
                        "detail": s.detail,
                        "at_ms": r.at_ms,
                    })
                })
        })
        .collect()
}

pub async fn certs(State(p): State<Panel>, _a: Authed) -> ApiResult<Json<Value>> {
    duty(&p, DUTY, "certs", json!({})).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CertRequest {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub chain_pem: Option<String>,
    #[serde(default)]
    pub key_pem: Option<String>,
}

fn domain_ok(domain: &str) -> bool {
    let body = domain.strip_prefix("*.").unwrap_or(domain);
    body.len() <= 253
        && body.split('.').count() >= 2
        && body.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

pub async fn set_cert(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path(domain): Path<String>,
    Json(req): Json<CertRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let domain = domain.to_ascii_lowercase();
    if !domain_ok(&domain) {
        return Err(ApiError::bad_request(format!(
            "{domain:?} is not a domain name"
        )));
    }
    let probe = Action::CertSet {
        domain: domain.clone(),
        mode: CertMode::AcmeHttp,
    };
    check(&p, &admin, &probe)?;
    let (mode, extra) = match (req.mode.as_deref(), req.chain_pem, req.key_pem) {
        (None | Some("uploaded"), Some(chain_pem), Some(key_pem)) => {
            let done = duty(
                &p,
                DUTY,
                "cert_upload",
                json!({ "domain": domain, "chain_pem": chain_pem, "key_pem": key_pem }),
            )
            .await?;
            let secret_ref = done["secret_ref"]
                .as_str()
                .ok_or_else(|| ApiError::internal("the secrets duty returned no reference"))?
                .to_string();
            let extra = json!({
                "not_after_ms": done["not_after_ms"],
                "fingerprint": done["fingerprint"],
                "issuer": done["issuer"],
                "names": done["names"],
            });
            (CertMode::Uploaded { secret_ref }, extra)
        }
        (Some("acme_http"), None, None) => {
            if domain.starts_with("*.") {
                return Err(ApiError::bad_request(
                    "a wildcard certificate needs acme_dns or an upload",
                ));
            }
            (CertMode::AcmeHttp, json!({}))
        }
        (Some("acme_dns"), None, None) => (CertMode::AcmeDns, json!({})),
        _ => {
            return Err(ApiError::bad_request(
                "send mode acme_http or acme_dns, or chain_pem and key_pem to upload",
            ));
        }
    };
    let e = write_as(&p, &admin, Draft::new(Action::CertSet { domain, mode }))?;
    Ok((StatusCode::CREATED, Json(written(&p, &e, extra))))
}

pub async fn renew(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path(domain): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let domain = domain.to_ascii_lowercase();
    if !domain_ok(&domain) {
        return Err(ApiError::bad_request(format!(
            "{domain:?} is not a domain name"
        )));
    }
    let action = Action::SecretsRotate {
        scope: Scope::Comb,
        reason: format!("{RENEW_PREFIX}{domain}"),
    };
    check(&p, &admin, &action)?;
    let e = write_as(&p, &admin, Draft::new(action))?;
    Ok((StatusCode::CREATED, Json(written(&p, &e, json!({})))))
}

pub async fn dns(State(p): State<Panel>, _a: Authed) -> ApiResult<Json<Value>> {
    let state = p.journal.state();
    let services: Vec<Value> = p
        .reports()
        .values()
        .filter_map(|r| {
            r.services
                .iter()
                .find(|s| s.kind == DUTY && s.name == "dns")
                .map(|s| json!({ "server": r.server, "healthy": s.healthy, "role": s.role, "detail": s.detail }))
        })
        .collect();
    Ok(Json(json!({ "mode": state.dns, "servers": services })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsRequest {
    pub mode: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

pub async fn set_dns(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(req): Json<DnsRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let probe = Action::DnsSet {
        mode: DnsMode::Manual,
    };
    check(&p, &admin, &probe)?;
    let mode = match (req.mode.as_str(), req.provider, req.token) {
        ("manual", None, None) => DnsMode::Manual,
        ("own", None, None) => DnsMode::Own,
        ("provider", Some(provider), Some(token)) => {
            let done = duty(
                &p,
                DUTY,
                "dns_token",
                json!({ "provider": provider, "token": token }),
            )
            .await?;
            let secret_ref = done["secret_ref"]
                .as_str()
                .ok_or_else(|| ApiError::internal("the secrets duty returned no reference"))?
                .to_string();
            DnsMode::Provider {
                provider,
                secret_ref,
            }
        }
        ("provider", Some(provider), None) => match p.journal.state().dns {
            Some(DnsMode::Provider {
                provider: old,
                secret_ref,
            }) if old == provider => DnsMode::Provider {
                provider,
                secret_ref,
            },
            _ => {
                return Err(ApiError::bad_request(
                    "a new DNS provider needs its API token",
                ));
            }
        },
        _ => {
            return Err(ApiError::bad_request(
                "send mode manual, own, or provider with provider and token",
            ));
        }
    };
    let e = write_as(
        &p,
        &admin,
        Draft::new(Action::DnsSet { mode: mode.clone() }),
    )?;
    Ok((
        StatusCode::CREATED,
        Json(written(&p, &e, json!({ "mode": mode }))),
    ))
}

pub async fn dns_records(State(p): State<Panel>, _a: Authed) -> ApiResult<Json<Value>> {
    duty(&p, DUTY, "dns_records", json!({})).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3KeysRequest {
    pub access_key: String,
    pub secret_key: String,
}

pub async fn set_s3_keys(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path(name): Path<String>,
    Json(req): Json<S3KeysRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let probe = Action::S3KeysSet {
        name: name.clone(),
        secret_ref: String::new(),
    };
    check(&p, &admin, &probe)?;
    let done = duty(
        &p,
        DUTY,
        "s3_keys",
        json!({ "name": name, "access_key": req.access_key, "secret_key": req.secret_key }),
    )
    .await?;
    let secret_ref = done["secret_ref"]
        .as_str()
        .ok_or_else(|| ApiError::internal("the secrets duty returned no reference"))?
        .to_string();
    let e = write_as(
        &p,
        &admin,
        Draft::new(Action::S3KeysSet {
            name,
            secret_ref: secret_ref.clone(),
        }),
    )?;
    Ok((
        StatusCode::CREATED,
        Json(written(
            &p,
            &e,
            json!({ "secret_ref": secret_ref, "cells": done["cells"] }),
        )),
    ))
}

#[cfg(test)]
mod tests {
    use crate::ctx::{NodeTools, Panel};
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use celliary_core::fixture::Fixture;
    use celliary_core::hlc::{HlcClock, ManualTime};
    use celliary_core::*;
    use celliary_journal::{Identity, Journal, JournalConfig, Store};
    use http_body_util::BodyExt;
    use parking_lot::Mutex;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tower::ServiceExt;

    struct Tools(Mutex<Vec<(String, Value)>>);

    #[async_trait]
    impl NodeTools for Tools {
        async fn duty(&self, duty: &str, call: &str, body: Value) -> Result<Value, (u16, String)> {
            assert_eq!(duty, "secrets");
            self.0.lock().push((call.to_string(), body.clone()));
            match call {
                "secrets" => Ok(json!([
                    { "level": "prod", "app": "shop", "name": "smtp", "present": true },
                    { "level": "test", "app": null, "name": "api", "present": false },
                ])),
                "set" => {
                    Ok(json!({ "version": 4, "cells": { "written": ["madrid"], "failed": {} } }))
                }
                "delete" => Ok(json!({ "written": ["madrid"], "failed": {} })),
                "status" => Ok(json!({ "store_ready": true, "vault": { "healthy": true } })),
                "certs" => {
                    Ok(json!([{ "domain": "shop.example.org", "mode": { "mode": "acme_http" } }]))
                }
                "cert_upload" if body["chain_pem"] == "bad" => Err((400, "bad certificate".into())),
                "cert_upload" => Ok(json!({
                    "secret_ref": "shared/cert/shop.example.org",
                    "not_after_ms": 5, "fingerprint": "ab", "issuer": "CN=Test", "names": ["shop.example.org"],
                })),
                "dns_token" => Ok(json!({ "secret_ref": "shared/dns/cloudflare" })),
                "s3_keys" if body["name"] == "Bad" => Err((400, "bad name".into())),
                "s3_keys" => {
                    assert!(body["secret_key"].as_str().is_some_and(|k| !k.is_empty()));
                    Ok(json!({
                        "secret_ref": format!("shared/s3/{}", body["name"].as_str().unwrap()),
                        "cells": { "written": ["madrid", "frankfurt"], "failed": {} },
                    }))
                }
                "dns_records" => Ok(json!({ "records": [], "missing": [] })),
                _ => Err((404, "no such call".into())),
            }
        }

        async fn duty_at(
            &self,
            server: &ServerId,
            duty: &str,
            call: &str,
            _body: Value,
        ) -> Result<Value, (u16, String)> {
            assert_eq!((duty, call), ("secrets", "vault-status"));
            self.0
                .lock()
                .push((format!("{call}@{server}"), Value::Null));
            match server.as_str() {
                "frankfurt-a-1" => Err((502, "frankfurt-a-1: unreachable".into())),
                _ => Ok(json!({
                    "server": server,
                    "cell": "frankfurt",
                    "store_ready": true,
                    "vault": { "healthy": true, "sealed": false, "detail": "unsealed" },
                })),
            }
        }
    }

    struct Frankfurt;

    #[async_trait]
    impl crate::RemoteLive for Frankfurt {
        async fn reports_of(&self, cell: &CellId) -> Option<BTreeMap<ServerId, ServerReport>> {
            let s = ServerId::new("frankfurt-b-1").unwrap();
            let mut r = ServerReport::empty(s.clone(), cell.clone(), 1);
            r.services.push(ServiceReport {
                name: "openbao".into(),
                kind: "secrets".into(),
                healthy: false,
                role: "voter".into(),
                detail: "sealed".into(),
            });
            Some(BTreeMap::from([(s, r)]))
        }
    }

    struct Rig {
        app: axum::Router,
        panel: Panel,
        tools: Arc<Tools>,
    }

    fn rig() -> Rig {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        f.standard_cell("frankfurt", "eu", "Frankfurt", 50.1, 8.7);
        let owner = Author::Admin(AdminId::new("owner").unwrap());
        for level in ["prod", "test"] {
            f.write(
                &mad[0],
                owner.clone(),
                Action::LevelCreate {
                    level: LevelId::new(level).unwrap(),
                    name: level.into(),
                    kind: LevelKind::Production,
                    priority: 10,
                    servers: None,
                    domain_prefix: None,
                    resource_share: 50,
                },
            );
        }
        let grant = |id: &str, role: AdminRole, scope: Scope| Action::AdminGrant {
            admin: AdminId::new(id).unwrap(),
            name: id.into(),
            role,
            scope,
            public_key: None,
            adapters: Default::default(),
        };
        f.write(
            &mad[0],
            owner.clone(),
            grant(
                "prodops",
                AdminRole::Operator,
                Scope::Level(LevelId::new("prod").unwrap()),
            ),
        );
        f.root_write(grant("viewer", AdminRole::Viewer, Scope::Comb));
        let time = ManualTime::new(f.clock_ms + 1_000);
        let journal = Arc::new(
            Journal::open(
                Store::memory(),
                Arc::new(HlcClock::new(Arc::new(time.clone()))),
                JournalConfig::new(f.root.public_b64()),
                Some(Identity {
                    server: mad[0].clone(),
                    cell: CellId::new("madrid").unwrap(),
                    key: f.keys[&mad[0]].clone(),
                }),
            )
            .unwrap(),
        );
        journal.ingest(f.entries.clone(), time.now_ms()).unwrap();
        let mut report = ServerReport::empty(
            mad[0].clone(),
            CellId::new("madrid").unwrap(),
            time.now_ms(),
        );
        report.services.push(ServiceReport {
            name: "openbao".into(),
            kind: "secrets".into(),
            healthy: true,
            role: "voter".into(),
            detail: "unsealed".into(),
        });
        let t = time.clone();
        let mut panel = Panel::new(
            journal,
            f.keys[&mad[0]].clone(),
            Arc::new(parking_lot::RwLock::new(BTreeMap::from([(
                mad[0].clone(),
                report,
            )]))),
            Arc::new(|_: &CombState| Vec::new()),
            Arc::new(move || t.now_ms()),
        );
        let tools = Arc::new(Tools(Mutex::new(Vec::new())));
        panel.tools = Some(tools.clone());
        panel.remote = Some(Arc::new(Frankfurt));
        Rig {
            app: crate::router(panel.clone()),
            panel,
            tools,
        }
    }

    fn token(r: &Rig, admin: &str) -> String {
        let info = r.panel.journal.state().admins[&AdminId::new(admin).unwrap()].clone();
        crate::auth::issue(&r.panel, &info).unwrap().0
    }

    async fn call(
        r: &Rig,
        admin: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {}", token(r, admin)));
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let req = req
            .body(
                body.map(|b| Body::from(b.to_string()))
                    .unwrap_or_else(Body::empty),
            )
            .unwrap();
        let resp = r.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn setting_a_secret_writes_the_store_first_and_the_version_to_the_journal() {
        let r = rig();
        let (status, body) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/secrets/prod/shop/smtp",
            Some(json!({ "value": "generated-test-value" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["version"], 4);
        assert!(!body.to_string().contains("generated-test-value"));
        let state = r.panel.journal.state();
        assert_eq!(state.secrets["prod/shop/smtp"].version, 4);
        let calls = r.tools.0.lock().clone();
        assert_eq!(calls[0].0, "set");
        assert_eq!(calls[0].1["value"], "generated-test-value");
        let journal =
            serde_json::to_string(&r.panel.journal.page(None, usize::MAX, |_| true)).unwrap();
        assert!(journal.contains("smtp") && !journal.contains("generated-test-value"));
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/secrets/prod/-/api",
            Some(json!({ "value": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert!(r.panel.journal.state().secrets.contains_key("prod/-/api"));
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/secrets/prod/shop/Bad%20Name",
            Some(json!({ "value": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/secrets/prod/shop/smtp",
            Some(json!({ "value": "" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rights_follow_role_and_scope() {
        let r = rig();
        let (status, _) = call(
            &r,
            "viewer",
            "PUT",
            "/api/v1/secrets/prod/shop/smtp",
            Some(json!({ "value": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = call(
            &r,
            "prodops",
            "PUT",
            "/api/v1/secrets/test/shop/smtp",
            Some(json!({ "value": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(r.tools.0.lock().is_empty());
        let (status, _) = call(
            &r,
            "prodops",
            "PUT",
            "/api/v1/secrets/prod/shop/smtp",
            Some(json!({ "value": "x" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, body) = call(&r, "prodops", "GET", "/api/v1/secrets", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_array().unwrap().len(), 1);
        let (status, body) = call(&r, "viewer", "GET", "/api/v1/secrets", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_array().unwrap().len(), 2);
        let (status, _) = call(
            &r,
            "prodops",
            "PUT",
            "/api/v1/dns",
            Some(json!({ "mode": "manual" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = call(
            &r,
            "prodops",
            "PUT",
            "/api/v1/certs/shop.example.org",
            Some(json!({ "mode": "acme_http" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = call(&r, "viewer", "POST", "/api/v1/secrets/rotate", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = call(
            &r,
            "prodops",
            "DELETE",
            "/api/v1/secrets/prod/shop/smtp",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !r.panel
                .journal
                .state()
                .secrets
                .contains_key("prod/shop/smtp")
        );
    }

    #[tokio::test]
    async fn s3_keys_go_to_every_cell_and_only_their_reference_to_the_journal() {
        let r = rig();
        let keys = json!({ "access_key": "AKIDTEST", "secret_key": "generated-test-secret" });
        let (status, body) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/s3-keys/offsite",
            Some(keys.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["secret_ref"], "shared/s3/offsite");
        assert_eq!(body["cells"]["written"][1], "frankfurt");
        assert!(!body.to_string().contains("generated-test-secret"));
        let entries = r
            .panel
            .journal
            .page(None, 10, |e| e.action.kind() == "s3_keys_set");
        assert_eq!(entries.len(), 1);
        let text = serde_json::to_string(&entries[0].action).unwrap();
        assert!(text.contains("shared/s3/offsite"));
        assert!(!text.contains("generated-test-secret") && !text.contains("AKIDTEST"));
        for (admin, wanted) in [
            ("viewer", StatusCode::FORBIDDEN),
            ("prodops", StatusCode::FORBIDDEN),
        ] {
            let (status, _) = call(
                &r,
                admin,
                "PUT",
                "/api/v1/s3-keys/offsite",
                Some(keys.clone()),
            )
            .await;
            assert_eq!(status, wanted, "{admin}");
        }
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/s3-keys/Bad",
            Some(keys.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/s3-keys/offsite",
            Some(json!({ "access_key": "a", "secret_key": "b", "extra": 1 })),
        )
        .await;
        assert!(status.is_client_error(), "{status}");
    }

    #[tokio::test]
    async fn rotation_certificates_and_dns_go_through_the_journal() {
        let r = rig();
        let (status, _) = call(
            &r,
            "owner",
            "POST",
            "/api/v1/secrets/rotate",
            Some(json!({ "reason": "drill" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _) = call(&r, "owner", "POST", "/api/v1/secrets/rotate", None).await;
        assert_eq!(status, StatusCode::CREATED);
        let state = r.panel.journal.state();
        assert_eq!(state.rotations.len(), 2);
        assert_eq!(state.rotations[0].reason, "manual: owner: drill");
        let (status, body) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/certs/shop.example.org",
            Some(json!({ "chain_pem": "C", "key_pem": "K" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert!(!body.to_string().contains("\"K\""));
        assert_eq!(
            r.panel.journal.state().certs["shop.example.org"],
            CertMode::Uploaded {
                secret_ref: "shared/cert/shop.example.org".into()
            }
        );
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/certs/shop.example.org",
            Some(json!({ "chain_pem": "bad", "key_pem": "K" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/certs/*.example.org",
            Some(json!({ "mode": "acme_http" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/certs/*.example.org",
            Some(json!({ "mode": "acme_dns" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _) = call(
            &r,
            "owner",
            "POST",
            "/api/v1/certs/shop.example.org/renew",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(
            r.panel.journal.state().rotations.last().unwrap().reason,
            "certificate: shop.example.org"
        );
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/dns",
            Some(json!({ "mode": "provider", "provider": "cloudflare" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/dns",
            Some(json!({ "mode": "provider", "provider": "cloudflare", "token": "test-token-value" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert!(!body.to_string().contains("test-token-value"));
        assert_eq!(
            r.panel.journal.state().dns,
            Some(DnsMode::Provider {
                provider: "cloudflare".into(),
                secret_ref: "shared/dns/cloudflare".into()
            })
        );
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/dns",
            Some(json!({ "mode": "provider", "provider": "cloudflare" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _) = call(
            &r,
            "owner",
            "PUT",
            "/api/v1/dns",
            Some(json!({ "mode": "own" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(r.panel.journal.state().dns, Some(DnsMode::Own));
        for path in [
            "/api/v1/vault",
            "/api/v1/certs",
            "/api/v1/dns",
            "/api/v1/dns/records",
        ] {
            let (status, body) = call(&r, "viewer", "GET", path, None).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
        }
        let (_, body) = call(&r, "viewer", "GET", "/api/v1/vault", None).await;
        assert_eq!(body["voters"][0]["healthy"], true);
        let (_, same) = call(&r, "viewer", "GET", "/api/v1/vault?cell=madrid", None).await;
        assert_eq!(same, body);
        let (status, body) = call(&r, "viewer", "GET", "/api/v1/vault?cell=frankfurt", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["server"], "frankfurt-b-1");
        assert_eq!(body["remote"], true);
        assert_eq!(body["vault"]["sealed"], false);
        assert_eq!(body["voters"][0]["server"], "frankfurt-b-1");
        assert_eq!(body["voters"][0]["detail"], "sealed");
        let asked: Vec<String> = r
            .tools
            .0
            .lock()
            .iter()
            .filter(|(c, _)| c.starts_with("vault-status@"))
            .map(|(c, _)| c.clone())
            .collect();
        assert_eq!(
            asked,
            ["vault-status@frankfurt-a-1", "vault-status@frankfurt-b-1"]
        );
        let (status, _) = call(&r, "viewer", "GET", "/api/v1/vault?cell=nowhere", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&r, "viewer", "GET", "/api/v1/vault?cell=Bad!", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
