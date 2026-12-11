use axum::body::Body;
use axum::http::{Request, StatusCode};
use celliary_cell::Demand;
use celliary_core::action::Draft;
use celliary_core::crypto::KeyPair;
use celliary_core::fixture::Fixture;
use celliary_core::hlc::{HlcClock, ManualTime};
use celliary_core::*;
use celliary_journal::{Identity, Journal, JournalConfig, Store};
use celliary_panel::{Panel, router};
use celliary_trust::{KdfParams, Totp, TotpSecret, hash_password_with, seal_totp_with};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use tower::ServiceExt;

const KDF: KdfParams = KdfParams::argon2id(256, 1, 1);

struct Rig {
    app: axum::Router,
    time: ManualTime,
    journal: Arc<Journal>,
    owner_key: KeyPair,
    totp: Totp,
}

fn rig() -> Rig {
    let mut f = Fixture::new("acme");
    let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
    f.standard_cell("frankfurt", "eu", "Frankfurt", 50.1, 8.7);
    let owner_key = KeyPair::generate();
    let owner = AdminId::new("owner").unwrap();
    let secret = TotpSecret::generate();
    let sealed = seal_totp_with("correct horse", &secret, &owner, &KDF).unwrap();
    let totp = Totp::new(TotpSecret::from_bytes(secret.expose()));
    f.write(
        &mad[0],
        Author::Admin(owner.clone()),
        Action::AdminCredentials {
            admin: owner,
            public_key: Some(owner_key.public_b64()),
            password_phc: Some(hash_password_with("correct horse", &KDF).unwrap()),
            totp_sealed: Some(sealed),
        },
    );
    f.write(
        &mad[0],
        Author::Admin(AdminId::new("owner").unwrap()),
        Action::LevelCreate {
            level: LevelId::new("prod").unwrap(),
            name: "Production".into(),
            kind: LevelKind::Production,
            priority: 10,
            servers: None,
            domain_prefix: None,
            resource_share: 100,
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
    let mut reports = BTreeMap::new();
    for s in &mad {
        reports.insert(
            s.clone(),
            ServerReport::empty(s.clone(), CellId::new("madrid").unwrap(), time.now_ms()),
        );
    }
    let t = time.clone();
    let demands = Arc::new(|_: &CombState| {
        vec![Demand {
            level: LevelId::new("prod").unwrap(),
            app: AppId::new("shop").unwrap(),
            component: "web".into(),
            cells: vec![CellId::new("madrid").unwrap()],
            extra_cells: vec![],
            min: 2,
            max: 4,
            cpu: 1.0,
            memory_mb: 512,
            public: true,
            cpu_above: Some(0.7),
        }]
    });
    let panel = Panel::new(
        journal.clone(),
        f.keys[&mad[0]].clone(),
        Arc::new(parking_lot::RwLock::new(reports)),
        demands,
        Arc::new(move || t.now_ms()),
    );
    Rig {
        app: router(panel),
        time,
        journal,
        owner_key,
        totp,
    }
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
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
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

async fn sign_in(r: &Rig) -> String {
    let code = r.totp.code_at(r.time.now_ms() / 1000);
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/login",
        None,
        Some(json!({ "admin": "owner", "password": "correct horse", "otp": code })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn password_and_code_sign_in_then_the_map_loads() {
    let r = rig();
    let (s, _) = call(&r.app, "GET", "/api/v1/overview", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/login",
        None,
        Some(json!({ "admin": "owner", "password": "correct horse" })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"], "otp_required");
    let (s, _) = call(
        &r.app,
        "POST",
        "/api/v1/login",
        None,
        Some(json!({ "admin": "owner", "password": "wrong" })),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let token = sign_in(&r).await;
    let (s, v) = call(&r.app, "GET", "/api/v1/overview", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["cells"].as_array().unwrap().len(), 2);
    assert_eq!(v["split"]["split"], true);
    let madrid = v["cells"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "madrid")
        .unwrap();
    assert_eq!(madrid["live"], true);
    let (s, v) = call(&r.app, "GET", "/api/v1/state", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["admins"]["owner"]["password_phc"], "set");
    let (s, v) = call(
        &r.app,
        "GET",
        "/api/v1/journal?kind=admin_credentials",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let action = &v["entries"][0]["entry"]["action"];
    assert_eq!(action["password_phc"], "set");
    assert_eq!(action["totp_sealed"], "set");
    assert!(!v.to_string().contains("argon2"));
    let (s, v) = call(&r.app, "GET", "/api/v1/cells/madrid", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["servers"].as_array().unwrap().len(), 6);
    let (s, _) = call(&r.app, "GET", "/api/v1/cells/nowhere", Some(&token), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, v) = call(
        &r.app,
        "GET",
        "/api/v1/placement?cell=madrid",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["assignments"].as_array().unwrap().len(), 2);
    let (s, _) = call(&r.app, "POST", "/api/v1/logout", Some(&token), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = call(&r.app, "GET", "/api/v1/me", Some(&token), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn key_challenge_signs_in() {
    let r = rig();
    let (_, c) = call(
        &r.app,
        "POST",
        "/api/v1/login/challenge",
        None,
        Some(json!({ "admin": "owner" })),
    )
    .await;
    let sig = r
        .owner_key
        .sign_b64(c["message"].as_str().unwrap().as_bytes());
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/login/key",
        None,
        Some(json!({ "admin": "owner", "nonce": c["nonce"], "signature": sig })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, _) = call(
        &r.app,
        "POST",
        "/api/v1/login/key",
        None,
        Some(json!({ "admin": "owner", "nonce": c["nonce"], "signature": sig })),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn actions_show_consequences_then_land_in_the_journal() {
    let r = rig();
    let token = sign_in(&r).await;
    let (_, v) = call(
        &r.app,
        "GET",
        "/api/v1/placement?cell=madrid",
        Some(&token),
        None,
    )
    .await;
    let busy = v["assignments"][0]["server"].as_str().unwrap().to_string();
    let action = json!({ "type": "server_quarantine", "server": busy, "reason": "disk" });
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/actions/preview",
        Some(&token),
        Some(json!({ "action": action })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["allowed"], true, "{v}");
    assert!(
        v["consequences"][0]
            .as_str()
            .unwrap()
            .contains("moves from"),
        "{v}"
    );
    assert_eq!(v["undo"]["type"], "server_release");
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/actions",
        Some(&token),
        Some(json!({ "action": action })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert!(r.journal.with_state(|st| matches!(
        st.servers[&ServerId::new(busy.clone()).unwrap()].state,
        ServerState::Quarantined { .. }
    )));
    let claim = json!({ "type": "name_claim", "name": "alice", "unit": "u1", "cell": "madrid" });
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/actions",
        Some(&token),
        Some(json!({ "action": claim })),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(v["details"]["unreachable"][0], "frankfurt");
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/actions",
        Some(&token),
        Some(json!({ "action": claim, "split_confirmed": true })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let cell = json!({ "type": "cell_create", "cell": "paris", "name": "Paris", "zone": "eu", "city": "Paris", "geo": { "lat": 48.8, "lon": 2.3 }, "guardians": [], "s3": { "kind": "bundled" } });
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/actions",
        Some(&token),
        Some(json!({ "action": cell })),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let (s, v) = call(&r.app, "GET", "/api/v1/journal?limit=2", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["entries"][0]["entry"]["action"]["type"], "name_claim");
    let next = v["next"].as_str().unwrap().to_string();
    let (s, v) = call(
        &r.app,
        "GET",
        &format!("/api/v1/journal?limit=2&before={next}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["entries"][0]["entry"]["action"]["type"], "level_create");
    let (s, _) = call(&r.app, "GET", "/api/v1/apm/services", Some(&token), None).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    let _ = Draft::new(Action::Note {
        text: String::new(),
    });
}

#[tokio::test]
async fn health_and_spec_are_public() {
    let r = rig();
    let (s, v) = call(&r.app, "GET", "/api/v1/health", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["server"], "madrid-a-1");
    let (s, v) = call(&r.app, "GET", "/api/v1/openapi.json", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["openapi"], "3.1.0");
}
