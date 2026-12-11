mod support;

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse;
use celliary_core::*;
use celliary_duty::Duty;
use celliary_ops::AlertsConfig;
use celliary_ops::alerts::AlertsDuty;
use celliary_ops::message::Message;
use celliary_ops::sink::{RealSink, Secret, Sink, sign_webhook};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use support::*;

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

impl Seen {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    fn form(&self) -> BTreeMap<String, String> {
        url_form(&self.body)
    }
}

fn url_form(body: &str) -> BTreeMap<String, String> {
    body.split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect()
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let h = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(h, 16).unwrap());
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

struct Mock {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    async fn start() -> Self {
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let seen = s2.clone();
                async move {
                    let path = uri.path().to_string();
                    seen.lock().push(Seen {
                        method: method.to_string(),
                        path: path.clone(),
                        headers: headers
                            .iter()
                            .map(|(k, v)| {
                                (k.as_str().to_string(), v.to_str().unwrap_or("").to_string())
                            })
                            .collect(),
                        body: String::from_utf8_lossy(&body).into_owned(),
                    });
                    respond(&path)
                }
            },
        );
        let listener = bind().await;
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Mock { base, seen }
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock())
    }
}

async fn bind() -> tokio::net::TcpListener {
    for port in 22100..22200 {
        if let Ok(l) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            return l;
        }
    }
    panic!("no free port in 22100-22199");
}

fn respond(path: &str) -> axum::response::Response {
    if path.ends_with("/sendMessage") {
        if path.contains("/botBAD") {
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(json!({"ok": false, "error_code": 401, "description": "Unauthorized"})),
            )
                .into_response();
        }
        return axum::Json(json!({"ok": true, "result": {"message_id": 42}})).into_response();
    }
    if path.ends_with("/Messages.json") {
        return (
            StatusCode::CREATED,
            axum::Json(json!({"sid": "SM0001", "status": "queued"})),
        )
            .into_response();
    }
    if path.ends_with("/Calls.json") {
        return (
            StatusCode::CREATED,
            axum::Json(json!({"sid": "CA0001", "status": "queued"})),
        )
            .into_response();
    }
    if path.starts_with("/fail") {
        return (StatusCode::BAD_GATEWAY, "upstream down").into_response();
    }
    if path.starts_with("/bot") {
        return (StatusCode::ACCEPTED, axum::Json(json!({"queued": true}))).into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

fn test_value(prefix: &str) -> String {
    format!(
        "{prefix}{}",
        celliary_core::crypto::KeyPair::generate()
            .public_b64()
            .replace(['-', '_', '='], "")
    )
}

fn channel(name: &str, kind: ChannelKind, target: &str, min: Severity) -> AlertChannel {
    AlertChannel {
        id: ObjectId::new(name).unwrap(),
        kind,
        name: name.into(),
        target: target.into(),
        secret_ref: None,
        min_severity: min,
        enabled: true,
    }
}

fn message() -> Message {
    let f = Mesh::fixture(&["ams"]);
    let state = f.state();
    let alert = Alert {
        id: ObjectId::new("a1").unwrap(),
        cell: Some(CellId::new("ams").unwrap()),
        severity: Severity::Critical,
        key: "ams/disk".into(),
        text: "disk <93%> full & rising".into(),
        raised: Hlc::new(f.clock_ms, 0),
        resolved: None,
        server: Some(ServerId::new("ams-a-1").unwrap()),
        acked: None,
        deliveries: Vec::new(),
    };
    Message::alert(&state, &alert, f.clock_ms)
}

fn cfg(mock: &Mock) -> AlertsConfig {
    AlertsConfig {
        telegram_api: mock.base.clone(),
        twilio_api: mock.base.clone(),
        timeout_ms: 5_000,
        ..AlertsConfig::default()
    }
}

#[tokio::test]
async fn each_kind_speaks_its_api() {
    let mock = Mock::start().await;
    let sink = RealSink::new(cfg(&mock)).unwrap();
    let msg = message();

    let token = test_value("7000000:");
    let tg = channel("tg", ChannelKind::Telegram, "-100123", Severity::Info);
    let r = sink
        .send(
            &tg,
            &Secret::from([("token".into(), token.clone())]),
            None,
            &msg,
        )
        .await;
    assert_eq!(r.unwrap(), "message 42");
    let s = mock.take().pop().unwrap();
    assert_eq!(s.method, "POST");
    assert_eq!(s.path, format!("/bot{token}/sendMessage"));
    assert_eq!(s.json()["chat_id"], "-100123");
    assert_eq!(s.json()["text"], msg.text);

    let r = sink
        .send(
            &tg,
            &Secret::from([("token".into(), "BAD".into())]),
            None,
            &msg,
        )
        .await;
    let e = r.unwrap_err();
    assert!(e.contains("401") && e.contains("Unauthorized"), "{e}");
    mock.take();

    let sid = test_value("AC");
    let auth = test_value("");
    let twilio = Secret::from([
        ("account_sid".into(), sid.clone()),
        ("auth_token".into(), auth.clone()),
        ("from".into(), "+15550000".into()),
    ]);
    let sms = channel("sms", ChannelKind::Sms, "+15550111", Severity::Info);
    assert_eq!(
        sink.send(&sms, &twilio, None, &msg).await.unwrap(),
        "sms SM0001"
    );
    let s = mock.take().pop().unwrap();
    assert_eq!(s.path, format!("/2010-04-01/Accounts/{sid}/Messages.json"));
    let basic = celliary_core::crypto::encode(format!("{sid}:{auth}").as_bytes());
    let header = s.headers["authorization"].clone();
    assert!(header.starts_with("Basic "));
    let given = header.trim_start_matches("Basic ");
    let decoded = base64_std_decode(given);
    assert_eq!(decoded, format!("{sid}:{auth}"), "{basic}");
    let form = s.form();
    assert_eq!(form["To"], "+15550111");
    assert_eq!(form["From"], "+15550000");
    assert_eq!(form["Body"], msg.text);

    let call = channel("call", ChannelKind::Call, "", Severity::Critical);
    assert_eq!(
        sink.send(&call, &twilio, Some("+15550199"), &msg)
            .await
            .unwrap(),
        "call CA0001"
    );
    let s = mock.take().pop().unwrap();
    assert!(s.path.ends_with("/Calls.json"));
    let form = s.form();
    assert_eq!(form["To"], "+15550199");
    assert!(form["Twiml"].starts_with("<Response><Say>"));
    assert!(form["Twiml"].contains("disk &lt;93%&gt; full &amp; rising"));

    let key = test_value("whsec");
    let hook = channel(
        "hook",
        ChannelKind::Webhook,
        &format!("{}/hook/celliary", mock.base),
        Severity::Info,
    );
    let r = sink
        .send(
            &hook,
            &Secret::from([("signing_key".into(), key.clone())]),
            None,
            &msg,
        )
        .await;
    assert_eq!(r.unwrap(), "HTTP 204");
    let s = mock.take().pop().unwrap();
    assert_eq!(s.path, "/hook/celliary");
    assert_eq!(s.headers["idempotency-key"], "a1:hook:alert");
    let sig = &s.headers["x-celliary-signature"];
    let ts: u64 = sig
        .strip_prefix("t=")
        .and_then(|r| r.split(',').next())
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(sig, &sign_webhook(&key, ts, s.body.as_bytes()));
    assert_eq!(s.json()["event"], "alert");
    assert_eq!(s.json()["severity"], "critical");
    assert!(!s.headers.contains_key("authorization"));

    let bot_token = test_value("bot");
    let bot = channel(
        "bot",
        ChannelKind::Messenger,
        &format!("{}/bot/v1/notify", mock.base),
        Severity::Info,
    );
    let r = sink
        .send(
            &bot,
            &Secret::from([
                ("token".into(), bot_token.clone()),
                ("chat".into(), "ops-room".into()),
            ]),
            None,
            &msg,
        )
        .await;
    assert_eq!(r.unwrap(), "HTTP 202");
    let s = mock.take().pop().unwrap();
    assert_eq!(s.headers["authorization"], format!("Bearer {bot_token}"));
    assert_eq!(s.headers["idempotency-key"], "a1:bot:alert");
    let j = s.json();
    assert_eq!(j["chat"], "ops-room");
    assert_eq!(j["id"], "a1");
    assert_eq!(j["cell"], "ams");
    assert_eq!(j["server"], "ams-a-1");
    assert_eq!(j["subject"], msg.subject);

    let fail = channel(
        "fail",
        ChannelKind::Webhook,
        &format!("{}/fail", mock.base),
        Severity::Info,
    );
    let e = sink
        .send(&fail, &Secret::new(), None, &msg)
        .await
        .unwrap_err();
    assert_eq!(e, "HTTP 502: upstream down");

    let plain = channel(
        "plain",
        ChannelKind::Webhook,
        "http://hooks.example.net/x",
        Severity::Info,
    );
    assert!(sink.send(&plain, &Secret::new(), None, &msg).await.is_err());
    let gone = AlertsConfig {
        telegram_api: "http://127.0.0.1:1".into(),
        ..cfg(&mock)
    };
    let e = RealSink::new(gone)
        .unwrap()
        .send(
            &tg,
            &Secret::from([("token".into(), token.clone())]),
            None,
            &msg,
        )
        .await
        .unwrap_err();
    assert!(!e.contains(&token), "{e}");
}

fn base64_std_decode(s: &str) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = Vec::new();
    for c in s.bytes().filter(|c| *c != b'=') {
        let v = T.iter().position(|x| *x == c).unwrap() as u32;
        bits = (bits << 6) | v;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn the_duty_delivers_through_real_apis_retries_and_escalates() {
    let mock = Mock::start().await;
    let acfg = AlertsConfig {
        retry_ms: 60_000,
        ..cfg(&mock)
    };
    let c2 = acfg.clone();
    let mesh = Mesh::new(Mesh::fixture(&["ams"]), false, move |_| {
        vec![Arc::new(AlertsDuty::new(c2.clone())) as Arc<dyn Duty>]
    });
    let tg_token = test_value("7000000:");
    let sid = test_value("AC");
    let auth = test_value("");
    let channels = [
        (
            channel("tg", ChannelKind::Telegram, "-100123", Severity::Critical),
            json!({ "token": tg_token }),
        ),
        (
            channel(
                "hook",
                ChannelKind::Webhook,
                &format!("{}/fail/hook", mock.base),
                Severity::Warning,
            ),
            json!({}),
        ),
        (
            channel("call", ChannelKind::Call, "", Severity::Critical),
            json!({ "account_sid": sid, "auth_token": auth, "from": "+15550000" }),
        ),
    ];
    let duty = mesh.duty("ams-a-1", "ops-alerts");
    let node = mesh.node("ams-a-1");
    for (ch, fields) in channels {
        mesh.write_admin(Action::AlertChannelSet {
            channel: ch.clone(),
        });
        if fields.as_object().unwrap().is_empty() {
            continue;
        }
        let r = duty
            .local(
                node.as_ref(),
                "secret_set",
                json!({ "channel": ch.id, "version": "v1", "fields": fields }),
            )
            .await
            .unwrap();
        let mut ch = ch;
        ch.secret_ref = Some(r["secret_ref"].as_str().unwrap().to_string());
        mesh.write_admin(Action::AlertChannelSet { channel: ch });
    }
    let now = mesh.now();
    mesh.write_admin(Action::OnDutySet {
        shifts: vec![DutyShift {
            admin: owner(),
            phone: Some("+15550100".into()),
            from_ms: now - 1,
            to_ms: now + 86_400_000,
        }],
    });
    let test = duty
        .local(node.as_ref(), "test", json!({ "channel": "tg" }))
        .await
        .unwrap();
    assert_eq!(test["ok"], true, "{test}");
    assert!(
        mock.take()[0].json()["text"]
            .as_str()
            .unwrap()
            .contains("Test message")
    );

    mesh.controller_write(
        "ams-a-1",
        Action::AlertRaise {
            alert: ObjectId::new("c1").unwrap(),
            cell: Some(CellId::new("ams").unwrap()),
            severity: Severity::Critical,
            key: "ams/disk".into(),
            text: "disk full".into(),
            server: None,
        },
    );
    mesh.run(1, 5_000).await;
    let seen = mock.take();
    assert_eq!(seen.len(), 2, "{seen:?}");
    let a = mesh.state().alerts[&ObjectId::new("c1").unwrap()].clone();
    let mut d: Vec<(String, bool, String)> = a
        .deliveries
        .iter()
        .map(|d| (d.channel.to_string(), d.ok, d.detail.clone()))
        .collect();
    d.sort();
    assert_eq!(
        d,
        [
            (
                "hook".to_string(),
                false,
                "alert: HTTP 502: upstream down".to_string()
            ),
            ("tg".to_string(), true, "alert: message 42".to_string()),
        ]
    );
    mesh.run(2, 5_000).await;
    assert!(mock.take().is_empty(), "retried before retry_ms");
    for _ in 0..4 {
        mesh.time.advance(acfg.retry_ms);
        mesh.run(1, 5_000).await;
    }
    let seen = mock.take();
    assert_eq!(seen.len(), 2, "two more webhook attempts, then it gives up");
    assert!(seen.iter().all(|s| s.path == "/fail/hook"));

    mesh.time.advance(acfg.escalate_after_ms);
    mesh.run(2, 5_000).await;
    let seen = mock.take();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(
        seen[0]
            .path
            .ends_with(&format!("/Accounts/{sid}/Calls.json"))
    );
    assert_eq!(seen[0].form()["To"], "+15550100");
    let a = mesh.state().alerts[&ObjectId::new("c1").unwrap()].clone();
    assert!(
        a.deliveries
            .iter()
            .any(|d| d.ok && d.detail == "escalation to owner: call CA0001")
    );

    let journal = serde_json::to_string(&node.journal.store().load_entries().unwrap()).unwrap();
    for secret in [&tg_token, &sid, &auth] {
        assert!(!journal.contains(secret.as_str()));
    }
}
