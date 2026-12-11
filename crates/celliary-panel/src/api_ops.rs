use crate::api::{duty, write_as};
use crate::auth::Authed;
use crate::ctx::Panel;
use crate::error::{ApiError, ApiResult};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode};
use axum::routing::{MethodRouter, get, post, put};
use celliary_core::action::Draft;
use celliary_core::rbac::allowed;
use celliary_core::*;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const DUTY: &str = "ops-alerts";
pub const MAX_FIELD: usize = 16 * 1024;

pub fn routes() -> Vec<(Method, &'static str, MethodRouter<Panel>)> {
    vec![
        (Method::GET, "/api/v1/ops/channels", get(channels)),
        (
            Method::PUT,
            "/api/v1/ops/channels/{channel}/secret",
            put(set_secret),
        ),
        (
            Method::POST,
            "/api/v1/ops/channels/{channel}/test",
            post(test),
        ),
        (Method::POST, "/api/v1/ops/alerts/{alert}/ack", post(ack)),
        (Method::GET, "/api/v1/ops/deliveries", get(deliveries)),
    ]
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

fn written(p: &Panel, e: &Entry, extra: Value) -> Value {
    let mut out = json!({ "entry": e.id, "hlc": e.hlc, "committed": p.journal.committed(&e.id) });
    if let (Some(o), Value::Object(x)) = (out.as_object_mut(), extra) {
        o.extend(x);
    }
    out
}

fn channel_of(p: &Panel, raw: String) -> ApiResult<AlertChannel> {
    let id = ObjectId::new(raw).map_err(|e| ApiError::bad_request(e.to_string()))?;
    p.journal
        .state()
        .channels
        .get(&id)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("no alert channel {id}")))
}

pub fn event_of(detail: &str) -> &str {
    detail
        .split(':')
        .next()
        .and_then(|h| h.split_whitespace().next())
        .unwrap_or("")
}

pub async fn channels(State(p): State<Panel>, _a: Authed) -> ApiResult<Json<Value>> {
    let state = p.journal.state();
    let (held, problem): (BTreeMap<String, String>, Option<String>) =
        match duty(&p, DUTY, "secret_status", json!({})).await {
            Ok(v) => (
                v["channels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| {
                        Some((
                            r["channel"].as_str()?.to_string(),
                            r["secret"].as_str()?.to_string(),
                        ))
                    })
                    .collect(),
                None,
            ),
            Err(e) => (BTreeMap::new(), Some(e.message)),
        };
    let mut last: BTreeMap<&ObjectId, (&Delivery, &ObjectId)> = BTreeMap::new();
    for a in state.alerts.values() {
        for d in &a.deliveries {
            let slot = last.entry(&d.channel).or_insert((d, &a.id));
            if d.at > slot.0.at {
                *slot = (d, &a.id);
            }
        }
    }
    let rows: Vec<Value> = state
        .channels
        .values()
        .map(|c| {
            let mut v = json!({
                "id": c.id,
                "kind": c.kind,
                "name": c.name,
                "target": c.target,
                "secret_ref": c.secret_ref,
                "min_severity": c.min_severity,
                "enabled": c.enabled,
                "secret": held.get(c.id.as_str()).cloned().unwrap_or_else(|| "unknown".into()),
                "last_delivery": last.get(&c.id).map(|(d, alert)| json!({
                    "alert": alert,
                    "event": event_of(&d.detail),
                    "ok": d.ok,
                    "detail": d.detail,
                    "at_ms": d.at.wall_ms,
                })),
            });
            if let (Some(o), Some(e)) = (v.as_object_mut(), &problem) {
                o.insert("secret_error".into(), json!(e));
            }
            v
        })
        .collect();
    Ok(Json(Value::Array(rows)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretBody {
    pub fields: Map<String, Value>,
}

pub async fn set_secret(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path(channel): Path<String>,
    Json(body): Json<SecretBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let mut ch = channel_of(&p, channel)?;
    check(
        &p,
        &admin,
        &Action::AlertChannelSet {
            channel: ch.clone(),
        },
    )?;
    if body.fields.is_empty() {
        return Err(ApiError::bad_request("give at least one field"));
    }
    let mut fields = Map::new();
    for (k, v) in body.fields {
        let Some(s) = v.as_str() else {
            return Err(ApiError::bad_request(format!("field {k} must be a string")));
        };
        if s.len() > MAX_FIELD {
            return Err(ApiError::bad_request(format!("field {k} is too long")));
        }
        fields.insert(k, Value::String(s.to_string()));
    }
    let version = ObjectId::generate("v").to_string();
    let stored = duty(
        &p,
        DUTY,
        "secret_set",
        json!({ "channel": ch.id, "version": version, "fields": fields }),
    )
    .await?;
    let secret_ref = stored["secret_ref"]
        .as_str()
        .ok_or_else(|| ApiError::internal("the alerts duty did not say where it kept the secret"))?
        .to_string();
    ch.secret_ref = Some(secret_ref.clone());
    let e = write_as(
        &p,
        &admin,
        Draft::new(Action::AlertChannelSet { channel: ch }),
    )?;
    Ok((
        StatusCode::OK,
        Json(written(
            &p,
            &e,
            json!({
                "secret_ref": secret_ref,
                "version": version,
                "stored": stored["stored"],
                "failed": stored["failed"],
            }),
        )),
    ))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct TestBody {
    #[serde(default)]
    pub to: Option<String>,
}

pub async fn test(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path(channel): Path<String>,
    body: Option<Json<TestBody>>,
) -> ApiResult<Json<Value>> {
    let ch = channel_of(&p, channel)?;
    check(
        &p,
        &admin,
        &Action::AlertChannelSet {
            channel: ch.clone(),
        },
    )?;
    let to = body.map(|b| b.0.to).unwrap_or_default();
    let r = duty(&p, DUTY, "test", json!({ "channel": ch.id, "to": to })).await?;
    Ok(Json(json!({
        "channel": ch.id,
        "ok": r["ok"].as_bool().unwrap_or(false),
        "detail": r["detail"],
        "simulated": r["simulated"].as_bool().unwrap_or(false),
    })))
}

pub async fn ack(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Path(alert): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = ObjectId::new(alert).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let state = p.journal.state();
    let a = state
        .alerts
        .get(&id)
        .ok_or_else(|| ApiError::not_found(format!("no alert {id}")))?;
    let action = Action::AlertAck { alert: id.clone() };
    check(&p, &admin, &action)?;
    if let Some(ack) = &a.acked {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "already_acknowledged",
            format!("alert {id} was acknowledged by {}", ack.admin),
        ));
    }
    let e = write_as(&p, &admin, Draft::new(action))?;
    Ok((
        StatusCode::CREATED,
        Json(written(&p, &e, json!({ "alert": id }))),
    ))
}

#[derive(Deserialize, Default)]
pub struct DeliveryQuery {
    pub alert: Option<String>,
    pub channel: Option<String>,
    pub limit: Option<usize>,
}

pub async fn deliveries(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<DeliveryQuery>,
) -> ApiResult<Json<Value>> {
    let state = p.journal.state();
    let limit = q.limit.unwrap_or(200).clamp(1, 1_000);
    let mut rows: Vec<(Hlc, Value)> = Vec::new();
    let wanted_channel = |c: &ObjectId| q.channel.as_deref().is_none_or(|x| x == c.as_str());
    if q.alert.is_none() {
        for t in state
            .channel_tests
            .iter()
            .filter(|t| wanted_channel(&t.channel))
        {
            rows.push((
                t.at,
                json!({
                    "alert": "",
                    "channel": t.channel,
                    "event": "test",
                    "ok": t.ok,
                    "detail": t.detail,
                    "at_ms": t.at.wall_ms,
                    "cell": t.server.as_ref().and_then(|s| state.servers.get(s)).map(|s| s.cell.clone()),
                    "severity": "info",
                    "key": "test",
                    "server": t.server,
                }),
            ));
        }
        for d in state.drills.values() {
            for n in d.notices.iter().filter(|n| wanted_channel(&n.channel)) {
                rows.push((
                    n.at,
                    json!({
                        "alert": "",
                        "drill": d.id,
                        "channel": n.channel,
                        "event": n.event,
                        "ok": n.ok,
                        "detail": n.detail,
                        "at_ms": n.at.wall_ms,
                        "severity": "info",
                        "key": format!("drill {}", d.id),
                    }),
                ));
            }
        }
    }
    for a in state.alerts.values() {
        if q.alert.as_deref().is_some_and(|x| x != a.id.as_str()) {
            continue;
        }
        for d in &a.deliveries {
            if q.channel
                .as_deref()
                .is_some_and(|x| x != d.channel.as_str())
            {
                continue;
            }
            rows.push((
                d.at,
                json!({
                    "alert": a.id,
                    "channel": d.channel,
                    "event": event_of(&d.detail),
                    "ok": d.ok,
                    "detail": d.detail,
                    "at_ms": d.at.wall_ms,
                    "cell": a.cell,
                    "severity": a.severity,
                    "key": a.key,
                }),
            ));
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    rows.truncate(limit);
    Ok(Json(Value::Array(
        rows.into_iter().map(|(_, v)| v).collect(),
    )))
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
                "secret_status" => Ok(json!({
                    "server": "madrid-a-1",
                    "channels": [{ "channel": "tg", "secret": "set" }, { "channel": "hook", "secret": "not_needed" }]
                })),
                "secret_set" => {
                    if body["fields"].get("nope").is_some() {
                        return Err((400, "telegram channels take token, api".into()));
                    }
                    Ok(json!({
                        "channel": body["channel"],
                        "version": body["version"],
                        "secret_ref": format!("ops/channels/{}#{}", body["channel"].as_str().unwrap(), body["version"].as_str().unwrap()),
                        "stored": ["madrid-a-1", "madrid-b-1"],
                        "failed": [{ "server": "madrid-c-1", "error": "unreachable" }],
                    }))
                }
                "test" => Ok(json!({ "ok": true, "detail": "message 42", "simulated": false })),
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

    fn channel(id: &str, kind: ChannelKind) -> AlertChannel {
        AlertChannel {
            id: ObjectId::new(id).unwrap(),
            kind,
            name: id.into(),
            target: "-1001".into(),
            secret_ref: None,
            min_severity: Severity::Warning,
            enabled: true,
        }
    }

    fn rig() -> Rig {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        let owner = Author::Admin(AdminId::new("owner").unwrap());
        for (id, role, scope) in [
            ("viewer", AdminRole::Viewer, Scope::Comb),
            ("oper", AdminRole::Operator, Scope::Comb),
            (
                "zoned",
                AdminRole::Admin,
                Scope::Zone(ZoneId::new("eu").unwrap()),
            ),
        ] {
            f.root_write(Action::AdminGrant {
                admin: AdminId::new(id).unwrap(),
                name: id.into(),
                role,
                scope,
                public_key: None,
                adapters: Default::default(),
            });
        }
        for ch in [
            channel("tg", ChannelKind::Telegram),
            channel("hook", ChannelKind::Webhook),
        ] {
            f.write(
                &mad[0],
                owner.clone(),
                Action::AlertChannelSet { channel: ch },
            );
        }
        let ctl = Author::Controller(CellId::new("madrid").unwrap());
        for (alert, sev) in [("a1", Severity::Critical), ("a2", Severity::Warning)] {
            f.write(
                &mad[0],
                ctl.clone(),
                Action::AlertRaise {
                    alert: ObjectId::new(alert).unwrap(),
                    cell: Some(CellId::new("madrid").unwrap()),
                    severity: sev,
                    key: format!("madrid/{alert}"),
                    text: "disk full".into(),
                    server: None,
                },
            );
        }
        for (alert, ch, ok, detail) in [
            ("a1", "tg", true, "alert: message 41"),
            ("a1", "hook", false, "alert: HTTP 502: upstream down"),
            ("a2", "hook", true, "alert: HTTP 204"),
            ("a1", "tg", true, "escalation to owner: call CA1"),
        ] {
            f.write(
                &mad[0],
                ctl.clone(),
                Action::AlertSent {
                    alert: ObjectId::new(alert).unwrap(),
                    channel: ObjectId::new(ch).unwrap(),
                    ok,
                    detail: detail.into(),
                },
            );
        }
        let drill = ObjectId::new("d1").unwrap();
        f.write(
            &mad[0],
            owner.clone(),
            Action::DrillSchedule {
                drill: drill.clone(),
                kind: DrillKind::KillServer {
                    server: mad[3].clone(),
                },
                at_ms: f.clock_ms + 3_600_000,
            },
        );
        f.write(
            &mad[0],
            ctl.clone(),
            Action::DrillNotice {
                drill,
                event: "drill_announce".into(),
                channel: ObjectId::new("tg").unwrap(),
                ok: true,
                detail: "message 43".into(),
            },
        );
        f.write(
            &mad[2],
            Author::Node(mad[2].clone()),
            Action::ChannelTested {
                channel: ObjectId::new("hook").unwrap(),
                ok: false,
                detail: "HTTP 404".into(),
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

    const SECRET: &str = "/api/v1/ops/channels/{channel}/secret";
    const TEST: &str = "/api/v1/ops/channels/{channel}/test";
    const ACK: &str = "/api/v1/ops/alerts/{alert}/ack";
    const CHANNELS: &str = "/api/v1/ops/channels";
    const DELIVERIES: &str = "/api/v1/ops/deliveries";

    #[tokio::test]
    async fn every_ops_route_answers_and_needs_a_session() {
        let r = rig();
        for (m, route, uri) in [
            ("GET", CHANNELS, CHANNELS.to_string()),
            ("PUT", SECRET, "/api/v1/ops/channels/tg/secret".to_string()),
            ("POST", TEST, "/api/v1/ops/channels/tg/test".to_string()),
            ("POST", ACK, "/api/v1/ops/alerts/a1/ack".to_string()),
            ("GET", DELIVERIES, DELIVERIES.to_string()),
        ] {
            let (s, _) = call(&r, m, route, &uri, None, Some(json!({}))).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{m} {uri}");
        }
        let documented: BTreeSet<(String, String)> =
            crate::openapi::spec_operations(include_str!("../openapi/ops.json"));
        let routed: BTreeSet<(String, String)> = crate::openapi::operations(
            &super::routes()
                .into_iter()
                .map(|(m, p, _)| (m, p))
                .collect::<Vec<_>>(),
        );
        assert_eq!(documented, routed);
        assert_eq!(*r.hit.lock(), routed);
    }

    #[tokio::test]
    async fn channels_show_secret_status_and_last_delivery() {
        let r = rig();
        let t = token(&r, "viewer");
        let (s, v) = call(&r, "GET", CHANNELS, CHANNELS, Some(&t), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let tg = v
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "tg")
            .unwrap();
        assert_eq!(tg["secret"], "set");
        assert_eq!(tg["kind"], "telegram");
        assert_eq!(tg["last_delivery"]["event"], "escalation");
        assert_eq!(tg["last_delivery"]["alert"], "a1");
        let hook = v
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "hook")
            .unwrap();
        assert_eq!(hook["last_delivery"]["detail"], "alert: HTTP 204");
    }

    #[tokio::test]
    async fn admins_replace_a_secret_and_only_its_reference_reaches_the_journal() {
        let r = rig();
        let value = format!("7000000:{}", test_value());
        let uri = "/api/v1/ops/channels/tg/secret";
        for who in ["viewer", "oper", "zoned"] {
            let t = token(&r, who);
            let (s, _) = call(
                &r,
                "PUT",
                SECRET,
                uri,
                Some(&t),
                Some(json!({ "fields": { "token": value } })),
            )
            .await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{who}");
        }
        assert!(r.tools.0.lock().is_empty());
        let t = token(&r, "owner");
        let (s, _) = call(
            &r,
            "PUT",
            SECRET,
            "/api/v1/ops/channels/nope/secret",
            Some(&t),
            Some(json!({ "fields": { "token": value } })),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        for bad in [
            json!({ "fields": {} }),
            json!({ "fields": { "token": 5 } }),
            json!({ "fields": { "token": "x" }, "other": 1 }),
            json!({ "fields": { "nope": "x" } }),
        ] {
            let (s, v) = call(&r, "PUT", SECRET, uri, Some(&t), Some(bad.clone())).await;
            assert!(
                s == StatusCode::BAD_REQUEST || s == StatusCode::UNPROCESSABLE_ENTITY,
                "{bad} -> {s} {v}"
            );
        }
        let (s, v) = call(
            &r,
            "PUT",
            SECRET,
            uri,
            Some(&t),
            Some(json!({ "fields": { "token": value } })),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let version = v["version"].as_str().unwrap().to_string();
        assert_eq!(v["secret_ref"], format!("ops/channels/tg#{version}"));
        assert_eq!(v["stored"].as_array().unwrap().len(), 2);
        assert_eq!(v["failed"][0]["server"], "madrid-c-1");
        assert!(!v.to_string().contains(&value));
        let state = r.panel.journal.state();
        let ch = &state.channels[&ObjectId::new("tg").unwrap()];
        assert_eq!(
            ch.secret_ref.as_deref(),
            Some(format!("ops/channels/tg#{version}").as_str())
        );
        let entries =
            serde_json::to_string(&r.panel.journal.store().load_entries().unwrap()).unwrap();
        assert!(!entries.contains(&value));
        let calls = r.tools.0.lock().clone();
        let set = calls.iter().rev().find(|c| c.1 == "secret_set").unwrap();
        assert_eq!(set.0, "ops-alerts");
        assert_eq!(set.2["fields"]["token"], value);
    }

    fn test_value() -> String {
        celliary_core::crypto::KeyPair::generate()
            .public_b64()
            .replace(['-', '_', '='], "")
    }

    #[tokio::test]
    async fn admins_send_a_test_message() {
        let r = rig();
        let viewer = token(&r, "viewer");
        let (s, _) = call(
            &r,
            "POST",
            TEST,
            "/api/v1/ops/channels/tg/test",
            Some(&viewer),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let t = token(&r, "owner");
        let (s, v) = call(
            &r,
            "POST",
            TEST,
            "/api/v1/ops/channels/tg/test",
            Some(&t),
            Some(json!({ "to": "-1002" })),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["ok"], true);
        assert_eq!(v["detail"], "message 42");
        let calls = r.tools.0.lock().clone();
        assert_eq!(
            calls.last().unwrap().2,
            json!({ "channel": "tg", "to": "-1002" })
        );
        let (s, _) = call(
            &r,
            "POST",
            TEST,
            "/api/v1/ops/channels/tg/test",
            Some(&t),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
    }

    #[tokio::test]
    async fn operators_acknowledge_alerts_once() {
        let r = rig();
        let viewer = token(&r, "viewer");
        let (s, _) = call(
            &r,
            "POST",
            ACK,
            "/api/v1/ops/alerts/a1/ack",
            Some(&viewer),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let oper = token(&r, "oper");
        let (s, _) = call(
            &r,
            "POST",
            ACK,
            "/api/v1/ops/alerts/zz/ack",
            Some(&oper),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, v) = call(
            &r,
            "POST",
            ACK,
            "/api/v1/ops/alerts/a1/ack",
            Some(&oper),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let a = &r.panel.journal.state().alerts[&ObjectId::new("a1").unwrap()];
        assert_eq!(a.acked.as_ref().unwrap().admin.as_str(), "oper");
        let owner = token(&r, "owner");
        let (s, v) = call(
            &r,
            "POST",
            ACK,
            "/api/v1/ops/alerts/a1/ack",
            Some(&owner),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
        assert!(v.to_string().contains("oper"));
    }

    #[tokio::test]
    async fn deliveries_are_listed_newest_first_and_filtered() {
        let r = rig();
        let t = token(&r, "viewer");
        let (s, v) = call(&r, "GET", DELIVERIES, DELIVERIES, Some(&t), None).await;
        assert_eq!(s, StatusCode::OK);
        let rows = v.as_array().unwrap();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0]["event"], "test");
        assert_eq!(rows[0]["channel"], "hook");
        assert_eq!(rows[0]["ok"], false);
        assert_eq!(rows[0]["server"], "madrid-b-1");
        assert_eq!(rows[0]["cell"], "madrid");
        assert_eq!(rows[1]["event"], "drill_announce");
        assert_eq!(rows[1]["drill"], "d1");
        assert_eq!(rows[1]["key"], "drill d1");
        assert_eq!(rows[2]["event"], "escalation");
        assert_eq!(rows[2]["severity"], "critical");
        assert!(rows[0]["at_ms"].as_u64() >= rows[1]["at_ms"].as_u64());
        let (_, v) = call(
            &r,
            "GET",
            DELIVERIES,
            "/api/v1/ops/deliveries?channel=hook",
            Some(&t),
            None,
        )
        .await;
        assert_eq!(v.as_array().unwrap().len(), 3);
        let (_, v) = call(
            &r,
            "GET",
            DELIVERIES,
            "/api/v1/ops/deliveries?alert=a1",
            Some(&t),
            None,
        )
        .await;
        assert_eq!(v.as_array().unwrap().len(), 3);
        let (_, v) = call(
            &r,
            "GET",
            DELIVERIES,
            "/api/v1/ops/deliveries?alert=a1&channel=hook",
            Some(&t),
            None,
        )
        .await;
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(v[0]["ok"], false);
        let (_, v) = call(
            &r,
            "GET",
            DELIVERIES,
            "/api/v1/ops/deliveries?limit=2",
            Some(&t),
            None,
        )
        .await;
        assert_eq!(v.as_array().unwrap().len(), 2);
    }
}
