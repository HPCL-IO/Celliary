use crate::config::AlertsConfig;
use crate::message::{Message, xml_escape};
use async_trait::async_trait;
use celliary_core::*;
use hmac::{KeyInit, Mac};
use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::Duration;

pub type Secret = BTreeMap<String, String>;

#[async_trait]
pub trait Sink: Send + Sync {
    async fn send(
        &self,
        channel: &AlertChannel,
        secret: &Secret,
        to: Option<&str>,
        msg: &Message,
    ) -> Result<String, String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub channel: ObjectId,
    pub kind: ChannelKind,
    pub to: String,
    pub message: Message,
}

#[derive(Default)]
pub struct SimSink {
    pub sent: Mutex<Vec<Sent>>,
}

impl SimSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take(&self) -> Vec<Sent> {
        std::mem::take(&mut *self.sent.lock())
    }
}

#[async_trait]
impl Sink for SimSink {
    async fn send(
        &self,
        channel: &AlertChannel,
        _secret: &Secret,
        to: Option<&str>,
        msg: &Message,
    ) -> Result<String, String> {
        self.sent.lock().push(Sent {
            channel: channel.id.clone(),
            kind: channel.kind,
            to: to.unwrap_or(&channel.target).to_string(),
            message: msg.clone(),
        });
        Ok("simulated".into())
    }
}

pub fn required_fields(kind: ChannelKind) -> &'static [&'static str] {
    match kind {
        ChannelKind::Messenger => &["token"],
        ChannelKind::Telegram => &["token"],
        ChannelKind::Email => &["host", "from"],
        ChannelKind::Sms | ChannelKind::Call => &["account_sid", "auth_token", "from"],
        ChannelKind::Webhook => &[],
    }
}

pub fn allowed_fields(kind: ChannelKind) -> &'static [&'static str] {
    match kind {
        ChannelKind::Messenger => &["token", "chat"],
        ChannelKind::Telegram => &["token", "api"],
        ChannelKind::Email => &[
            "host", "port", "username", "password", "from", "tls", "ca_pem",
        ],
        ChannelKind::Sms | ChannelKind::Call => &["account_sid", "auth_token", "from", "api"],
        ChannelKind::Webhook => &["token", "signing_key"],
    }
}

pub fn check_fields(kind: ChannelKind, fields: &Secret) -> Result<(), String> {
    for k in fields.keys() {
        if !allowed_fields(kind).contains(&k.as_str()) {
            return Err(format!(
                "{k} is not a field of a {kind:?} channel; use {}",
                allowed_fields(kind).join(", ")
            ));
        }
    }
    for k in required_fields(kind) {
        if fields.get(*k).is_none_or(|v| v.trim().is_empty()) {
            return Err(format!("a {kind:?} channel needs the field {k}"));
        }
    }
    if let Some(tls) = fields.get("tls")
        && !["starttls", "tls"].contains(&tls.as_str())
    {
        return Err("tls is starttls or tls".into());
    }
    if let Some(port) = fields.get("port")
        && port.parse::<u16>().is_err()
    {
        return Err("port is a number".into());
    }
    Ok(())
}

pub fn needs_secret(kind: ChannelKind) -> bool {
    !required_fields(kind).is_empty()
}

pub fn check_url(url: &str, allow_plain: bool) -> Result<reqwest::Url, String> {
    let u = reqwest::Url::parse(url.trim()).map_err(|e| format!("bad URL: {e}"))?;
    match u.scheme() {
        "https" => Ok(u),
        "http" => {
            let loopback = u.host_str().is_some_and(|h| {
                h.eq_ignore_ascii_case("localhost")
                    || h.trim_start_matches('[')
                        .trim_end_matches(']')
                        .parse::<IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            });
            if loopback || allow_plain {
                Ok(u)
            } else {
                Err("use an https:// address".into())
            }
        }
        other => Err(format!("{other}:// addresses are not supported")),
    }
}

fn field<'a>(secret: &'a Secret, name: &str) -> Result<&'a str, String> {
    secret
        .get(name)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("the channel's credentials lack {name}"))
}

fn http_error(e: reqwest::Error) -> String {
    let e = e.without_url();
    if e.is_timeout() {
        "the request timed out".into()
    } else if e.is_connect() {
        format!("cannot connect: {e}")
    } else {
        e.to_string()
    }
}

fn short(text: &str) -> String {
    let t: String = text.chars().take(200).collect();
    t.replace(['\n', '\r'], " ")
}

pub struct RealSink {
    http: reqwest::Client,
    cfg: AlertsConfig,
}

impl RealSink {
    pub fn new(cfg: AlertsConfig) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(cfg.timeout_ms.max(1_000)))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("celliary/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { http, cfg })
    }

    async fn post(&self, req: reqwest::RequestBuilder) -> Result<(u16, String), String> {
        let resp = req.send().await.map_err(http_error)?;
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        Ok((status, body))
    }

    async fn messenger(
        &self,
        ch: &AlertChannel,
        secret: &Secret,
        msg: &Message,
    ) -> Result<String, String> {
        let url = check_url(&ch.target, self.cfg.allow_plain_http)?;
        let token = field(secret, "token")?;
        let body = msg.json(secret.get("chat").map(String::as_str));
        let (status, text) = self
            .post(
                self.http
                    .post(url)
                    .bearer_auth(token)
                    .header("Idempotency-Key", msg.idempotency_key(&ch.id))
                    .json(&body),
            )
            .await?;
        if (200..300).contains(&status) {
            Ok(format!("HTTP {status}"))
        } else {
            Err(format!("HTTP {status}: {}", short(&text)))
        }
    }

    async fn webhook(
        &self,
        ch: &AlertChannel,
        secret: &Secret,
        msg: &Message,
        now_s: u64,
    ) -> Result<String, String> {
        let url = check_url(&ch.target, self.cfg.allow_plain_http)?;
        let body = serde_json::to_vec(&msg.json(None)).map_err(|e| e.to_string())?;
        let mut req = self
            .http
            .post(url)
            .header("Content-Type", "application/json")
            .header("Idempotency-Key", msg.idempotency_key(&ch.id));
        if let Some(token) = secret.get("token").filter(|t| !t.is_empty()) {
            req = req.bearer_auth(token);
        }
        if let Some(key) = secret.get("signing_key").filter(|t| !t.is_empty()) {
            req = req.header("X-Celliary-Signature", sign_webhook(key, now_s, &body));
        }
        let (status, text) = self.post(req.body(body)).await?;
        if (200..300).contains(&status) {
            Ok(format!("HTTP {status}"))
        } else {
            Err(format!("HTTP {status}: {}", short(&text)))
        }
    }

    async fn telegram(
        &self,
        ch: &AlertChannel,
        secret: &Secret,
        to: Option<&str>,
        msg: &Message,
    ) -> Result<String, String> {
        let token = field(secret, "token")?;
        let base = secret
            .get("api")
            .cloned()
            .unwrap_or_else(|| self.cfg.telegram_api.clone());
        let mut url = check_url(&base, self.cfg.allow_plain_http)?;
        url.set_path(&format!(
            "{}/bot{token}/sendMessage",
            url.path().trim_end_matches('/')
        ));
        let chat = to.unwrap_or(&ch.target);
        let (status, text) = self
            .post(self.http.post(url).json(&json!({
                "chat_id": chat,
                "text": msg.text,
                "disable_web_page_preview": true,
            })))
            .await?;
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if (200..300).contains(&status) && v["ok"] == true {
            Ok(match v["result"]["message_id"].as_i64() {
                Some(id) => format!("message {id}"),
                None => format!("HTTP {status}"),
            })
        } else {
            Err(format!(
                "HTTP {status}: {}",
                v["description"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| short(&text))
            ))
        }
    }

    async fn twilio(
        &self,
        ch: &AlertChannel,
        secret: &Secret,
        to: Option<&str>,
        msg: &Message,
    ) -> Result<String, String> {
        let sid = field(secret, "account_sid")?;
        let auth = field(secret, "auth_token")?;
        let from = field(secret, "from")?;
        let to = to.unwrap_or(&ch.target).trim();
        if to.is_empty() {
            return Err("no phone number to send to".into());
        }
        let base = secret
            .get("api")
            .cloned()
            .unwrap_or_else(|| self.cfg.twilio_api.clone());
        let mut url = check_url(&base, self.cfg.allow_plain_http)?;
        let (resource, form): (&str, Vec<(&str, String)>) = match ch.kind {
            ChannelKind::Call => {
                let say = xml_escape(&msg.text);
                (
                    "Calls.json",
                    vec![
                        ("To", to.to_string()),
                        ("From", from.to_string()),
                        (
                            "Twiml",
                            format!(
                                "<Response><Say>{say}</Say><Pause length=\"1\"/><Say>{say}</Say></Response>"
                            ),
                        ),
                    ],
                )
            }
            _ => (
                "Messages.json",
                vec![
                    ("To", to.to_string()),
                    ("From", from.to_string()),
                    ("Body", msg.text.chars().take(1500).collect()),
                ],
            ),
        };
        url.set_path(&format!(
            "{}/2010-04-01/Accounts/{sid}/{resource}",
            url.path().trim_end_matches('/')
        ));
        let (status, text) = self
            .post(self.http.post(url).basic_auth(sid, Some(auth)).form(&form))
            .await?;
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            let what = if ch.kind == ChannelKind::Call {
                "call"
            } else {
                "sms"
            };
            Ok(match v["sid"].as_str() {
                Some(id) => format!("{what} {id}"),
                None => format!("{what}: HTTP {status}"),
            })
        } else {
            Err(format!(
                "HTTP {status}: {}",
                v["message"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| short(&text))
            ))
        }
    }

    async fn email(
        &self,
        ch: &AlertChannel,
        secret: &Secret,
        to: Option<&str>,
        msg: &Message,
    ) -> Result<String, String> {
        let host = field(secret, "host")?;
        let from: Mailbox = field(secret, "from")?
            .parse()
            .map_err(|e| format!("bad from address: {e}"))?;
        let mode = secret.get("tls").map(String::as_str);
        let port: u16 = match secret.get("port") {
            Some(p) => p.parse().map_err(|_| "port is a number".to_string())?,
            None if mode == Some("tls") => 465,
            None => 587,
        };
        let implicit = match mode {
            Some("tls") => true,
            Some("starttls") => false,
            _ => port == 465,
        };
        let mut tls = TlsParameters::builder(host.to_string());
        if let Some(pem) = secret.get("ca_pem").filter(|p| !p.trim().is_empty()) {
            let cert =
                Certificate::from_pem(pem.as_bytes()).map_err(|e| format!("bad ca_pem: {e}"))?;
            tls = tls.add_root_certificate(cert);
        }
        let tls = tls.build().map_err(|e| format!("TLS: {e}"))?;
        let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            .port(port)
            .timeout(Some(Duration::from_millis(self.cfg.timeout_ms.max(1_000))))
            .tls(if implicit {
                Tls::Wrapper(tls)
            } else {
                Tls::Required(tls)
            });
        if let Some(user) = secret.get("username").filter(|u| !u.is_empty()) {
            builder = builder.credentials(Credentials::new(
                user.clone(),
                secret.get("password").cloned().unwrap_or_default(),
            ));
        }
        let transport = builder.build();
        let rcpt = to.unwrap_or(&ch.target);
        let mut email = lettre::Message::builder()
            .from(from)
            .subject(msg.subject.clone());
        let mut any = false;
        for addr in rcpt
            .split([',', ';'])
            .map(str::trim)
            .filter(|a| !a.is_empty())
        {
            let mb: Mailbox = addr
                .parse()
                .map_err(|e| format!("bad recipient {addr}: {e}"))?;
            email = email.to(mb);
            any = true;
        }
        if !any {
            return Err("no recipient address".into());
        }
        let email = email
            .header(lettre::message::header::ContentType::TEXT_PLAIN)
            .body(format!(
                "{}\n\nComb: {}\nEvent: {}\nCell: {}\nServer: {}\nKey: {}\nAt: {}\n",
                msg.text,
                msg.comb,
                msg.event.as_str(),
                msg.cell.as_deref().unwrap_or("-"),
                msg.server.as_deref().unwrap_or("-"),
                msg.key.as_deref().unwrap_or("-"),
                crate::message::utc(msg.at_ms),
            ))
            .map_err(|e| e.to_string())?;
        let resp = transport.send(email).await.map_err(|e| {
            let text = e.to_string();
            match secret.get("password").filter(|p| !p.is_empty()) {
                Some(p) => text.replace(p.as_str(), "***"),
                None => text,
            }
        })?;
        Ok(format!(
            "SMTP {}",
            resp.message().next().map(short).unwrap_or_default()
        )
        .trim()
        .to_string())
    }
}

pub fn sign_webhook(key: &str, now_s: u64, body: &[u8]) -> String {
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(key.as_bytes())
        .expect("HMAC takes keys of any length");
    mac.update(format!("{now_s}.").as_bytes());
    mac.update(body);
    format!("t={now_s},v1={}", hex::encode(mac.finalize().into_bytes()))
}

#[async_trait]
impl Sink for RealSink {
    async fn send(
        &self,
        channel: &AlertChannel,
        secret: &Secret,
        to: Option<&str>,
        msg: &Message,
    ) -> Result<String, String> {
        match channel.kind {
            ChannelKind::Messenger => self.messenger(channel, secret, msg).await,
            ChannelKind::Webhook => self.webhook(channel, secret, msg, msg.at_ms / 1000).await,
            ChannelKind::Telegram => self.telegram(channel, secret, to, msg).await,
            ChannelKind::Sms | ChannelKind::Call => self.twilio(channel, secret, to, msg).await,
            ChannelKind::Email => self.email(channel, secret, to, msg).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_need_tls_except_on_loopback() {
        assert!(check_url("https://bot.example/v1/send", false).is_ok());
        assert!(check_url("http://127.0.0.1:8080/x", false).is_ok());
        assert!(check_url("http://[::1]:8080/x", false).is_ok());
        assert!(check_url("http://localhost/x", false).is_ok());
        assert!(check_url("http://bot.example/x", false).is_err());
        assert!(check_url("http://bot.example/x", true).is_ok());
        assert!(check_url("ftp://bot.example/x", true).is_err());
        assert!(check_url("not a url", true).is_err());
    }

    #[test]
    fn fields_are_checked_per_kind() {
        let s = |pairs: &[(&str, &str)]| -> Secret {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert!(check_fields(ChannelKind::Telegram, &s(&[("token", "t")])).is_ok());
        assert!(check_fields(ChannelKind::Telegram, &s(&[])).is_err());
        assert!(check_fields(ChannelKind::Telegram, &s(&[("token", "t"), ("tokn", "x")])).is_err());
        assert!(check_fields(ChannelKind::Webhook, &s(&[])).is_ok());
        assert!(
            check_fields(
                ChannelKind::Email,
                &s(&[("host", "smtp"), ("from", "a@b.c"), ("tls", "plain")])
            )
            .is_err()
        );
        assert!(
            check_fields(
                ChannelKind::Sms,
                &s(&[("account_sid", "AC1"), ("auth_token", "x"), ("from", "+1")])
            )
            .is_ok()
        );
        assert!(!needs_secret(ChannelKind::Webhook));
        assert!(needs_secret(ChannelKind::Call));
    }

    #[test]
    fn webhook_signatures_cover_time_and_body() {
        let a = sign_webhook("k", 100, b"{}");
        assert!(a.starts_with("t=100,v1="));
        assert_ne!(a, sign_webhook("k", 101, b"{}"));
        assert_ne!(a, sign_webhook("k", 100, b"{ }"));
        assert_ne!(a, sign_webhook("j", 100, b"{}"));
    }
}
