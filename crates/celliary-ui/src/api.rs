use crate::store::ctx;
use leptos::prelude::*;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Headers, Request, RequestInit, Response};

#[derive(Clone, Debug, PartialEq)]
pub struct ApiErr {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

impl ApiErr {
    pub fn new(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn unavailable(&self) -> bool {
        self.status == 503
    }

    pub fn text(&self) -> String {
        let m = self.message.trim();
        if !m.is_empty() {
            return crate::fmt::title(m);
        }
        match self.status {
            404 | 405 | 501 => format!(
                "This address does not serve the panel API ({}).",
                self.status
            ),
            502 | 504 => "The panel did not answer in time. Try again.".into(),
            _ => format!("Request failed ({}).", self.status),
        }
    }
}

pub const BASE: &str = "/api/v1";

pub async fn sleep(ms: i32) {
    let p = js_sys::Promise::new(&mut |resolve, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
    });
    let _ = JsFuture::from(p).await;
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, ApiErr> {
    let v = call("GET", path, None, true).await?;
    decode(v)
}

pub async fn post<T: DeserializeOwned>(path: &str, body: &Value) -> Result<T, ApiErr> {
    let v = call("POST", path, Some(body), true).await?;
    decode(v)
}

pub async fn post_open<T: DeserializeOwned>(path: &str, body: &Value) -> Result<T, ApiErr> {
    let v = call("POST", path, Some(body), false).await?;
    decode(v)
}

pub async fn get_open<T: DeserializeOwned>(path: &str) -> Result<T, ApiErr> {
    let v = call("GET", path, None, false).await?;
    decode(v)
}

fn decode<T: DeserializeOwned>(v: Value) -> Result<T, ApiErr> {
    serde_json::from_value(v).map_err(|e| {
        ApiErr::new(
            0,
            "decode",
            format!("unexpected answer from the panel: {e}"),
        )
    })
}

pub async fn call(
    method: &str,
    path: &str,
    body: Option<&Value>,
    auth: bool,
) -> Result<Value, ApiErr> {
    let c = ctx();
    if c.demo {
        crate::demo::wait().await;
        return crate::demo::handle(method, path, body);
    }
    let token = if auth {
        c.session
            .with_untracked(|s| s.as_ref().map(|s| s.token.clone()))
    } else {
        None
    };
    let r = fetch(method, path, body, token.as_deref()).await;
    if let Err(e) = &r
        && e.status == 401
        && auth
    {
        c.session_ended("Your session ended. Sign in again.");
    }
    r
}

async fn fetch(
    method: &str,
    path: &str,
    body: Option<&Value>,
    token: Option<&str>,
) -> Result<Value, ApiErr> {
    let net = |_: JsValue| {
        ApiErr::new(
            0,
            "network",
            "The panel did not answer. Check the connection and try again.",
        )
    };
    let init = RequestInit::new();
    init.set_method(method);
    let headers = Headers::new().map_err(net)?;
    headers.set("Accept", "application/json").map_err(net)?;
    if let Some(b) = body {
        headers
            .set("Content-Type", "application/json")
            .map_err(net)?;
        init.set_body(&JsValue::from_str(&b.to_string()));
    }
    if let Some(t) = token {
        headers
            .set("Authorization", &format!("Bearer {t}"))
            .map_err(net)?;
    }
    init.set_headers(&headers);
    let url = format!("{BASE}{path}");
    let req = Request::new_with_str_and_init(&url, &init).map_err(net)?;
    let resp = JsFuture::from(window().fetch_with_request(&req))
        .await
        .map_err(net)?;
    let resp: Response = resp.dyn_into().map_err(net)?;
    let status = resp.status();
    let text = match resp.text() {
        Ok(p) => JsFuture::from(p)
            .await
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    };
    let parsed: Value = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|_| {
            let t = text.trim();
            if t.starts_with('<') || t.len() > 240 {
                Value::Null
            } else {
                json!({ "message": t })
            }
        })
    };
    if (200..300).contains(&status) {
        return Ok(parsed);
    }
    let code = parsed
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("error")
        .to_string();
    let message = parsed
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Err(ApiErr {
        status,
        code,
        message,
        details: parsed.get("details").cloned(),
    })
}

pub fn events_url(token: &str) -> String {
    format!(
        "{BASE}/events?token={}",
        String::from(js_sys::encode_uri_component(token))
    )
}

pub fn q(s: &str) -> String {
    String::from(js_sys::encode_uri_component(s))
}

#[wasm_bindgen(inline_js = r#"
const enc = (buf) => {
  const bytes = new Uint8Array(buf);
  let s = '';
  for (let i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
  return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
};
const dec = (text) => {
  const s = String(text).replace(/-/g, '+').replace(/_/g, '/');
  const bin = atob(s + '==='.slice((s.length + 3) % 4));
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out.buffer;
};
const clean = (v) => {
  if (Array.isArray(v)) return v.map(clean);
  if (v && typeof v === 'object') {
    const o = {};
    for (const [k, x] of Object.entries(v)) if (x !== null && x !== undefined) o[k] = clean(x);
    return o;
  }
  return v;
};
const fail = (e) => {
  throw ((e && e.name) ? e.name : 'Error') + ': ' + ((e && e.message) ? e.message : String(e));
};
export function celliary_webauthn_ready() {
  return !!(window.isSecureContext && window.PublicKeyCredential && navigator.credentials);
}
export async function celliary_passkey_create(json) {
  try {
    const o = clean(JSON.parse(json).publicKey);
    o.challenge = dec(o.challenge);
    o.user.id = dec(o.user.id);
    (o.excludeCredentials || []).forEach((c) => { c.id = dec(c.id); });
    const cred = await navigator.credentials.create({ publicKey: o });
    const r = cred.response;
    return JSON.stringify({
      id: cred.id,
      rawId: enc(cred.rawId),
      type: cred.type,
      response: {
        attestationObject: enc(r.attestationObject),
        clientDataJSON: enc(r.clientDataJSON),
        transports: typeof r.getTransports === 'function' ? r.getTransports() : undefined,
      },
      extensions: {},
    });
  } catch (e) {
    fail(e);
  }
}
export async function celliary_passkey_get(json) {
  try {
    const o = clean(JSON.parse(json).publicKey);
    o.challenge = dec(o.challenge);
    (o.allowCredentials || []).forEach((c) => { c.id = dec(c.id); });
    const cred = await navigator.credentials.get({ publicKey: o });
    const r = cred.response;
    return JSON.stringify({
      id: cred.id,
      rawId: enc(cred.rawId),
      type: cred.type,
      response: {
        authenticatorData: enc(r.authenticatorData),
        clientDataJSON: enc(r.clientDataJSON),
        signature: enc(r.signature),
        userHandle: r.userHandle ? enc(r.userHandle) : null,
      },
      extensions: {},
    });
  } catch (e) {
    fail(e);
  }
}
export async function celliary_read_file(input) {
  const f = input && input.files && input.files[0];
  if (!f) return null;
  if (f.size > 65536) throw 'TooLarge: the file is larger than a key file can be';
  return await f.text();
}
"#)]
extern "C" {
    fn celliary_webauthn_ready() -> bool;
    #[wasm_bindgen(catch)]
    async fn celliary_passkey_create(json: String) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    async fn celliary_passkey_get(json: String) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    async fn celliary_read_file(input: &web_sys::HtmlInputElement) -> Result<JsValue, JsValue>;
}

pub fn webauthn_ready() -> bool {
    celliary_webauthn_ready()
}

fn webauthn_err(e: JsValue) -> ApiErr {
    let raw = e.as_string().unwrap_or_else(|| "Error".into());
    let name = raw.split(':').next().unwrap_or("").trim();
    let text = match name {
        "NotAllowedError" => {
            "The request was cancelled or timed out, or this device has no matching key.".into()
        }
        "InvalidStateError" => "This key is already registered for you.".into(),
        "SecurityError" => "This address cannot use passkeys. Open the panel at the address its passkey settings name: localhost through a tunnel, or its domain over HTTPS.".into(),
        "NotSupportedError" => "This browser or key cannot make a key of a kind the panel accepts.".into(),
        "AbortError" => "The request was cancelled.".into(),
        _ => raw.clone(),
    };
    ApiErr::new(0, "webauthn", text)
}

fn json_from(v: JsValue) -> Result<Value, ApiErr> {
    let text = v.as_string().unwrap_or_default();
    serde_json::from_str(&text).map_err(|e| {
        ApiErr::new(
            0,
            "webauthn",
            format!("the browser gave an unexpected answer: {e}"),
        )
    })
}

pub async fn passkey_create(options: &Value) -> Result<Value, ApiErr> {
    let v = celliary_passkey_create(options.to_string())
        .await
        .map_err(webauthn_err)?;
    json_from(v)
}

pub async fn passkey_get(options: &Value) -> Result<Value, ApiErr> {
    let v = celliary_passkey_get(options.to_string())
        .await
        .map_err(webauthn_err)?;
    json_from(v)
}

pub async fn read_file(input: &web_sys::HtmlInputElement) -> Result<Option<String>, ApiErr> {
    match celliary_read_file(input).await {
        Ok(v) => Ok(v.as_string()),
        Err(e) => Err(ApiErr::new(
            0,
            "file",
            e.as_string()
                .and_then(|s| s.split_once(": ").map(|(_, m)| m.to_string()))
                .unwrap_or_else(|| "The file could not be read.".into()),
        )),
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct LoginMethods {
    pub adapters: Vec<String>,
    pub passkeys: PasskeyParty,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct PasskeyParty {
    pub rp_id: String,
    pub rp_name: String,
    pub origins: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct Offer {
    pub ticket: String,
    pub options: Value,
    pub expires_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct PasskeySummary {
    pub credential: String,
    pub label: String,
    pub kind: Option<String>,
    pub rp_id: Option<String>,
    pub added: crate::dto::Hlc,
    pub synced: bool,
    pub attested: bool,
    pub usable: bool,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct PasskeyList {
    pub admin: String,
    pub adapters: Vec<String>,
    pub allowed: Vec<String>,
    pub passkeys: Vec<PasskeySummary>,
}

pub async fn passkey_sign_in(admin: Option<&str>) -> Result<crate::dto::LoginResponse, ApiErr> {
    let body = match admin {
        Some(a) => json!({ "admin": a }),
        None => json!({}),
    };
    let offer: Offer = post_open("/login/passkey/start", &body).await?;
    let credential = passkey_get(&offer.options).await?;
    post_open(
        "/login/passkey/finish",
        &json!({ "ticket": offer.ticket, "credential": credential }),
    )
    .await
}

pub async fn passkey_register(kind: &str, label: &str) -> Result<Value, ApiErr> {
    let offer: Offer = post(
        "/passkeys/register/start",
        &json!({ "kind": kind, "label": label }),
    )
    .await?;
    let credential = passkey_create(&offer.options).await?;
    post(
        "/passkeys/register/finish",
        &json!({ "ticket": offer.ticket, "credential": credential }),
    )
    .await
}
