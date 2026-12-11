use crate::api::{duty, write_as};
use crate::auth::Authed;
use crate::ctx::Panel;
use crate::error::{ApiError, ApiResult};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::Method;
use axum::routing::{MethodRouter, get, post};
use celliary_core::action::{Action, Draft};
use celliary_core::rbac::allowed;
use celliary_core::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const DUTY: &str = "sdk";

pub fn routes() -> Vec<(Method, &'static str, MethodRouter<Panel>)> {
    vec![
        (Method::GET, "/api/v1/sdk/units", get(units)),
        (Method::GET, "/api/v1/sdk/names", get(names)),
        (Method::GET, "/api/v1/sdk/queues", get(queues)),
        (Method::GET, "/api/v1/sdk/cellmap", get(cellmap)),
        (Method::POST, "/api/v1/sdk/relocate", post(relocate)),
        (Method::POST, "/api/v1/sdk/failover", post(failover)),
        (
            Method::POST,
            "/api/v1/sdk/relocations/{id}/abort",
            post(abort),
        ),
        (Method::POST, "/api/v1/sdk/names/release", post(release)),
    ]
}

#[derive(Deserialize, Default)]
pub struct Filter {
    pub level: Option<String>,
    pub app: Option<String>,
    pub cell: Option<CellId>,
    pub kind: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct UnitRow {
    pub level: String,
    pub app: String,
    pub kind: String,
    pub unit: String,
    pub home: CellId,
    pub epoch: u64,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct NameRow {
    pub level: String,
    pub app: String,
    pub space: String,
    pub name: String,
    pub kind: String,
    pub unit: String,
    pub cell: CellId,
    pub at_ms: u64,
}

fn split3(s: &str) -> Option<(&str, &str, &str)> {
    let (level, rest) = s.split_once('/')?;
    let (app, tail) = rest.split_once('/')?;
    Some((level, app, tail))
}

fn wanted(f: &Filter, level: &str, app: &str) -> bool {
    f.level.as_deref().is_none_or(|l| l == level) && f.app.as_deref().is_none_or(|a| a == app)
}

pub fn unit_rows(state: &CombState, f: &Filter) -> Vec<UnitRow> {
    state
        .units
        .values()
        .filter_map(|u| {
            let (level, app, kind) = split3(&u.kind)?;
            Some(UnitRow {
                level: level.to_string(),
                app: app.to_string(),
                kind: kind.to_string(),
                unit: u.unit.clone(),
                home: u.cell.clone(),
                epoch: u.epoch,
            })
        })
        .filter(|r| wanted(f, &r.level, &r.app))
        .filter(|r| f.kind.as_deref().is_none_or(|k| k == r.kind))
        .filter(|r| f.cell.as_ref().is_none_or(|c| c == &r.home))
        .take(f.limit.unwrap_or(1_000).min(10_000))
        .collect()
}

pub fn name_rows(state: &CombState, f: &Filter) -> Vec<NameRow> {
    state
        .names
        .values()
        .filter_map(|n| {
            let (level, app, tail) = split3(&n.name)?;
            let (space, name) = tail.split_once('/')?;
            let (kind, unit) = n.unit.split_once('/')?;
            Some(NameRow {
                level: level.to_string(),
                app: app.to_string(),
                space: space.to_string(),
                name: name.to_string(),
                kind: kind.to_string(),
                unit: unit.to_string(),
                cell: n.cell.clone(),
                at_ms: n.at.wall_ms,
            })
        })
        .filter(|r| wanted(f, &r.level, &r.app))
        .filter(|r| f.cell.as_ref().is_none_or(|c| c == &r.cell))
        .take(f.limit.unwrap_or(1_000).min(10_000))
        .collect()
}

pub async fn units(State(p): State<Panel>, _a: Authed, Query(f): Query<Filter>) -> Json<Value> {
    let rows = unit_rows(&p.journal.state(), &f);
    Json(json!({ "units": rows }))
}

pub async fn names(State(p): State<Panel>, _a: Authed, Query(f): Query<Filter>) -> Json<Value> {
    let rows = name_rows(&p.journal.state(), &f);
    Json(json!({ "names": rows }))
}

pub async fn queues(State(p): State<Panel>, _a: Authed) -> ApiResult<Json<Value>> {
    duty(&p, DUTY, "cell_queues", json!({})).await.map(Json)
}

pub async fn cellmap(State(p): State<Panel>, _a: Authed) -> ApiResult<Json<Value>> {
    let proofs = p.journal.page(None, 100_000, |e| {
        matches!(e.action, Action::CellCreate { .. })
    });
    duty(&p, DUTY, "root_proofs", json!({ "proofs": proofs })).await?;
    duty(&p, DUTY, "cellmap", json!({})).await.map(Json)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UnitBody {
    pub level: String,
    pub app: String,
    pub kind: String,
    pub unit: String,
    pub to: CellId,
    #[serde(default)]
    pub force: bool,
}

fn may_move(p: &Panel, admin: &AdminInfo, b: &UnitBody) -> ApiResult<()> {
    let state = p.journal.state();
    if !state.cells.contains_key(&b.to) {
        return Err(ApiError::not_found(format!("no cell {}", b.to)));
    }
    let key = format!("{}/{}/{}/{}", b.level, b.app, b.kind, b.unit);
    let Some(home) = state.units.get(&key) else {
        return Err(ApiError::not_found(format!("no unit {key}")));
    };
    for cell in [&home.cell, &b.to] {
        let probe = Action::UnitHomeSet {
            kind: format!("{}/{}/{}", b.level, b.app, b.kind),
            unit: b.unit.clone(),
            cell: cell.clone(),
            epoch: home.epoch + 1,
        };
        if !allowed(admin, &probe, &state) {
            return Err(ApiError::forbidden(format!(
                "moving units of cell {cell} needs the admin role over it"
            )));
        }
    }
    Ok(())
}

pub async fn relocate(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(b): Json<UnitBody>,
) -> ApiResult<Json<Value>> {
    may_move(&p, &admin, &b)?;
    if b.force {
        return Err(ApiError::bad_request("force applies to failover only"));
    }
    duty(&p, DUTY, "relocate", json!(b)).await.map(Json)
}

pub async fn failover(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(b): Json<UnitBody>,
) -> ApiResult<Json<Value>> {
    may_move(&p, &admin, &b)?;
    duty(&p, DUTY, "failover", json!(b)).await.map(Json)
}

pub async fn abort(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if admin.revoked.is_some() || admin.role == AdminRole::Viewer {
        return Err(ApiError::forbidden(
            "aborting a relocation needs the operator or admin role",
        ));
    }
    if !id.contains('~') {
        return Err(ApiError::bad_request(format!("bad relocation id {id}")));
    }
    duty(&p, DUTY, "abort", json!({ "id": id })).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseBody {
    pub level: String,
    pub app: String,
    pub space: String,
    pub name: String,
}

pub async fn release(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(b): Json<ReleaseBody>,
) -> ApiResult<Json<Value>> {
    let name = format!("{}/{}/{}/{}", b.level, b.app, b.space, b.name);
    let state = p.journal.state();
    let Some(claim) = state.names.get(&name) else {
        return Err(ApiError::not_found(format!("nobody holds {name}")));
    };
    let action = Action::NameRelease { name: name.clone() };
    if !allowed(&admin, &action, &state) {
        return Err(ApiError::forbidden("releasing names needs the admin role"));
    }
    let holder = claim.unit.clone();
    let mut draft = Draft::new(action);
    draft.split_confirmed = true;
    let entry = write_as(&p, &admin, draft)?;
    Ok(Json(
        json!({ "released": name, "holder": holder, "entry": entry.id }),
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
    use std::collections::{BTreeMap, BTreeSet};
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
                "cell_queues" => Ok(
                    json!({ "cell": "madrid", "servers": [{ "server": "madrid-a-1", "outbox": [] }], "missing": [] }),
                ),
                "root_proofs" => {
                    Ok(json!({ "added": body["proofs"].as_array().map(|a| a.len()).unwrap_or(0) }))
                }
                "cellmap" => {
                    Ok(json!({ "comb": "acme", "root_public": "r", "issued_ms": 1, "cells": [] }))
                }
                "relocate" => Ok(json!({ "id": "madrid-a-1~1", "state": "fencing" })),
                "failover" => {
                    Ok(json!({ "kind": body["kind"], "unit": body["unit"], "place": "here" }))
                }
                "abort" => Ok(json!({ "id": body["id"], "state": "aborting" })),
                _ => Err((404, "no such call".into())),
            }
        }
    }

    struct Rig {
        app: axum::Router,
        panel: Panel,
        tools: Arc<Tools>,
        hit: Mutex<BTreeSet<(String, String)>>,
    }

    fn rig() -> Rig {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        f.standard_cell("frankfurt", "eu", "Frankfurt", 50.1, 8.7);
        for (id, role) in [("viewer", AdminRole::Viewer), ("oper", AdminRole::Operator)] {
            f.root_write(Action::AdminGrant {
                admin: AdminId::new(id).unwrap(),
                name: id.into(),
                role,
                scope: Scope::Comb,
                public_key: None,
                adapters: Default::default(),
            });
        }
        let node = Author::Node(mad[0].clone());
        f.write(
            &mad[0],
            node.clone(),
            Action::UnitHomeSet {
                kind: "prod/chat/room".into(),
                unit: "r1".into(),
                cell: CellId::new("madrid").unwrap(),
                epoch: 7,
            },
        );
        f.write(
            &mad[0],
            node.clone(),
            Action::UnitHomeSet {
                kind: "prod/chat/account".into(),
                unit: "a1".into(),
                cell: CellId::new("madrid").unwrap(),
                epoch: 3,
            },
        );
        f.write(
            &mad[0],
            node,
            Action::NameClaim {
                name: "prod/chat/user/ann".into(),
                unit: "account/a1".into(),
                cell: CellId::new("madrid").unwrap(),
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
        let t = time.clone();
        let mut panel = Panel::new(
            journal,
            f.keys[&mad[0]].clone(),
            Arc::new(parking_lot::RwLock::new(BTreeMap::new())),
            Arc::new(|_: &CombState| Vec::new()),
            Arc::new(move || t.now_ms()),
        );
        let tools = Arc::new(Tools(Mutex::new(Vec::new())));
        panel.tools = Some(tools.clone());
        Rig {
            app: crate::router(panel.clone()),
            panel,
            tools,
            hit: Mutex::new(BTreeSet::new()),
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
        route: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        r.hit
            .lock()
            .insert((method.to_lowercase(), route.to_string()));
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
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    const UNITS: &str = "/api/v1/sdk/units";
    const NAMES: &str = "/api/v1/sdk/names";
    const QUEUES: &str = "/api/v1/sdk/queues";
    const CELLMAP: &str = "/api/v1/sdk/cellmap";
    const RELOCATE: &str = "/api/v1/sdk/relocate";
    const FAILOVER: &str = "/api/v1/sdk/failover";
    const ABORT: &str = "/api/v1/sdk/relocations/{id}/abort";
    const RELEASE: &str = "/api/v1/sdk/names/release";

    fn move_body(to: &str) -> Value {
        json!({ "level": "prod", "app": "chat", "kind": "room", "unit": "r1", "to": to })
    }

    #[tokio::test]
    async fn every_sdk_route_answers_and_needs_a_session() {
        let r = rig();
        let abort = "/api/v1/sdk/relocations/madrid-a-1~1/abort".to_string();
        for (m, route, uri) in [
            ("GET", UNITS, UNITS.to_string()),
            ("GET", NAMES, NAMES.to_string()),
            ("GET", QUEUES, QUEUES.to_string()),
            ("GET", CELLMAP, CELLMAP.to_string()),
            ("POST", RELOCATE, RELOCATE.to_string()),
            ("POST", FAILOVER, FAILOVER.to_string()),
            ("POST", ABORT, abort),
            ("POST", RELEASE, RELEASE.to_string()),
        ] {
            let (s, _) = call(&r, m, route, &uri, None, Some(json!({}))).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{m} {uri}");
        }
        let documented = crate::openapi::spec_operations(include_str!("../openapi/sdk.json"));
        let routed = crate::openapi::operations(
            &super::routes()
                .into_iter()
                .map(|(m, p, _)| (m, p))
                .collect::<Vec<_>>(),
        );
        assert_eq!(documented, routed);
        assert_eq!(*r.hit.lock(), routed);
    }

    #[tokio::test]
    async fn viewers_see_units_names_queues_and_the_cell_map() {
        let r = rig();
        let t = token(&r, "viewer");
        let (s, v) = call(
            &r,
            "GET",
            UNITS,
            "/api/v1/sdk/units?app=chat&kind=room",
            Some(&t),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(
            v["units"],
            json!([{ "level": "prod", "app": "chat", "kind": "room", "unit": "r1", "home": "madrid", "epoch": 7 }])
        );
        let (_, v) = call(
            &r,
            "GET",
            UNITS,
            "/api/v1/sdk/units?cell=frankfurt",
            Some(&t),
            None,
        )
        .await;
        assert_eq!(v["units"], json!([]));
        let (s, v) = call(&r, "GET", NAMES, NAMES, Some(&t), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["names"][0]["name"], "ann");
        assert_eq!(v["names"][0]["space"], "user");
        assert_eq!(v["names"][0]["unit"], "a1");
        let (s, v) = call(&r, "GET", QUEUES, QUEUES, Some(&t), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["servers"][0]["server"], "madrid-a-1");
        let (s, v) = call(&r, "GET", CELLMAP, CELLMAP, Some(&t), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let calls = r.tools.0.lock().clone();
        let pushed = calls.iter().find(|c| c.1 == "root_proofs").unwrap();
        assert_eq!(pushed.2["proofs"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn moving_units_needs_rights_and_reaches_the_duty() {
        let r = rig();
        let viewer = token(&r, "viewer");
        let (s, _) = call(
            &r,
            "POST",
            RELOCATE,
            RELOCATE,
            Some(&viewer),
            Some(move_body("frankfurt")),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let oper = token(&r, "oper");
        let (s, _) = call(
            &r,
            "POST",
            RELOCATE,
            RELOCATE,
            Some(&oper),
            Some(move_body("frankfurt")),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let admin = token(&r, "owner");
        let (s, _) = call(
            &r,
            "POST",
            RELOCATE,
            RELOCATE,
            Some(&admin),
            Some(move_body("nowhere")),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let mut missing = move_body("frankfurt");
        missing["unit"] = json!("r9");
        let (s, _) = call(&r, "POST", RELOCATE, RELOCATE, Some(&admin), Some(missing)).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, v) = call(
            &r,
            "POST",
            RELOCATE,
            RELOCATE,
            Some(&admin),
            Some(move_body("frankfurt")),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["state"], "fencing");
        let mut forced = move_body("frankfurt");
        forced["force"] = json!(true);
        let (s, _) = call(
            &r,
            "POST",
            RELOCATE,
            RELOCATE,
            Some(&admin),
            Some(forced.clone()),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, v) = call(&r, "POST", FAILOVER, FAILOVER, Some(&admin), Some(forced)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let uri = "/api/v1/sdk/relocations/madrid-a-1~1/abort";
        let (s, _) = call(&r, "POST", ABORT, uri, Some(&viewer), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = call(
            &r,
            "POST",
            ABORT,
            "/api/v1/sdk/relocations/bad/abort",
            Some(&oper),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, v) = call(&r, "POST", ABORT, uri, Some(&oper), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let calls = r.tools.0.lock().clone();
        let names: Vec<&str> = calls.iter().map(|c| c.1.as_str()).collect();
        assert_eq!(names, ["relocate", "failover", "abort"]);
        assert!(calls.iter().all(|c| c.0 == "sdk"));
    }

    #[tokio::test]
    async fn admins_release_names_through_the_journal() {
        let r = rig();
        let body = json!({ "level": "prod", "app": "chat", "space": "user", "name": "ann" });
        let oper = token(&r, "oper");
        let (s, _) = call(
            &r,
            "POST",
            RELEASE,
            RELEASE,
            Some(&oper),
            Some(body.clone()),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let owner = token(&r, "owner");
        let (s, v) = call(
            &r,
            "POST",
            RELEASE,
            RELEASE,
            Some(&owner),
            Some(body.clone()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["holder"], "account/a1");
        assert!(r.panel.journal.state().names.is_empty());
        let (s, _) = call(&r, "POST", RELEASE, RELEASE, Some(&owner), Some(body)).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
}
