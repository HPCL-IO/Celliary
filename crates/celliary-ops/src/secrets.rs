use crate::seal::{open_with, seal_to};
use crate::sink::Secret;
use celliary_core::crypto::KeyPair;
use celliary_core::*;
use celliary_duty::SecretStore;
use serde::{Deserialize, Serialize};

pub const PREFIX: &str = "ops/channels/";
pub const VERSION_FIELD: &str = "_version";

pub fn default_path(channel: &ObjectId) -> String {
    format!("{PREFIX}{channel}")
}

pub fn secret_ref(channel: &ObjectId, version: &str) -> String {
    format!("{}#{version}", default_path(channel))
}

pub fn wanted(ch: &AlertChannel) -> (String, Option<String>) {
    match ch.secret_ref.as_deref() {
        Some(r) => match r.split_once('#') {
            Some((path, v)) => (path.to_string(), Some(v.to_string())),
            None => (r.to_string(), None),
        },
        None => (default_path(&ch.id), None),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Set,
    Missing,
    Outdated,
    NotNeeded,
}

pub fn status_of(ch: &AlertChannel, held: Option<&Secret>) -> Status {
    let (_, version) = wanted(ch);
    match held {
        None if ch.secret_ref.is_none() && !crate::sink::needs_secret(ch.kind) => Status::NotNeeded,
        None => Status::Missing,
        Some(s) => match version {
            Some(v) if s.get(VERSION_FIELD) != Some(&v) => Status::Outdated,
            _ => Status::Set,
        },
    }
}

pub fn strip(mut s: Secret) -> Secret {
    s.retain(|k, _| !k.starts_with('_'));
    s
}

pub async fn read(store: &dyn SecretStore, ch: &AlertChannel) -> Result<Option<Secret>, String> {
    store.read(&wanted(ch).0).await
}

pub async fn write(
    store: &dyn SecretStore,
    channel: &ObjectId,
    version: &str,
    fields: &Secret,
) -> Result<(), String> {
    let mut data = strip(fields.clone());
    data.insert(VERSION_FIELD.into(), version.to_string());
    store.write(&default_path(channel), &data).await.map(|_| ())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Put {
    pub channel: ObjectId,
    pub version: String,
    pub sealed: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pull {
    pub channel: ObjectId,
    pub version: String,
}

fn context(channel: &ObjectId, version: &str) -> Vec<u8> {
    format!("ops-channel-secret\n{channel}\n{version}").into_bytes()
}

pub fn seal_for(
    public_b64: &str,
    channel: &ObjectId,
    version: &str,
    fields: &Secret,
) -> Result<Put, String> {
    let plain = serde_json::to_vec(&strip(fields.clone())).map_err(|e| e.to_string())?;
    Ok(Put {
        channel: channel.clone(),
        version: version.to_string(),
        sealed: seal_to(public_b64, &plain, &context(channel, version))?,
    })
}

pub fn open_put(key: &KeyPair, put: &Put) -> Result<Secret, String> {
    let plain = open_with(key, &put.sealed, &context(&put.channel, &put.version))?;
    serde_json::from_slice(&plain).map_err(|e| e.to_string())
}

pub fn valid_version(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 80
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn peers(state: &CombState, me: &ServerId, cell: &CellId) -> Vec<ServerInfo> {
    let mut list: Vec<ServerInfo> = state
        .servers
        .values()
        .filter(|s| &s.id != me && s.state == ServerState::Active && s.has(Role::Voter))
        .cloned()
        .collect();
    list.sort_by_key(|s| (&s.cell != cell, s.id.clone()));
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_carry_a_version() {
        let id = ObjectId::new("ch-1").unwrap();
        let mut ch = AlertChannel {
            id: id.clone(),
            kind: ChannelKind::Telegram,
            name: "ops".into(),
            target: "-100".into(),
            secret_ref: None,
            min_severity: Severity::Warning,
            enabled: true,
        };
        assert_eq!(wanted(&ch), ("ops/channels/ch-1".into(), None));
        assert_eq!(status_of(&ch, None), Status::Missing);
        ch.secret_ref = Some(secret_ref(&id, "v2"));
        assert_eq!(wanted(&ch).1.as_deref(), Some("v2"));
        let mut held = Secret::new();
        held.insert("token".into(), "x".into());
        held.insert(VERSION_FIELD.into(), "v1".into());
        assert_eq!(status_of(&ch, Some(&held)), Status::Outdated);
        held.insert(VERSION_FIELD.into(), "v2".into());
        assert_eq!(status_of(&ch, Some(&held)), Status::Set);
        assert_eq!(strip(held).len(), 1);
        ch.kind = ChannelKind::Webhook;
        ch.secret_ref = None;
        assert_eq!(status_of(&ch, None), Status::NotNeeded);
        assert!(valid_version("sv-0193"));
        assert!(!valid_version("a#b"));
    }

    #[test]
    fn sealed_puts_open_for_the_recipient() {
        let key = KeyPair::generate();
        let id = ObjectId::new("ch-1").unwrap();
        let mut fields = Secret::new();
        fields.insert("token".into(), "abc".into());
        let put = seal_for(&key.public_b64(), &id, "v1", &fields).unwrap();
        assert!(!put.sealed.contains("abc"));
        assert_eq!(open_put(&key, &put).unwrap(), fields);
        let mut tampered = put.clone();
        tampered.version = "v2".into();
        assert!(open_put(&key, &tampered).is_err());
    }
}
