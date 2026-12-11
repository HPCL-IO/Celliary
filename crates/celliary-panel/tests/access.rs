use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use celliary_core::crypto::KeyPair;
use celliary_core::fixture::Fixture;
use celliary_core::hlc::{HlcClock, ManualTime};
use celliary_core::*;
use celliary_journal::{Identity, Journal, JournalConfig, Store, SyncResponse};
use celliary_panel::auth::{PasskeySettings, StoredPasskey, user_handle};
use celliary_panel::views::{Change, cell_pairs};
use celliary_panel::{Panel, RemoteLive, router};
use celliary_trust::{KdfParams, hash_password_with};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tower::ServiceExt;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_authenticator_rs::prelude::{
    CreationChallengeResponse, RequestChallengeResponse, Url,
};
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_authenticator_rs::softtoken::{self, SoftToken};
use webauthn_rs::prelude::AttestationCaListBuilder;

const KDF: KdfParams = KdfParams::argon2id(256, 1, 1);
const ORIGIN: &str = "http://localhost:7400";

struct FrankfurtReports(BTreeMap<ServerId, ServerReport>);

#[async_trait]
impl RemoteLive for FrankfurtReports {
    async fn reports_of(&self, cell: &CellId) -> Option<BTreeMap<ServerId, ServerReport>> {
        (cell.as_str() == "frankfurt").then(|| self.0.clone())
    }
}

struct Rig {
    app: axum::Router,
    time: ManualTime,
    journal: Arc<Journal>,
    ann_key: KeyPair,
    bob_key: KeyPair,
    fra: Vec<ServerId>,
}

fn admin(f: &mut Fixture, id: &str, key: &KeyPair, adapters: &[AdapterKind]) {
    f.root_write(Action::AdminGrant {
        admin: AdminId::new(id).unwrap(),
        name: id.to_uppercase(),
        role: AdminRole::Admin,
        scope: Scope::Comb,
        public_key: Some(key.public_b64()),
        adapters: adapters.iter().copied().collect(),
    });
}

fn rig(settings: PasskeySettings) -> Rig {
    rig_with(settings, None)
}

fn rig_with(settings: PasskeySettings, ui: Option<std::path::PathBuf>) -> Rig {
    let mut f = Fixture::new("acme");
    let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
    let fra = f.standard_cell("frankfurt", "eu", "Frankfurt", 50.1, 8.7);
    let ann_key = KeyPair::generate();
    let bob_key = KeyPair::generate();
    admin(
        &mut f,
        "ann",
        &ann_key,
        &[
            AdapterKind::KeyFile,
            AdapterKind::Passkey,
            AdapterKind::HardwareKey,
        ],
    );
    admin(&mut f, "bob", &bob_key, &[AdapterKind::KeyFile]);
    let owner = AdminId::new("owner").unwrap();
    f.write(
        &mad[1],
        Author::Admin(owner.clone()),
        Action::AdminCredentials {
            admin: owner,
            public_key: None,
            password_phc: Some(hash_password_with("correct horse", &KDF).unwrap()),
            totp_sealed: None,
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
    let madrid = CellId::new("madrid").unwrap();
    let frankfurt = CellId::new("frankfurt").unwrap();
    let mut reports = BTreeMap::new();
    for (i, s) in mad.iter().enumerate() {
        let mut r = ServerReport::empty(s.clone(), madrid.clone(), time.now_ms());
        r.cell_rtt_ms.insert(frankfurt.clone(), 20.0 + i as f64);
        reports.insert(s.clone(), r);
    }
    let mut remote = BTreeMap::new();
    for s in &fra {
        let mut r = ServerReport::empty(s.clone(), frankfurt.clone(), time.now_ms());
        r.cell_rtt_ms.insert(madrid.clone(), 30.0);
        remote.insert(s.clone(), r);
    }
    let t = time.clone();
    let mut panel = Panel::new(
        journal.clone(),
        f.keys[&mad[0]].clone(),
        Arc::new(parking_lot::RwLock::new(reports)),
        Arc::new(|_: &CombState| Vec::new()),
        Arc::new(move || t.now_ms()),
    );
    panel.passkeys = settings;
    panel.ui_dir = ui;
    panel.remote = Some(Arc::new(FrankfurtReports(remote)));
    Rig {
        app: router(panel),
        time,
        journal,
        ann_key,
        bob_key,
        fra,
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

async fn key_sign_in(r: &Rig, admin: &str, key: &KeyPair) -> String {
    let (s, c) = call(
        &r.app,
        "POST",
        "/api/v1/login/challenge",
        None,
        Some(json!({ "admin": admin })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let sig = key.sign_b64(c["message"].as_str().unwrap().as_bytes());
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/login/key",
        None,
        Some(json!({ "admin": admin, "nonce": c["nonce"], "signature": sig })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v["token"].as_str().unwrap().to_string()
}

async fn register(
    r: &Rig,
    token: &str,
    device: &mut impl WebauthnAuthenticator,
    origin: &str,
    kind: &str,
    label: &str,
) -> (StatusCode, Value) {
    let (s, offer) = call(
        &r.app,
        "POST",
        "/api/v1/passkeys/register/start",
        Some(token),
        Some(json!({ "kind": kind, "label": label })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{offer}");
    let options: CreationChallengeResponse =
        serde_json::from_value(offer["options"].clone()).unwrap();
    let cred = device
        .do_registration(Url::parse(origin).unwrap(), options)
        .unwrap();
    call(
        &r.app,
        "POST",
        "/api/v1/passkeys/register/finish",
        Some(token),
        Some(json!({ "ticket": offer["ticket"], "credential": cred })),
    )
    .await
}

async fn passkey_assertion(
    r: &Rig,
    admin: &str,
    device: &mut impl WebauthnAuthenticator,
) -> (String, Value) {
    let (s, offer) = call(
        &r.app,
        "POST",
        "/api/v1/login/passkey/start",
        None,
        Some(json!({ "admin": admin })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{offer}");
    let options: RequestChallengeResponse =
        serde_json::from_value(offer["options"].clone()).unwrap();
    let cred = device
        .do_authentication(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    (
        offer["ticket"].as_str().unwrap().to_string(),
        serde_json::to_value(cred).unwrap(),
    )
}

async fn discoverable_assertion(
    r: &Rig,
    device: &mut impl WebauthnAuthenticator,
    credential: &str,
    handle_of: Option<&str>,
) -> (String, Value) {
    let (s, offer) = call(
        &r.app,
        "POST",
        "/api/v1/login/passkey/start",
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{offer}");
    let mut options = offer["options"].clone();
    assert!(
        options["publicKey"]["allowCredentials"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "{options}"
    );
    assert!(options.get("mediation").is_none(), "{options}");
    options["publicKey"]["allowCredentials"] = json!([{ "type": "public-key", "id": credential }]);
    let options: RequestChallengeResponse = serde_json::from_value(options).unwrap();
    let cred = device
        .do_authentication(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    let mut v = serde_json::to_value(cred).unwrap();
    v["response"]["userHandle"] = match handle_of {
        Some(a) => json!(URL_SAFE_NO_PAD.encode(user_handle(&AdminId::new(a).unwrap()).as_bytes())),
        None => Value::Null,
    };
    (offer["ticket"].as_str().unwrap().to_string(), v)
}

async fn finish_login(r: &Rig, ticket: &str, credential: &Value) -> (StatusCode, Value) {
    call(
        &r.app,
        "POST",
        "/api/v1/login/passkey/finish",
        None,
        Some(json!({ "ticket": ticket, "credential": credential })),
    )
    .await
}

#[tokio::test]
async fn a_passkey_registers_signs_in_and_is_removed() {
    let r = rig(PasskeySettings::default());
    let (s, m) = call(&r.app, "GET", "/api/v1/login/methods", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(m["adapters"].as_array().unwrap().len(), 5);
    assert_eq!(m["passkeys"]["rp_id"], "localhost");

    let token = key_sign_in(&r, "ann", &r.ann_key).await;
    let mut device = SoftPasskey::new(true);
    let (s, added) = register(&r, &token, &mut device, ORIGIN, "passkey", " Laptop\n").await;
    assert_eq!(s, StatusCode::CREATED, "{added}");
    assert_eq!(added["passkey"]["label"], "Laptop");
    assert_eq!(added["passkey"]["kind"], "passkey");
    assert_eq!(added["passkey"]["usable"], true);
    let credential = added["passkey"]["credential"].as_str().unwrap().to_string();

    let stored = r
        .journal
        .with_state(|s| s.admins[&AdminId::new("ann").unwrap()].passkeys[&credential].clone());
    let parsed = StoredPasskey::of(&stored).unwrap();
    assert_eq!(parsed.rp_id, "localhost");
    assert!(!parsed.backup_eligible());
    let text = stored.passkey.to_string();
    assert!(text.contains("\"cred_id\"") && text.contains("\"counter\""));
    let mut synced = stored.passkey.clone();
    synced["webauthn"]["cred"]["backup_eligible"] = json!(true);
    let synced: StoredPasskey = serde_json::from_value(synced).unwrap();
    assert!(synced.backup_eligible());

    let (s, list) = call(
        &r.app,
        "GET",
        "/api/v1/admins/ann/passkeys",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list["passkeys"].as_array().unwrap().len(), 1);
    assert_eq!(list["passkeys"][0]["credential"], credential.as_str());

    let (s, state) = call(&r.app, "GET", "/api/v1/state", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        state["admins"]["ann"]["passkeys"][&credential]["passkey"],
        Value::Null
    );

    let (ticket, assertion) = passkey_assertion(&r, "ann", &mut device).await;
    let (s, v) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let session = v["token"].as_str().unwrap().to_string();
    let (s, me) = call(&r.app, "GET", "/api/v1/me", Some(&session), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(me["admin"]["id"], "ann");
    let (s, _) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    let (ticket, assertion) = passkey_assertion(&r, "ann", &mut device).await;
    let (s, _) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::OK);
    let (ticket, _) = passkey_assertion(&r, "ann", &mut device).await;
    let (s, _) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "a replayed assertion");

    let (ticket, mut forged) = passkey_assertion(&r, "ann", &mut device).await;
    forged["response"]["signature"] = json!("AAAA");
    let (s, _) = finish_login(&r, &ticket, &forged).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/login/passkey/start",
        None,
        Some(json!({ "admin": "nobody" })),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{v}");

    let (s, v) = call(
        &r.app,
        "DELETE",
        &format!("/api/v1/admins/ann/passkeys/{credential}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, list) = call(
        &r.app,
        "GET",
        "/api/v1/admins/ann/passkeys",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(list["passkeys"].as_array().unwrap().is_empty());
    let (s, _) = call(
        &r.app,
        "DELETE",
        &format!("/api/v1/admins/ann/passkeys/{credential}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(
        &r.app,
        "POST",
        "/api/v1/login/passkey/start",
        None,
        Some(json!({ "admin": "ann" })),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_passkey_signs_in_without_the_admin_id() {
    let r = rig(PasskeySettings::default());
    let token = key_sign_in(&r, "ann", &r.ann_key).await;
    let (s, offer) = call(
        &r.app,
        "POST",
        "/api/v1/passkeys/register/start",
        Some(&token),
        Some(json!({ "kind": "passkey" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let selection = &offer["options"]["publicKey"]["authenticatorSelection"];
    assert_eq!(selection["residentKey"], "preferred", "{selection}");
    assert_eq!(selection["requireResidentKey"], false);
    let mut device = SoftPasskey::new(true);
    let (s, added) = register(&r, &token, &mut device, ORIGIN, "passkey", "Phone").await;
    assert_eq!(s, StatusCode::CREATED, "{added}");
    let credential = added["passkey"]["credential"].as_str().unwrap().to_string();

    let (ticket, assertion) =
        discoverable_assertion(&r, &mut device, &credential, Some("ann")).await;
    let (s, v) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, me) = call(
        &r.app,
        "GET",
        "/api/v1/me",
        Some(v["token"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(me["admin"]["id"], "ann");
    let (s, _) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(
        s,
        StatusCode::UNAUTHORIZED,
        "a finished sign-in cannot be reused"
    );

    let (ticket, assertion) =
        discoverable_assertion(&r, &mut device, &credential, Some("bob")).await;
    let (s, _) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "the key is not bob's");
    let (ticket, assertion) = discoverable_assertion(&r, &mut device, &credential, None).await;
    let (s, _) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "no user handle");
    let (ticket, mut forged) =
        discoverable_assertion(&r, &mut device, &credential, Some("ann")).await;
    forged["response"]["signature"] = json!("AAAA");
    let (s, _) = finish_login(&r, &ticket, &forged).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (ticket, assertion) =
        discoverable_assertion(&r, &mut device, &credential, Some("ann")).await;
    let (s, v) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::OK, "{v}");

    let setting = json!({ "type": "setting_set", "key": "login.adapters", "value": ["key_file"] });
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/actions",
        Some(&token),
        Some(json!({ "action": setting, "split_confirmed": true })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/login/passkey/start",
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
}

#[tokio::test]
async fn hardware_keys_prove_their_maker_when_attestation_certificates_are_set() {
    let (mut hardware, ca) = SoftToken::new(true).unwrap();
    let mut builder = AttestationCaListBuilder::new();
    builder
        .insert_device_x509(
            ca,
            softtoken::AAGUID,
            "soft token".into(),
            Default::default(),
        )
        .unwrap();
    let list = serde_json::to_value(builder.build()).unwrap();
    let der = list
        .as_object()
        .and_then(|o| o.values().find_map(|v| v.as_object()))
        .and_then(|cas| cas.values().next())
        .and_then(|ca| ca["ca"].as_str())
        .map(|b| URL_SAFE_NO_PAD.decode(b).unwrap())
        .unwrap_or_else(|| panic!("{list}"));
    let dir = std::env::temp_dir().join(format!("celliary-attestation-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("makers.pem");
    std::fs::write(
        &file,
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(&der)
        ),
    )
    .unwrap();
    let r = rig(PasskeySettings {
        attestation_ca: vec![file.to_string_lossy().to_string()],
        ..PasskeySettings::default()
    });
    let token = key_sign_in(&r, "ann", &r.ann_key).await;
    let (s, offer) = call(
        &r.app,
        "POST",
        "/api/v1/passkeys/register/start",
        Some(&token),
        Some(json!({ "kind": "hardware_key" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(offer["options"]["publicKey"]["attestation"], "direct");

    let (s, added) = register(&r, &token, &mut hardware, ORIGIN, "hardware_key", "Token").await;
    assert_eq!(s, StatusCode::CREATED, "{added}");
    assert_eq!(added["passkey"]["attested"], true);
    let mut unknown = SoftPasskey::new(true);
    let (s, v) = register(&r, &token, &mut unknown, ORIGIN, "hardware_key", "Unknown").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(v["error"], "passkey_rejected");
    let (s, v) = register(&r, &token, &mut unknown, ORIGIN, "passkey", "Laptop").await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["passkey"]["attested"], false);

    let (ticket, assertion) = passkey_assertion(&r, "ann", &mut hardware).await;
    let (s, v) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::OK, "{v}");

    std::fs::remove_dir_all(&dir).unwrap();
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/passkeys/register/start",
        Some(&token),
        Some(json!({ "kind": "hardware_key" })),
    )
    .await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{v}");
}

#[tokio::test]
async fn hardware_keys_and_grants_are_respected() {
    let r = rig(PasskeySettings::default());
    let token = key_sign_in(&r, "ann", &r.ann_key).await;
    let (s, offer) = call(
        &r.app,
        "POST",
        "/api/v1/passkeys/register/start",
        Some(&token),
        Some(json!({ "kind": "hardware_key" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        offer["options"]["publicKey"]["authenticatorSelection"]["authenticatorAttachment"],
        "cross-platform"
    );
    let mut key = SoftPasskey::new(true);
    let (s, added) = register(&r, &token, &mut key, ORIGIN, "hardware_key", "").await;
    assert_eq!(s, StatusCode::CREATED, "{added}");
    assert_eq!(added["passkey"]["kind"], "hardware_key");
    assert_eq!(added["passkey"]["label"], "Hardware key");
    let (s, ticket) = call(
        &r.app,
        "POST",
        "/api/v1/passkeys/register/start",
        Some(&token),
        Some(json!({ "kind": "key_file" })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{ticket}");

    let bob = key_sign_in(&r, "bob", &r.bob_key).await;
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/passkeys/register/start",
        Some(&bob),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(v["error"], "adapter_not_granted");

    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/passkeys/register/finish",
        Some(&bob),
        Some(json!({ "ticket": "nope", "credential": {} })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");

    let (ticket, assertion) = passkey_assertion(&r, "ann", &mut key).await;
    let setting = json!({ "type": "setting_set", "key": "login.adapters", "value": ["key_file"] });
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/actions",
        Some(&token),
        Some(json!({ "action": setting, "split_confirmed": true })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (s, v) = finish_login(&r, &ticket, &assertion).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/login/passkey/start",
        None,
        Some(json!({ "admin": "ann" })),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(v["error"], "adapter_not_allowed");
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/login",
        None,
        Some(json!({ "admin": "owner", "password": "correct horse" })),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (_, m) = call(&r.app, "GET", "/api/v1/login/methods", None, None).await;
    assert_eq!(m["adapters"], json!(["key_file"]));
    let (_, list) = call(
        &r.app,
        "GET",
        "/api/v1/admins/ann/passkeys",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(list["passkeys"][0]["usable"], false);
    key_sign_in(&r, "ann", &r.ann_key).await;
}

#[tokio::test]
async fn origins_outside_the_configuration_are_refused() {
    let r = rig(PasskeySettings {
        rp_id: "acme.test".into(),
        rp_name: "Acme".into(),
        origins: vec!["https://panel.acme.test:7400".into()],
        attestation_ca: Vec::new(),
    });
    let token = key_sign_in(&r, "ann", &r.ann_key).await;
    let mut device = SoftPasskey::new(true);
    let (s, v) = register(
        &r,
        &token,
        &mut device,
        "https://other.acme.test",
        "passkey",
        "x",
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let (s, v) = register(
        &r,
        &token,
        &mut device,
        "https://panel.acme.test:7400",
        "passkey",
        "x",
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (s, m) = call(&r.app, "GET", "/api/v1/login/methods", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        m["passkeys"]["origins"],
        json!(["https://panel.acme.test:7400"])
    );
}

#[tokio::test]
async fn latency_covers_every_pair_of_cells() {
    let r = rig(PasskeySettings::default());
    let token = key_sign_in(&r, "ann", &r.ann_key).await;
    let (s, v) = call(&r.app, "GET", "/api/v1/latency", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["missing"], json!(["frankfurt"]));
    r.journal
        .apply_response(
            SyncResponse {
                from: r.fra[0].clone(),
                cell: CellId::new("frankfurt").unwrap(),
                vv: Default::default(),
                entries: Vec::new(),
                more: false,
            },
            r.time.now_ms(),
        )
        .unwrap();
    let (s, v) = call(&r.app, "GET", "/api/v1/latency", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["missing"], json!([]));
    assert_eq!(v["cells"].as_array().unwrap().len(), 1);
    assert_eq!(v["cells"][0]["from"], "frankfurt");
    assert_eq!(v["cells"][0]["to"], "madrid");
    let mean_madrid = (20.0 + 21.0 + 22.0 + 23.0 + 24.0 + 25.0) / 6.0;
    let rtt = v["cells"][0]["rtt_ms"].as_f64().unwrap();
    assert!((rtt - (mean_madrid + 30.0) / 2.0).abs() < 1e-9, "{v}");
    assert_eq!(v["directed"].as_array().unwrap().len(), 2);
}

#[test]
fn cell_pairs_skip_stale_and_own_reports() {
    let a = CellId::new("a").unwrap();
    let b = CellId::new("b").unwrap();
    let c = CellId::new("c").unwrap();
    let report = |cell: &CellId, at: u64, to: &[(&CellId, f64)]| {
        let mut r = ServerReport::empty(
            ServerId::new(format!("{cell}-1")).unwrap(),
            cell.clone(),
            at,
        );
        for (t, v) in to {
            r.cell_rtt_ms.insert((*t).clone(), *v);
        }
        r
    };
    let by_cell = BTreeMap::from([
        (
            a.clone(),
            vec![report(&a, 1_000, &[(&b, 10.0), (&a, 1.0), (&c, f64::NAN)])],
        ),
        (
            b.clone(),
            vec![report(&b, 1_000, &[(&a, 14.0), (&c, 40.0)])],
        ),
        (c.clone(), vec![report(&c, 0, &[(&a, 99.0)])]),
    ]);
    let (pairs, directed) = cell_pairs(&by_cell, 1_500, 600);
    let names: BTreeSet<(String, String)> = pairs
        .iter()
        .map(|l| (l.from.clone(), l.to.clone()))
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([("a".into(), "b".into()), ("b".into(), "c".into())])
    );
    assert_eq!(pairs[0].rtt_ms, 12.0);
    assert_eq!(pairs[1].rtt_ms, 40.0);
    assert_eq!(directed.len(), 3);
}

async fn next_event(body: &mut axum::body::Body, name: &str) -> Value {
    let mut buf = String::new();
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(10), body.frame())
            .await
            .expect("an event in time")
            .expect("the stream goes on")
            .unwrap();
        if let Some(d) = frame.data_ref() {
            buf.push_str(&String::from_utf8_lossy(d));
        }
        while let Some(end) = buf.find("\n\n") {
            let block: String = buf.drain(..end + 2).collect();
            if block.lines().any(|l| l == format!("event: {name}"))
                && let Some(data) = block.lines().find_map(|l| l.strip_prefix("data: "))
            {
                return serde_json::from_str(data).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn events_say_what_changed() {
    let r = rig(PasskeySettings::default());
    let token = key_sign_in(&r, "ann", &r.ann_key).await;
    let req = Request::builder()
        .uri(format!("/api/v1/events?token={token}"))
        .body(Body::empty())
        .unwrap();
    let resp = r.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    let server = r.journal.with_state(|s| {
        s.cell_servers(&CellId::new("madrid").unwrap())
            .last()
            .unwrap()
            .id
            .clone()
    });
    let action = json!({ "type": "server_quarantine", "server": server, "reason": "disk" });
    let (s, v) = call(
        &r.app,
        "POST",
        "/api/v1/actions",
        Some(&token),
        Some(json!({ "action": action })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let change: Change = serde_json::from_value(next_event(&mut body, "version").await).unwrap();
    assert_eq!(change.kinds, vec!["server_quarantine".to_string()]);
    assert_eq!(change.keys, vec![format!("server/{server}/state")]);
    assert_eq!(change.servers, vec![server]);
    assert_eq!(change.entries, 1);
    assert!(!change.full);
}

#[tokio::test]
async fn alerts_carry_their_server_and_releases_their_steps() {
    let r = rig(PasskeySettings::default());
    let token = key_sign_in(&r, "ann", &r.ann_key).await;
    let madrid = CellId::new("madrid").unwrap();
    let server = r
        .journal
        .with_state(|s| s.cell_servers(&madrid).next().unwrap().id.clone());
    let raise = |action: Action| {
        r.journal
            .write(
                celliary_core::action::Draft::new(action),
                Author::Controller(madrid.clone()),
                r.time.now_ms(),
            )
            .unwrap();
        r.time.advance(1_000);
    };
    raise(Action::AlertRaise {
        alert: ObjectId::new("alert-1").unwrap(),
        cell: Some(madrid.clone()),
        severity: Severity::Warning,
        key: format!("madrid/server/{server}/disk"),
        text: "disk is filling".into(),
        server: None,
    });
    let (s, v) = call(
        &r.app,
        "GET",
        &format!("/api/v1/servers/{server}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["alerts"][0]["server"], server.as_str());
    let (_, v) = call(&r.app, "GET", "/api/v1/cells/madrid", Some(&token), None).await;
    assert_eq!(v["alerts"][0]["server"], server.as_str());
    let (_, v) = call(&r.app, "GET", "/api/v1/overview", Some(&token), None).await;
    assert_eq!(v["alerts"][0]["server"], server.as_str());

    let level = LevelId::new("prod").unwrap();
    let app = AppId::new("shop").unwrap();
    let release = ObjectId::new("rel-1").unwrap();
    let w = |a: Action| {
        r.journal
            .write(
                celliary_core::action::Draft::new(a),
                Author::Admin(AdminId::new("ann").unwrap()),
                r.time.now_ms(),
            )
            .unwrap();
    };
    w(Action::LevelCreate {
        level: level.clone(),
        name: "Production".into(),
        kind: LevelKind::Production,
        priority: 10,
        servers: None,
        domain_prefix: None,
        resource_share: 100,
    });
    w(Action::ReleaseStart {
        release: release.clone(),
        level: level.clone(),
        app: app.clone(),
        version: "1.1".into(),
        from_version: Some("1.0".into()),
    });
    r.time.advance(5_000);
    w(Action::ReleaseProgress {
        release: release.clone(),
        state: ReleaseState::Canary {
            server: server.clone(),
        },
    });
    r.time.advance(7_000);
    let (s, v) = call(
        &r.app,
        "GET",
        "/api/v1/releases?active=true",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v.as_array().unwrap().len(), 1, "{v}");
    let steps = v[0]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "{v}");
    assert_eq!(steps[0]["text"], "planned");
    assert!(steps[0]["took_ms"].as_u64().unwrap() >= 5_000);
    assert_eq!(steps[1]["text"], format!("canary on {server}"));
    assert!(steps[1]["took_ms"].as_u64().unwrap() >= 7_000);
    let (_, v) = call(
        &r.app,
        "GET",
        "/api/v1/releases?app=other",
        Some(&token),
        None,
    )
    .await;
    assert!(v.as_array().unwrap().is_empty());
}

#[test]
fn the_adapter_setting_cannot_lock_everyone_out() {
    use celliary_panel::auth::{ADAPTERS_SETTING, all_adapters, comb_adapters};
    let mut s = CombState::default();
    assert_eq!(comb_adapters(&s), all_adapters());
    s.settings.insert(ADAPTERS_SETTING.into(), json!([]));
    assert_eq!(comb_adapters(&s), all_adapters());
    s.settings.insert(
        ADAPTERS_SETTING.into(),
        json!(["passkey", "carrier_pigeon"]),
    );
    assert_eq!(comb_adapters(&s), BTreeSet::from([AdapterKind::Passkey]));
    s.settings
        .insert(ADAPTERS_SETTING.into(), json!("password"));
    assert_eq!(comb_adapters(&s), all_adapters());
}

#[tokio::test]
#[ignore = "serves the panel and the built UI for a browser until stopped"]
async fn serve_for_a_browser() {
    let dir = std::path::PathBuf::from(
        std::env::var("CELLIARY_ACCESS_DIR").expect("CELLIARY_ACCESS_DIR"),
    );
    let port: u16 = std::env::var("CELLIARY_ACCESS_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(24000);
    let minutes: u64 = std::env::var("CELLIARY_ACCESS_MINUTES")
        .ok()
        .and_then(|m| m.parse().ok())
        .unwrap_or(20);
    let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../celliary-ui/dist");
    let r = rig_with(PasskeySettings::default(), Some(ui));
    let token = key_sign_in(&r, "ann", &r.ann_key).await;
    let mut device = SoftPasskey::new(true);
    let (s, v) = register(&r, &token, &mut device, ORIGIN, "passkey", "Software key").await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let password = KeyPair::generate().public_b64();
    let file = celliary_trust::KeyFile::create(&r.ann_key, Some(&password)).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ann.key"), file.to_json()).unwrap();
    std::fs::write(dir.join("ann.password"), &password).unwrap();
    let plain = celliary_trust::KeyFile::create(&r.bob_key, None).unwrap();
    std::fs::write(dir.join("bob.key"), plain.to_json()).unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    println!("serving http://localhost:{port}");
    let app = r.app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::time::sleep(std::time::Duration::from_secs(minutes * 60)).await;
    server.abort();
}
