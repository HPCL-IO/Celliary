use crate::api::{LoginResponse, session, write_as};
use crate::auth::{self, Authed, StoredPasskey};
use crate::ctx::Panel;
use crate::error::{ApiError, ApiResult};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::routing::{MethodRouter, delete, get, post};
use celliary_core::action::Draft;
use celliary_core::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use webauthn_rs::prelude::{PublicKeyCredential, RegisterPublicKeyCredential};

pub fn routes() -> Vec<(Method, &'static str, MethodRouter<Panel>)> {
    vec![
        (Method::GET, "/api/v1/login/methods", get(methods)),
        (
            Method::POST,
            "/api/v1/login/passkey/start",
            post(login_start),
        ),
        (
            Method::POST,
            "/api/v1/login/passkey/finish",
            post(login_finish),
        ),
        (
            Method::POST,
            "/api/v1/passkeys/register/start",
            post(register_start),
        ),
        (
            Method::POST,
            "/api/v1/passkeys/register/finish",
            post(register_finish),
        ),
        (Method::GET, "/api/v1/admins/{admin}/passkeys", get(list)),
        (
            Method::DELETE,
            "/api/v1/admins/{admin}/passkeys/{credential}",
            delete(remove),
        ),
        (Method::GET, "/api/v1/releases", get(crate::api::releases)),
    ]
}

#[derive(Serialize)]
pub struct PasskeyParty {
    pub rp_id: String,
    pub rp_name: String,
    pub origins: Vec<String>,
}

#[derive(Serialize)]
pub struct Methods {
    pub adapters: BTreeSet<AdapterKind>,
    pub passkeys: PasskeyParty,
}

pub async fn methods(State(p): State<Panel>) -> Json<Methods> {
    Json(Methods {
        adapters: p.journal.with_state(auth::comb_adapters),
        passkeys: PasskeyParty {
            rp_id: p.passkeys.rp_id.clone(),
            rp_name: p.passkeys.rp_name.clone(),
            origins: p.passkeys.origins(),
        },
    })
}

#[derive(Serialize)]
pub struct OfferBody {
    pub ticket: String,
    pub options: Value,
    pub expires_ms: u64,
}

impl From<auth::Offer> for OfferBody {
    fn from(o: auth::Offer) -> Self {
        Self {
            ticket: o.ticket,
            options: o.options,
            expires_ms: o.expires_ms,
        }
    }
}

#[derive(Deserialize)]
pub struct LoginStart {
    #[serde(default)]
    pub admin: Option<AdminId>,
}

pub async fn login_start(
    State(p): State<Panel>,
    Json(body): Json<LoginStart>,
) -> ApiResult<Json<OfferBody>> {
    auth::passkey_login_start(&p, body.admin.as_ref()).map(|o| Json(o.into()))
}

#[derive(Deserialize)]
pub struct Finish {
    pub ticket: String,
    pub credential: Value,
}

fn parse<T: serde::de::DeserializeOwned>(v: Value) -> ApiResult<T> {
    serde_json::from_value(v)
        .map_err(|e| ApiError::bad_request(format!("malformed credential: {e}")))
}

pub async fn login_finish(
    State(p): State<Panel>,
    Json(body): Json<Finish>,
) -> ApiResult<Json<LoginResponse>> {
    let credential: PublicKeyCredential = parse(body.credential)?;
    let admin = auth::passkey_login_finish(&p, &body.ticket, &credential)?;
    session(&p, &admin)
}

#[derive(Deserialize)]
pub struct RegisterStart {
    #[serde(default = "default_kind")]
    pub kind: AdapterKind,
    pub label: Option<String>,
}

fn default_kind() -> AdapterKind {
    AdapterKind::Passkey
}

pub async fn register_start(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(body): Json<RegisterStart>,
) -> ApiResult<Json<OfferBody>> {
    auth::passkey_register_start(&p, &admin, body.kind, body.label.as_deref())
        .map(|o| Json(o.into()))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PasskeySummary {
    pub credential: String,
    pub label: String,
    pub kind: Option<AdapterKind>,
    pub rp_id: Option<String>,
    pub added: Hlc,
    pub synced: bool,
    pub attested: bool,
    pub usable: bool,
    pub note: Option<String>,
}

fn summary(p: &Panel, state: &CombState, admin: &AdminInfo, info: &PasskeyInfo) -> PasskeySummary {
    let stored = StoredPasskey::of(info);
    let note = match &stored {
        None => Some("the stored credential cannot be read".to_string()),
        Some(s) if s.rp_id != p.passkeys.rp_id => Some(format!(
            "registered for {}, this panel is {}",
            s.rp_id, p.passkeys.rp_id
        )),
        Some(s) if !auth::comb_adapters(state).contains(&s.kind) => {
            Some("the comb's login settings do not allow this kind".to_string())
        }
        Some(s) if !admin.adapters.contains(&s.kind) => {
            Some("not one of this admin's sign-in adapters".to_string())
        }
        Some(_) => None,
    };
    PasskeySummary {
        credential: info.credential.clone(),
        label: info.label.clone(),
        kind: stored.as_ref().map(|s| s.kind),
        rp_id: stored.as_ref().map(|s| s.rp_id.clone()),
        added: info.added,
        synced: stored.as_ref().is_some_and(StoredPasskey::backup_eligible),
        attested: stored.as_ref().is_some_and(|s| s.attested),
        usable: note.is_none() && admin.revoked.is_none(),
        note,
    }
}

#[derive(Serialize)]
pub struct Added {
    pub passkey: PasskeySummary,
    pub entry: EntryId,
    pub committed: bool,
}

pub async fn register_finish(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(body): Json<Finish>,
) -> ApiResult<(StatusCode, Json<Added>)> {
    let credential: RegisterPublicKeyCredential = parse(body.credential)?;
    let reg = auth::passkey_register_finish(&p, &admin, &body.ticket, &credential)?;
    let passkey =
        serde_json::to_value(&reg.stored).map_err(|e| ApiError::internal(e.to_string()))?;
    let entry = write_as(
        &p,
        &admin,
        Draft::new(Action::AdminPasskeyAdd {
            admin: admin.id.clone(),
            credential: reg.credential.clone(),
            label: reg.label.clone(),
            passkey,
        }),
    )?;
    let state = p.journal.state();
    let me = state.admins.get(&admin.id).cloned().unwrap_or(admin);
    let info = me
        .passkeys
        .get(&reg.credential)
        .cloned()
        .ok_or_else(|| ApiError::internal("the passkey was written but is not in the state"))?;
    Ok((
        StatusCode::CREATED,
        Json(Added {
            passkey: summary(&p, &state, &me, &info),
            committed: p.journal.committed(&entry.id),
            entry: entry.id,
        }),
    ))
}

#[derive(Serialize)]
pub struct PasskeyList {
    pub admin: AdminId,
    pub adapters: BTreeSet<AdapterKind>,
    pub allowed: BTreeSet<AdapterKind>,
    pub passkeys: Vec<PasskeySummary>,
}

fn admin_id(s: String) -> ApiResult<AdminId> {
    AdminId::new(s).map_err(|e| ApiError::bad_request(e.to_string()))
}

pub async fn list(
    State(p): State<Panel>,
    _a: Authed,
    Path(admin): Path<String>,
) -> ApiResult<Json<PasskeyList>> {
    let id = admin_id(admin)?;
    let state = p.journal.state();
    let admin = state
        .admins
        .get(&id)
        .ok_or_else(|| ApiError::not_found(format!("no admin {id}")))?;
    let mut passkeys: Vec<PasskeySummary> = admin
        .passkeys
        .values()
        .map(|i| summary(&p, &state, admin, i))
        .collect();
    passkeys.sort_by_key(|p| p.added);
    Ok(Json(PasskeyList {
        admin: id,
        adapters: admin.adapters.clone(),
        allowed: auth::comb_adapters(&state),
        passkeys,
    }))
}

pub async fn remove(
    State(p): State<Panel>,
    Authed(me, _): Authed,
    Path((admin, credential)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let id = admin_id(admin)?;
    let known = p.journal.with_state(|s| {
        s.admins
            .get(&id)
            .is_some_and(|a| a.passkeys.contains_key(&credential))
    });
    if !known {
        return Err(ApiError::not_found(format!(
            "admin {id} has no passkey {credential}"
        )));
    }
    let entry = write_as(
        &p,
        &me,
        Draft::new(Action::AdminPasskeyRemove {
            admin: id,
            credential: credential.clone(),
        }),
    )?;
    auth::forget_passkey(&p, &credential);
    Ok(Json(
        json!({ "entry": entry.id, "hlc": entry.hlc, "committed": p.journal.committed(&entry.id) }),
    ))
}
