use crate::api::{duty, write_as};
use crate::auth::Authed;
use crate::ctx::Panel;
use crate::error::{ApiError, ApiResult};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{MethodRouter, get, post, put};
use celliary_core::action::Draft;
use celliary_core::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub const TUNNEL_CLASSES: [&str; 5] = ["etcd", "postgres_sync", "iggy", "media", "pinned"];

pub fn routes() -> Vec<(Method, &'static str, MethodRouter<Panel>)> {
    vec![
        (Method::GET, "/api/v1/net/status", get(status)),
        (Method::GET, "/api/v1/net/tunnels", get(tunnels)),
        (Method::PUT, "/api/v1/net/tunnels/{a}/{b}", put(set_tunnel)),
        (Method::POST, "/api/v1/net/devices", post(device)),
    ]
}

pub async fn status(State(p): State<Panel>, _a: Authed) -> ApiResult<Json<Value>> {
    duty(&p, "net", "status", json!({})).await.map(Json)
}

#[derive(Serialize)]
pub struct TunnelEnd {
    pub server: ServerId,
    pub reported: bool,
    pub healthy: bool,
    pub detail: String,
}

#[derive(Serialize)]
pub struct TunnelView {
    pub a: ServerId,
    pub b: ServerId,
    pub classes: BTreeSet<String>,
    pub pinned: bool,
    pub set: Hlc,
    pub ends: Vec<TunnelEnd>,
}

pub async fn tunnels(State(p): State<Panel>, _a: Authed) -> Json<Vec<TunnelView>> {
    let state = p.journal.state();
    let reports = p.reports();
    let end = |me: &ServerId, peer: &ServerId| {
        let found = reports.get(me).and_then(|r| {
            r.services
                .iter()
                .find(|s| s.kind == "wireguard" && s.name == format!("wg-{peer}"))
        });
        TunnelEnd {
            server: me.clone(),
            reported: found.is_some(),
            healthy: found.is_some_and(|s| s.healthy),
            detail: found.map(|s| s.detail.clone()).unwrap_or_default(),
        }
    };
    Json(
        state
            .tunnels
            .values()
            .map(|t| TunnelView {
                a: t.a.clone(),
                b: t.b.clone(),
                pinned: t.classes.contains("pinned"),
                classes: t.classes.clone(),
                set: t.set,
                ends: vec![end(&t.a, &t.b), end(&t.b, &t.a)],
            })
            .collect(),
    )
}

#[derive(Deserialize)]
pub struct TunnelClasses {
    pub classes: BTreeSet<String>,
}

pub async fn set_tunnel(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path((a, b)): Path<(String, String)>,
    Json(req): Json<TunnelClasses>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let parse = |s: String| ServerId::new(s).map_err(|e| ApiError::bad_request(e.to_string()));
    let (a, b) = (parse(a)?, parse(b)?);
    if a == b {
        return Err(ApiError::bad_request(
            "a tunnel needs two different servers",
        ));
    }
    let state = p.journal.state();
    for s in [&a, &b] {
        match state.servers.get(s) {
            Some(info) if info.state != ServerState::Removed => {}
            _ => return Err(ApiError::not_found(format!("no server {s}"))),
        }
    }
    if let Some(bad) = req
        .classes
        .iter()
        .find(|c| !TUNNEL_CLASSES.contains(&c.as_str()))
    {
        return Err(ApiError::bad_request(format!(
            "unknown tunnel class {bad:?}; use {}",
            TUNNEL_CLASSES.join(", ")
        )));
    }
    let e = write_as(
        &p,
        &admin,
        Draft::new(Action::TunnelSet {
            a,
            b,
            classes: req.classes,
        }),
    )?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "entry": e.id, "hlc": e.hlc, "committed": p.journal.committed(&e.id) })),
    ))
}

#[derive(Deserialize)]
pub struct DeviceRequest {
    pub device: String,
}

pub async fn device(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(req): Json<DeviceRequest>,
) -> ApiResult<impl IntoResponse> {
    if admin.revoked.is_some() || admin.role != AdminRole::Admin || admin.scope != Scope::Comb {
        return Err(ApiError::forbidden(
            "only a comb-wide admin may enrol a device in OpenZiti",
        ));
    }
    if !valid(&req.device) {
        return Err(ApiError::bad_request(format!(
            "{:?} is not a valid device name",
            req.device
        )));
    }
    let token = duty(
        &p,
        "net",
        "device_token",
        json!({ "admin": admin.id, "device": req.device }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(token),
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

    struct Tools(Mutex<Vec<(String, String, Value)>>);

    #[async_trait]
    impl NodeTools for Tools {
        async fn duty(&self, duty: &str, call: &str, body: Value) -> Result<Value, (u16, String)> {
            self.0
                .lock()
                .push((duty.to_string(), call.to_string(), body.clone()));
            match call {
                "status" => Ok(json!({ "applier": "madrid-a-1", "services": ["celliary.panel"] })),
                "device_token" => {
                    Ok(json!({ "identity": "admin.owner.laptop", "jwt": "test-token" }))
                }
                _ => Err((404, "no such call".into())),
            }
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
        let owner = Author::Admin(AdminId::new("owner").unwrap());
        for (id, scope) in [
            ("zoned", Scope::Zone(ZoneId::new("eu").unwrap())),
            ("viewer", Scope::Comb),
        ] {
            f.root_write(Action::AdminGrant {
                admin: AdminId::new(id).unwrap(),
                name: id.into(),
                role: if id == "viewer" {
                    AdminRole::Viewer
                } else {
                    AdminRole::Admin
                },
                scope,
                public_key: None,
                adapters: Default::default(),
            });
        }
        f.write(
            &mad[0],
            owner,
            Action::TunnelSet {
                a: mad[0].clone(),
                b: mad[4].clone(),
                classes: ["etcd".to_string()].into(),
            },
        );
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
            name: format!("wg-{}", mad[4]),
            kind: "wireguard".into(),
            healthy: true,
            role: "etcd".into(),
            detail: "cwg1 handshake 3s ago".into(),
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
        Rig {
            app: crate::router(panel.clone()),
            panel,
            tools,
        }
    }

    fn token(r: &Rig, admin: &str) -> String {
        let info = r
            .panel
            .journal
            .state()
            .admins
            .get(&AdminId::new(admin).unwrap())
            .cloned()
            .unwrap();
        crate::auth::issue(&r.panel, &info).unwrap().0
    }

    async fn call(
        r: &Rig,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value, Option<String>) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let req = match body {
            Some(b) => req
                .header("content-type", "application/json")
                .body(Body::from(b.to_string()))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let resp = r.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let cache = resp
            .headers()
            .get("cache-control")
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            cache,
        )
    }

    #[tokio::test]
    async fn status_comes_from_the_net_duty() {
        let r = rig();
        let (s, _, _) = call(&r, "GET", "/api/v1/net/status", None, None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let t = token(&r, "owner");
        let (s, v, _) = call(&r, "GET", "/api/v1/net/status", Some(&t), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["applier"], "madrid-a-1");
        assert_eq!(r.tools.0.lock()[0].1, "status");
    }

    #[tokio::test]
    async fn tunnels_show_classes_and_health_and_admins_set_classes() {
        let r = rig();
        let t = token(&r, "owner");
        let (s, v, _) = call(&r, "GET", "/api/v1/net/tunnels", Some(&t), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v[0]["classes"], json!(["etcd"]));
        assert_eq!(v[0]["ends"][0]["healthy"], true);
        assert_eq!(v[0]["ends"][1]["reported"], false);
        let (s, v, _) = call(
            &r,
            "PUT",
            "/api/v1/net/tunnels/madrid-b-1/madrid-a-1",
            Some(&t),
            Some(json!({ "classes": ["media", "pinned"] })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let (_, v, _) = call(&r, "GET", "/api/v1/net/tunnels", Some(&t), None).await;
        assert_eq!(v.as_array().unwrap().len(), 2);
        let pinned = v
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["b"] == "madrid-b-1")
            .unwrap();
        assert_eq!(pinned["pinned"], true);
        let (s, _, _) = call(
            &r,
            "PUT",
            "/api/v1/net/tunnels/madrid-a-1/madrid-b-1",
            Some(&t),
            Some(json!({ "classes": ["fast"] })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _, _) = call(
            &r,
            "PUT",
            "/api/v1/net/tunnels/madrid-a-1/nowhere-1",
            Some(&t),
            Some(json!({ "classes": [] })),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let viewer = token(&r, "viewer");
        let (s, _, _) = call(
            &r,
            "PUT",
            "/api/v1/net/tunnels/madrid-a-1/madrid-b-1",
            Some(&viewer),
            Some(json!({ "classes": [] })),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = call(
            &r,
            "PUT",
            "/api/v1/net/tunnels/madrid-a-1/madrid-b-1",
            Some(&t),
            Some(json!({ "classes": [] })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let (_, v, _) = call(&r, "GET", "/api/v1/net/tunnels", Some(&t), None).await;
        assert_eq!(v.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn only_comb_wide_admins_get_a_device_token_and_it_is_not_cached() {
        let r = rig();
        for admin in ["zoned", "viewer"] {
            let t = token(&r, admin);
            let (s, _, _) = call(
                &r,
                "POST",
                "/api/v1/net/devices",
                Some(&t),
                Some(json!({ "device": "laptop" })),
            )
            .await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{admin}");
        }
        assert!(r.tools.0.lock().is_empty());
        let t = token(&r, "owner");
        let (s, _, _) = call(
            &r,
            "POST",
            "/api/v1/net/devices",
            Some(&t),
            Some(json!({ "device": "Not Valid" })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, v, cache) = call(
            &r,
            "POST",
            "/api/v1/net/devices",
            Some(&t),
            Some(json!({ "device": "laptop" })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        assert_eq!(v["identity"], "admin.owner.laptop");
        assert_eq!(cache.as_deref(), Some("no-store"));
        let calls = r.tools.0.lock().clone();
        assert_eq!(
            calls,
            vec![(
                "net".to_string(),
                "device_token".to_string(),
                json!({ "admin": "owner", "device": "laptop" })
            )]
        );
        let journal = r.panel.journal.state();
        assert!(!format!("{:?}", journal).contains("test-token"));
    }
}
