use crate::ctx::Panel;
use crate::error::ApiError;
use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use celliary_core::crypto::verify_b64;
use celliary_core::*;
use celliary_trust::{
    AttemptGuard, AttemptPolicy, ChallengeStore, Totp, TrustError, adapter_label, open_totp,
    verify_password,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use webauthn_rs::prelude::{
    AttestationCa, AttestationCaList, AttestedPasskeyRegistration, AuthenticatorAttachment,
    CreationChallengeResponse, DiscoverableAuthentication, DiscoverableKey, Passkey,
    PasskeyAuthentication, PasskeyRegistration, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse, Url, Uuid, Webauthn, WebauthnBuilder,
};

#[derive(Default)]
pub struct AuthState {
    pub challenges: ChallengeStore,
    pub guards: HashMap<AdminId, AttemptGuard>,
    pub revoked: BTreeSet<String>,
    pub attempts: AttemptPolicy,
    pub passkeys: PasskeyFlows,
}

pub const ADAPTERS_SETTING: &str = "login.adapters";
pub const PASSKEY_TTL_S: u64 = 300;
const MAX_PENDING: usize = 1024;
const MAX_LABEL: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PasskeySettings {
    pub rp_id: String,
    pub rp_name: String,
    pub origins: Vec<String>,
    pub attestation_ca: Vec<String>,
}

impl Default for PasskeySettings {
    fn default() -> Self {
        Self {
            rp_id: "localhost".into(),
            rp_name: "Celliary".into(),
            origins: Vec::new(),
            attestation_ca: Vec::new(),
        }
    }
}

pub fn pem_certificates(text: &str) -> Result<Vec<Vec<u8>>, String> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(BEGIN) {
        let after = &rest[i + BEGIN.len()..];
        let j = after
            .find(END)
            .ok_or_else(|| "a certificate is not closed".to_string())?;
        let body: String = after[..j].chars().filter(|c| !c.is_whitespace()).collect();
        out.push(
            base64::engine::general_purpose::STANDARD
                .decode(body)
                .map_err(|e| format!("a certificate is not base64: {e}"))?,
        );
        rest = &after[j + END.len()..];
    }
    Ok(out)
}

pub fn attestation_list(pems: &[(String, String)]) -> Result<AttestationCaList, String> {
    let mut list = AttestationCaList::default();
    for (name, text) in pems {
        let ders = pem_certificates(text).map_err(|e| format!("{name}: {e}"))?;
        if ders.is_empty() {
            return Err(format!("{name}: no certificate"));
        }
        for der in ders {
            let ca: AttestationCa = serde_json::from_value(serde_json::json!({
                "ca": B64.encode(&der),
                "aaguids": {},
                "blanket_allow": true,
            }))
            .map_err(|e| format!("{name}: {e}"))?;
            list.insert(ca).map_err(|e| format!("{name}: {e:?}"))?;
        }
    }
    Ok(list)
}

impl PasskeySettings {
    pub fn origins(&self) -> Vec<String> {
        if !self.origins.is_empty() {
            return self.origins.clone();
        }
        let mut out = vec![format!("https://{}", self.rp_id)];
        if self.rp_id == "localhost" {
            out.push("http://localhost".into());
        }
        out
    }

    pub fn webauthn(&self) -> Result<Webauthn, ApiError> {
        let bad = |m: String| ApiError::unavailable(format!("passkeys are misconfigured: {m}"));
        let origins = self
            .origins()
            .iter()
            .map(|o| Url::parse(o).map_err(|e| bad(format!("origin {o}: {e}"))))
            .collect::<Result<Vec<_>, _>>()?;
        let first = origins.first().ok_or_else(|| bad("no origin".into()))?;
        let mut builder = WebauthnBuilder::new(&self.rp_id, first)
            .map_err(|_| {
                bad(format!(
                    "{first} is not on the relying party {}",
                    self.rp_id
                ))
            })?
            .rp_name(&self.rp_name)
            .timeout(std::time::Duration::from_secs(PASSKEY_TTL_S));
        for o in &origins[1..] {
            builder = builder.append_allowed_origin(o);
        }
        if self.origins.is_empty() {
            builder = builder.allow_subdomains(true).allow_any_port(true);
        }
        builder.build().map_err(|e| bad(e.to_string()))
    }

    pub fn attestation(&self) -> Result<Option<AttestationCaList>, ApiError> {
        if self.attestation_ca.is_empty() {
            return Ok(None);
        }
        let pems = self
            .attestation_ca
            .iter()
            .map(|f| {
                std::fs::read_to_string(f)
                    .map(|t| (f.clone(), t))
                    .map_err(|e| format!("{f}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| ApiError::unavailable(format!("attestation certificates: {e}")))?;
        attestation_list(&pems)
            .map(Some)
            .map_err(|e| ApiError::unavailable(format!("attestation certificates: {e}")))
    }
}

pub fn all_adapters() -> BTreeSet<AdapterKind> {
    BTreeSet::from([
        AdapterKind::HardwareKey,
        AdapterKind::KeyFile,
        AdapterKind::Password,
        AdapterKind::Otp,
        AdapterKind::Passkey,
    ])
}

pub fn comb_adapters(state: &CombState) -> BTreeSet<AdapterKind> {
    let listed: BTreeSet<AdapterKind> = state
        .settings
        .get(ADAPTERS_SETTING)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| serde_json::from_value(v.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    if listed.is_empty() {
        all_adapters()
    } else {
        listed
    }
}

fn not_allowed(kind: AdapterKind) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "adapter_not_allowed",
        format!(
            "sign-in with a {} is not allowed by the comb's login settings",
            adapter_label(&kind)
        ),
    )
}

pub fn require_comb_adapter(state: &CombState, kinds: &[AdapterKind]) -> Result<(), ApiError> {
    let allowed = comb_adapters(state);
    if kinds.iter().any(|k| allowed.contains(k)) {
        Ok(())
    } else {
        Err(not_allowed(kinds[0]))
    }
}

pub fn admits(state: &CombState, admin: &AdminInfo, kind: AdapterKind) -> bool {
    comb_adapters(state).contains(&kind) && admin.adapters.contains(&kind)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredPasskey {
    pub kind: AdapterKind,
    pub rp_id: String,
    pub webauthn: Passkey,
    #[serde(default)]
    pub attested: bool,
}

impl StoredPasskey {
    pub fn of(info: &PasskeyInfo) -> Option<Self> {
        serde_json::from_value(info.passkey.clone()).ok()
    }

    pub fn backup_eligible(&self) -> bool {
        serde_json::to_value(&self.webauthn)
            .ok()
            .and_then(|v| v["cred"]["backup_eligible"].as_bool())
            .unwrap_or(false)
    }
}

pub enum RegistrationState {
    Plain(PasskeyRegistration),
    Attested(Box<AttestedPasskeyRegistration>),
}

pub struct PendingRegistration {
    pub admin: AdminId,
    pub kind: AdapterKind,
    pub label: String,
    pub rp_id: String,
    pub state: RegistrationState,
    pub expires: u64,
}

pub enum LoginState {
    Named(AdminId, PasskeyAuthentication),
    Discoverable(DiscoverableAuthentication),
}

pub struct PendingLogin {
    pub state: LoginState,
    pub expires: u64,
}

#[derive(Default)]
pub struct PasskeyFlows {
    pub registrations: HashMap<String, PendingRegistration>,
    pub logins: HashMap<String, PendingLogin>,
    pub live: HashMap<String, Passkey>,
}

impl PasskeyFlows {
    fn prune(&mut self, now_s: u64) {
        self.registrations.retain(|_, r| now_s < r.expires);
        self.logins.retain(|_, l| now_s < l.expires);
        if self.logins.len() >= MAX_PENDING
            && let Some(oldest) = self
                .logins
                .iter()
                .min_by_key(|(_, l)| l.expires)
                .map(|(k, _)| k.clone())
        {
            self.logins.remove(&oldest);
        }
        if self.registrations.len() >= MAX_PENDING
            && let Some(oldest) = self
                .registrations
                .iter()
                .min_by_key(|(_, r)| r.expires)
                .map(|(k, _)| k.clone())
        {
            self.registrations.remove(&oldest);
        }
    }
}

pub fn credential_id(passkey: &Passkey) -> String {
    B64.encode(passkey.cred_id())
}

pub fn user_handle(admin: &AdminId) -> Uuid {
    let digest = Sha256::digest(format!("celliary-admin\n{admin}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

fn ticket() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub fn clean_label(label: Option<&str>, kind: AdapterKind) -> String {
    let label: String = label
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_LABEL)
        .collect();
    if label.is_empty() {
        match kind {
            AdapterKind::HardwareKey => "Hardware key".into(),
            _ => "Passkey".into(),
        }
    } else {
        label
    }
}

pub struct Offer {
    pub ticket: String,
    pub options: Value,
    pub expires_ms: u64,
}

pub fn passkey_register_start(
    panel: &Panel,
    admin: &AdminInfo,
    kind: AdapterKind,
    label: Option<&str>,
) -> Result<Offer, ApiError> {
    if !matches!(kind, AdapterKind::Passkey | AdapterKind::HardwareKey) {
        return Err(ApiError::bad_request(
            "kind must be passkey or hardware_key",
        ));
    }
    let state = panel.journal.state();
    require_comb_adapter(&state, &[kind])?;
    if !admin.adapters.contains(&kind) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "adapter_not_granted",
            format!(
                "a {} is not one of your sign-in adapters; an admin grants it",
                adapter_label(&kind)
            ),
        ));
    }
    let webauthn = panel.passkeys.webauthn()?;
    let exclude: Vec<Vec<u8>> = admin
        .passkeys
        .values()
        .filter_map(StoredPasskey::of)
        .map(|p| p.webauthn.cred_id().clone())
        .collect();
    let attest = match kind {
        AdapterKind::HardwareKey => panel.passkeys.attestation()?,
        _ => None,
    };
    let exclude = (!exclude.is_empty()).then_some(exclude);
    let (options, reg) = match attest {
        Some(list) => webauthn
            .start_attested_passkey_registration(
                user_handle(&admin.id),
                admin.id.as_str(),
                &admin.name,
                exclude,
                list,
                Some(AuthenticatorAttachment::CrossPlatform),
            )
            .map(|(o, r)| (o, RegistrationState::Attested(Box::new(r)))),
        None => webauthn
            .start_passkey_registration(
                user_handle(&admin.id),
                admin.id.as_str(),
                &admin.name,
                exclude,
            )
            .map(|(o, r)| (o, RegistrationState::Plain(r))),
    }
    .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut options = creation_json(&options)?;
    let pk = &mut options["publicKey"];
    if kind == AdapterKind::HardwareKey {
        pk["authenticatorSelection"]["authenticatorAttachment"] = "cross-platform".into();
        pk["hints"] = serde_json::json!(["security-key"]);
    } else {
        pk["authenticatorSelection"]["residentKey"] = "preferred".into();
        pk["authenticatorSelection"]["requireResidentKey"] = false.into();
    }
    let now_s = panel.now_ms() / 1000;
    let id = ticket();
    let mut auth = panel.auth.lock();
    auth.passkeys.prune(now_s);
    auth.passkeys.registrations.insert(
        id.clone(),
        PendingRegistration {
            admin: admin.id.clone(),
            kind,
            label: clean_label(label, kind),
            rp_id: panel.passkeys.rp_id.clone(),
            state: reg,
            expires: now_s + PASSKEY_TTL_S,
        },
    );
    Ok(Offer {
        ticket: id,
        options,
        expires_ms: (now_s + PASSKEY_TTL_S) * 1000,
    })
}

fn creation_json(options: &CreationChallengeResponse) -> Result<Value, ApiError> {
    serde_json::to_value(options).map_err(|e| ApiError::internal(e.to_string()))
}

fn request_json(options: &RequestChallengeResponse) -> Result<Value, ApiError> {
    serde_json::to_value(options).map_err(|e| ApiError::internal(e.to_string()))
}

pub struct Registered {
    pub credential: String,
    pub label: String,
    pub stored: StoredPasskey,
}

pub fn passkey_register_finish(
    panel: &Panel,
    admin: &AdminInfo,
    ticket: &str,
    credential: &RegisterPublicKeyCredential,
) -> Result<Registered, ApiError> {
    let now_s = panel.now_ms() / 1000;
    let pending = panel
        .auth
        .lock()
        .passkeys
        .registrations
        .remove(ticket)
        .filter(|r| now_s < r.expires)
        .ok_or_else(|| ApiError::bad_request("unknown or expired registration; start again"))?;
    if pending.admin != admin.id {
        return Err(ApiError::forbidden(
            "this registration was started by another admin",
        ));
    }
    if pending.rp_id != panel.passkeys.rp_id {
        return Err(ApiError::bad_request(
            "the panel's relying party changed; start again",
        ));
    }
    let webauthn = panel.passkeys.webauthn()?;
    let rejected = |e: webauthn_rs::prelude::WebauthnError, attested: bool| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "passkey_rejected",
            if attested {
                format!("the hardware key's maker certificate was not accepted: {e}")
            } else {
                format!("the authenticator's answer was not accepted: {e}")
            },
        )
    };
    let (passkey, attested) = match &pending.state {
        RegistrationState::Plain(st) => (
            webauthn
                .finish_passkey_registration(credential, st)
                .map_err(|e| rejected(e, false))?,
            false,
        ),
        RegistrationState::Attested(st) => (
            Passkey::from(
                webauthn
                    .finish_attested_passkey_registration(credential, st)
                    .map_err(|e| rejected(e, true))?,
            ),
            true,
        ),
    };
    let stored = StoredPasskey {
        kind: pending.kind,
        rp_id: pending.rp_id,
        webauthn: passkey,
        attested,
    };
    if stored.kind == AdapterKind::HardwareKey && stored.backup_eligible() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_hardware_bound",
            "this authenticator copies its keys to other devices; add it as a passkey instead",
        ));
    }
    let id = credential_id(&stored.webauthn);
    let taken = panel
        .journal
        .with_state(|s| s.admins.values().any(|a| a.passkeys.contains_key(&id)));
    if taken {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "passkey_exists",
            "this credential is already registered",
        ));
    }
    Ok(Registered {
        credential: id,
        label: pending.label,
        stored,
    })
}

fn usable_passkeys(panel: &Panel, state: &CombState, admin: &AdminInfo) -> Vec<Passkey> {
    let auth = panel.auth.lock();
    let live = &auth.passkeys.live;
    admin
        .passkeys
        .iter()
        .filter_map(|(id, info)| {
            let stored = StoredPasskey::of(info)?;
            (stored.rp_id == panel.passkeys.rp_id && admits(state, admin, stored.kind))
                .then(|| live.get(id).cloned().unwrap_or(stored.webauthn))
        })
        .collect()
}

fn no_passkey() -> ApiError {
    ApiError::unauthorized("no usable passkey or hardware key is registered for this admin")
}

pub fn passkey_login_start(panel: &Panel, admin_id: Option<&AdminId>) -> Result<Offer, ApiError> {
    let Some(admin_id) = admin_id else {
        return discoverable_login_start(panel);
    };
    let state = panel.journal.state();
    require_comb_adapter(&state, &[AdapterKind::Passkey, AdapterKind::HardwareKey])?;
    let admin = state
        .admins
        .get(admin_id)
        .filter(|a| a.revoked.is_none())
        .ok_or_else(no_passkey)?;
    let now_s = panel.now_ms() / 1000;
    if let Some(until) = panel
        .auth
        .lock()
        .guards
        .get(admin_id)
        .and_then(|g| g.locked(now_s))
    {
        return Err(trust_error(TrustError::Locked { until }));
    }
    let keys = usable_passkeys(panel, &state, admin);
    if keys.is_empty() {
        return Err(no_passkey());
    }
    let (options, st) = panel
        .passkeys
        .webauthn()?
        .start_passkey_authentication(&keys)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let options = request_json(&options)?;
    let id = ticket();
    let mut auth = panel.auth.lock();
    auth.passkeys.prune(now_s);
    auth.passkeys.logins.insert(
        id.clone(),
        PendingLogin {
            state: LoginState::Named(admin_id.clone(), st),
            expires: now_s + PASSKEY_TTL_S,
        },
    );
    Ok(Offer {
        ticket: id,
        options,
        expires_ms: (now_s + PASSKEY_TTL_S) * 1000,
    })
}

fn discoverable_login_start(panel: &Panel) -> Result<Offer, ApiError> {
    let state = panel.journal.state();
    require_comb_adapter(&state, &[AdapterKind::Passkey, AdapterKind::HardwareKey])?;
    let (options, st) = panel
        .passkeys
        .webauthn()?
        .start_discoverable_authentication()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut options = request_json(&options)?;
    if let Some(o) = options.as_object_mut() {
        o.remove("mediation");
    }
    let now_s = panel.now_ms() / 1000;
    let id = ticket();
    let mut auth = panel.auth.lock();
    auth.passkeys.prune(now_s);
    auth.passkeys.logins.insert(
        id.clone(),
        PendingLogin {
            state: LoginState::Discoverable(st),
            expires: now_s + PASSKEY_TTL_S,
        },
    );
    Ok(Offer {
        ticket: id,
        options,
        expires_ms: (now_s + PASSKEY_TTL_S) * 1000,
    })
}

#[allow(deprecated)]
fn finish_discoverable(
    webauthn: &Webauthn,
    credential: &PublicKeyCredential,
    state: DiscoverableAuthentication,
    key: &Passkey,
) -> webauthn_rs::prelude::WebauthnResult<webauthn_rs::prelude::AuthenticationResult> {
    webauthn.finish_discoverable_authentication(credential, state, &[DiscoverableKey::from(key)])
}

fn discovered_admin(
    panel: &Panel,
    state: &CombState,
    credential: &PublicKeyCredential,
) -> Result<AdminId, ApiError> {
    let webauthn = panel.passkeys.webauthn()?;
    let (handle, cred_id) = webauthn
        .identify_discoverable_authentication(credential)
        .map_err(|_| no_passkey())?;
    let id = B64.encode(cred_id);
    state
        .admins
        .values()
        .find(|a| {
            a.revoked.is_none() && user_handle(&a.id) == handle && a.passkeys.contains_key(&id)
        })
        .map(|a| a.id.clone())
        .ok_or_else(no_passkey)
}

pub fn passkey_login_finish(
    panel: &Panel,
    ticket: &str,
    credential: &PublicKeyCredential,
) -> Result<AdminInfo, ApiError> {
    let now_s = panel.now_ms() / 1000;
    let pending = panel
        .auth
        .lock()
        .passkeys
        .logins
        .remove(ticket)
        .filter(|l| now_s < l.expires)
        .ok_or_else(|| ApiError::unauthorized("unknown or expired passkey sign-in; start again"))?;
    let state = panel.journal.state();
    let admin_id = match &pending.state {
        LoginState::Named(admin, _) => admin.clone(),
        LoginState::Discoverable(_) => discovered_admin(panel, &state, credential)?,
    };
    let admin = state
        .admins
        .get(&admin_id)
        .filter(|a| a.revoked.is_none())
        .cloned()
        .ok_or_else(no_passkey)?;
    let id = B64.encode(&credential.raw_id);
    let stored = admin
        .passkeys
        .get(&id)
        .and_then(StoredPasskey::of)
        .filter(|s| s.rp_id == panel.passkeys.rp_id)
        .ok_or_else(no_passkey)?;
    if !admits(&state, &admin, stored.kind) {
        return Err(not_allowed(stored.kind));
    }
    let webauthn = panel.passkeys.webauthn()?;
    let mut auth = panel.auth.lock();
    let policy = auth.attempts;
    let current = auth
        .passkeys
        .live
        .get(&id)
        .cloned()
        .unwrap_or(stored.webauthn);
    let guard = auth.guards.entry(admin.id.clone()).or_default();
    let result = guard
        .attempt(&policy, now_s, || {
            match pending.state {
                LoginState::Named(_, st) => webauthn.finish_passkey_authentication(credential, &st),
                LoginState::Discoverable(st) => {
                    finish_discoverable(&webauthn, credential, st, &current)
                }
            }
            .map_err(|_| TrustError::BadSignature)
        })
        .map_err(trust_error)?;
    let mut current = current;
    current.update_credential(&result);
    auth.passkeys.live.insert(id, current);
    Ok(admin)
}

pub fn forget_passkey(panel: &Panel, credential: &str) {
    panel.auth.lock().passkeys.live.remove(credential);
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Claims {
    pub admin: AdminId,
    pub issuer: ServerId,
    pub exp: u64,
    pub epoch: u64,
}

fn token_message(payload: &str) -> Vec<u8> {
    format!("celliary-token-v1\n{payload}").into_bytes()
}

fn epoch(admin: &AdminInfo) -> u64 {
    admin.credentials_at.unwrap_or(admin.granted).wall_ms
}

pub fn issue(panel: &Panel, admin: &AdminInfo) -> Result<(String, u64), ApiError> {
    let (issuer, _) = panel
        .me()
        .ok_or_else(|| ApiError::unavailable("this server has no identity"))?;
    let exp = panel.now_ms() + panel.token_ttl_ms;
    let claims = Claims {
        admin: admin.id.clone(),
        issuer,
        exp,
        epoch: epoch(admin),
    };
    let payload =
        B64.encode(serde_json::to_vec(&claims).map_err(|e| ApiError::internal(e.to_string()))?);
    let sig = panel.node_key.sign_b64(&token_message(&payload));
    Ok((format!("{payload}.{sig}"), exp))
}

pub fn verify(panel: &Panel, token: &str) -> Result<AdminInfo, ApiError> {
    let (payload, sig) = token
        .split_once('.')
        .ok_or_else(|| ApiError::unauthorized("malformed token"))?;
    if panel.auth.lock().revoked.contains(sig) {
        return Err(ApiError::unauthorized("this session has ended"));
    }
    let claims: Claims = B64
        .decode(payload)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| ApiError::unauthorized("malformed token"))?;
    if claims.exp <= panel.now_ms() {
        return Err(ApiError::unauthorized("the session has expired"));
    }
    panel.journal.with_state(|state| {
        let issuer = state
            .servers
            .get(&claims.issuer)
            .ok_or_else(|| ApiError::unauthorized("unknown issuer"))?;
        verify_b64(&issuer.public_key, &token_message(payload), sig)
            .map_err(|_| ApiError::unauthorized("bad token signature"))?;
        let admin = state
            .admins
            .get(&claims.admin)
            .ok_or_else(|| ApiError::unauthorized("unknown admin"))?;
        if admin.revoked.is_some() {
            return Err(ApiError::unauthorized("this admin was revoked"));
        }
        if epoch(admin) != claims.epoch {
            return Err(ApiError::unauthorized("credentials changed; sign in again"));
        }
        Ok(admin.clone())
    })
}

pub fn end(panel: &Panel, token: &str) {
    if let Some((_, sig)) = token.split_once('.') {
        panel.auth.lock().revoked.insert(sig.to_string());
    }
}

pub struct Authed(pub AdminInfo, pub String);

fn token_from(parts: &Parts) -> Option<String> {
    if let Some(v) = parts
        .headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(t) = v.strip_prefix("Bearer ")
    {
        return Some(t.trim().to_string());
    }
    parts.uri.query().and_then(|q| {
        q.split('&')
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, _)| *k == "token")
            .map(|(_, v)| v.to_string())
    })
}

impl FromRequestParts<Panel> for Authed {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, panel: &Panel) -> Result<Self, Self::Rejection> {
        let token = token_from(parts).ok_or_else(|| ApiError::unauthorized("sign in first"))?;
        let admin = verify(panel, &token)?;
        Ok(Authed(admin, token))
    }
}

fn trust_error(e: TrustError) -> ApiError {
    match e {
        TrustError::Locked { until } => ApiError::new(
            StatusCode::LOCKED,
            "locked",
            format!("too many failed attempts; try again after {until}"),
        )
        .with(serde_json::json!({ "until_s": until })),
        e if e.is_auth_failure() => ApiError::unauthorized("wrong credentials"),
        e => ApiError::bad_request(e.to_string()),
    }
}

pub async fn login_password(
    panel: &Panel,
    admin_id: &AdminId,
    password: String,
    otp: Option<String>,
) -> Result<AdminInfo, ApiError> {
    panel
        .journal
        .with_state(|s| require_comb_adapter(s, &[AdapterKind::Password]))?;
    let admin = panel
        .journal
        .with_state(|s| s.admins.get(admin_id).cloned())
        .filter(|a| a.revoked.is_none())
        .ok_or_else(|| ApiError::unauthorized("wrong credentials"))?;
    let now_s = panel.now_ms() / 1000;
    if let Some(until) = panel
        .auth
        .lock()
        .guards
        .get(admin_id)
        .and_then(|g| g.locked(now_s))
    {
        return Err(trust_error(TrustError::Locked { until }));
    }
    let phc = admin
        .password_phc
        .clone()
        .ok_or_else(|| ApiError::unauthorized("this admin has no password; use the key file"))?;
    let sealed = admin.totp_sealed.clone();
    let id = admin_id.clone();
    let checked = tokio::task::spawn_blocking(move || -> Result<Option<Totp>, TrustError> {
        verify_password(&password, &phc)?;
        match sealed {
            Some(s) => Ok(Some(Totp::new(open_totp(&password, &s, &id)?))),
            None => Ok(None),
        }
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut auth = panel.auth.lock();
    let policy = auth.attempts;
    let guard = auth.guards.entry(admin_id.clone()).or_default();
    let totp = guard
        .attempt(&policy, now_s, || checked)
        .map_err(trust_error)?;
    if let Some(totp) = totp {
        let code = otp.ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "otp_required",
                "enter the code from your authenticator",
            )
        })?;
        guard
            .verify_totp(&policy, &totp, &code, now_s)
            .map_err(trust_error)?;
    }
    Ok(admin)
}

pub fn challenge(panel: &Panel, admin: &AdminId) -> celliary_trust::Challenge {
    let now_s = panel.now_ms() / 1000;
    panel.auth.lock().challenges.issue(admin.clone(), now_s)
}

pub fn login_key(
    panel: &Panel,
    admin_id: &AdminId,
    nonce: &str,
    signature: &str,
) -> Result<AdminInfo, ApiError> {
    panel.journal.with_state(|s| {
        require_comb_adapter(s, &[AdapterKind::KeyFile, AdapterKind::HardwareKey])
    })?;
    let now_s = panel.now_ms() / 1000;
    let redeemed = panel
        .auth
        .lock()
        .challenges
        .take(nonce, now_s)
        .map_err(|_| ApiError::unauthorized("unknown or expired challenge"))?;
    let c = redeemed.challenge();
    if &c.admin != admin_id {
        return Err(ApiError::unauthorized(
            "the challenge was issued to another admin",
        ));
    }
    let admin = panel
        .journal
        .with_state(|s| s.admins.get(admin_id).cloned())
        .filter(|a| a.revoked.is_none())
        .ok_or_else(|| ApiError::unauthorized("wrong credentials"))?;
    let key = admin
        .public_key
        .clone()
        .ok_or_else(|| ApiError::unauthorized("this admin has no key"))?;
    let mut auth = panel.auth.lock();
    let policy = auth.attempts;
    let guard = auth.guards.entry(admin_id.clone()).or_default();
    guard
        .attempt(&policy, now_s, || c.verify(&key, signature, now_s))
        .map_err(trust_error)?;
    Ok(admin)
}
