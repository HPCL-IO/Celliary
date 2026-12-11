use async_trait::async_trait;
use parking_lot::Mutex;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

pub const KV_MOUNT: &str = "celliary";
pub const AGENT_POLICY: &str = "celliary-agent";
pub const POLICY_HCL: &str = "path \"celliary/*\" {\n  capabilities = [\"create\", \"read\", \"update\", \"delete\", \"list\"]\n}\n";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealStatus {
    #[serde(default)]
    pub initialized: bool,
    #[serde(default)]
    pub sealed: bool,
    #[serde(default)]
    pub t: u32,
    #[serde(default)]
    pub n: u32,
    #[serde(default)]
    pub progress: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitResult {
    pub keys: Vec<String>,
    pub root_token: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rekeyed {
    pub keys: Vec<String>,
    pub verify_nonce: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvEntry {
    pub version: u64,
    pub data: BTreeMap<String, String>,
}

#[async_trait]
pub trait Bao: Send + Sync {
    async fn status(&self) -> Result<SealStatus, String>;
    async fn init(&self, shares: u8, threshold: u8) -> Result<InitResult, String>;
    async fn unseal(&self, key: &str) -> Result<SealStatus, String>;
    async fn unseal_reset(&self) -> Result<(), String>;
    async fn join(&self, leader_api: &str, leader_ca: &str) -> Result<bool, String>;
    async fn setup(&self, root: &str) -> Result<(), String>;
    async fn create_token(&self, root: &str) -> Result<String, String>;
    async fn renew(&self, token: &str) -> Result<(), String>;
    async fn revoke_self(&self, token: &str) -> Result<(), String>;
    async fn kv_read(&self, token: &str, path: &str) -> Result<Option<KvEntry>, String>;
    async fn kv_write(
        &self,
        token: &str,
        path: &str,
        data: &BTreeMap<String, String>,
    ) -> Result<u64, String>;
    async fn kv_delete(&self, token: &str, path: &str) -> Result<(), String>;
    async fn kv_list(&self, token: &str, dir: &str) -> Result<Vec<String>, String>;
    async fn rekey(&self, shares: u8, threshold: u8, keys: &[String]) -> Result<Rekeyed, String>;
    async fn rekey_verify(&self, nonce: &str, keys: &[String]) -> Result<(), String>;
    async fn rekey_cancel(&self) -> Result<(), String>;
    async fn raft_peers(&self, token: &str) -> Result<Vec<String>, String>;
    async fn raft_remove(&self, token: &str, peer: &str) -> Result<(), String>;
}

pub struct HttpBao {
    base: String,
    http: reqwest::Client,
}

impl HttpBao {
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .connect_timeout(Duration::from_secs(3))
                .build()
                .expect("HTTP client builds"),
        }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Result<(u16, Value), String> {
        let mut req = self.http.request(
            method,
            format!("{}/v1/{}", self.base, path.trim_start_matches('/')),
        );
        if let Some(t) = token {
            req = req.header("X-Vault-Token", t);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("OpenBao at {} does not answer: {e}", self.base))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| e.to_string())?;
        let value = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        Ok((status, value))
    }

    async fn ok(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let (status, value) = self.call(method, path, token, body).await?;
        if (200..300).contains(&status) {
            Ok(value)
        } else {
            Err(format!("OpenBao {path}: {status} {}", errors(&value)))
        }
    }
}

fn errors(v: &Value) -> String {
    match v.get("errors").and_then(Value::as_array) {
        Some(list) => list
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("; "),
        None => v.to_string(),
    }
}

fn strings(v: &Value) -> BTreeMap<String, String> {
    v.as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string()),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn kv_path(path: &str) -> String {
    path.trim_matches('/').to_string()
}

pub fn url_path(path: &str) -> String {
    kv_path(path)
        .split('/')
        .map(|seg| {
            seg.bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[async_trait]
impl Bao for HttpBao {
    async fn status(&self) -> Result<SealStatus, String> {
        let v = self.ok(Method::GET, "sys/seal-status", None, None).await?;
        serde_json::from_value(v).map_err(|e| e.to_string())
    }

    async fn init(&self, shares: u8, threshold: u8) -> Result<InitResult, String> {
        let v = self
            .ok(
                Method::PUT,
                "sys/init",
                None,
                Some(json!({ "secret_shares": shares, "secret_threshold": threshold })),
            )
            .await?;
        let keys = v["keys_base64"]
            .as_array()
            .ok_or("OpenBao returned no keys")?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let root_token = v["root_token"]
            .as_str()
            .ok_or("OpenBao returned no root token")?
            .to_string();
        Ok(InitResult { keys, root_token })
    }

    async fn unseal(&self, key: &str) -> Result<SealStatus, String> {
        let v = self
            .ok(Method::PUT, "sys/unseal", None, Some(json!({ "key": key })))
            .await?;
        serde_json::from_value(v).map_err(|e| e.to_string())
    }

    async fn unseal_reset(&self) -> Result<(), String> {
        self.ok(
            Method::PUT,
            "sys/unseal",
            None,
            Some(json!({ "reset": true })),
        )
        .await
        .map(|_| ())
    }

    async fn join(&self, leader_api: &str, leader_ca: &str) -> Result<bool, String> {
        let v = self
            .ok(
                Method::POST,
                "sys/storage/raft/join",
                None,
                Some(json!({ "leader_api_addr": leader_api, "leader_ca_cert": leader_ca })),
            )
            .await?;
        Ok(v["joined"].as_bool().unwrap_or(false))
    }

    async fn setup(&self, root: &str) -> Result<(), String> {
        let mounts = self.ok(Method::GET, "sys/mounts", Some(root), None).await?;
        let mounted = mounts.get(format!("{KV_MOUNT}/")).is_some()
            || mounts["data"].get(format!("{KV_MOUNT}/")).is_some();
        if !mounted {
            self.ok(
                Method::POST,
                &format!("sys/mounts/{KV_MOUNT}"),
                Some(root),
                Some(json!({ "type": "kv", "options": { "version": "2" } })),
            )
            .await?;
        }
        self.ok(
            Method::POST,
            &format!("{KV_MOUNT}/config"),
            Some(root),
            Some(json!({ "max_versions": 5 })),
        )
        .await?;
        self.ok(
            Method::PUT,
            &format!("sys/policies/acl/{AGENT_POLICY}"),
            Some(root),
            Some(json!({ "policy": POLICY_HCL })),
        )
        .await?;
        Ok(())
    }

    async fn create_token(&self, root: &str) -> Result<String, String> {
        let v = self
            .ok(
                Method::POST,
                "auth/token/create",
                Some(root),
                Some(json!({
                    "policies": [AGENT_POLICY],
                    "period": "24h",
                    "renewable": true,
                    "display_name": "celliary-agent",
                })),
            )
            .await?;
        v["auth"]["client_token"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "OpenBao returned no token".to_string())
    }

    async fn renew(&self, token: &str) -> Result<(), String> {
        self.ok(
            Method::POST,
            "auth/token/renew-self",
            Some(token),
            Some(json!({})),
        )
        .await
        .map(|_| ())
    }

    async fn revoke_self(&self, token: &str) -> Result<(), String> {
        self.ok(
            Method::POST,
            "auth/token/revoke-self",
            Some(token),
            Some(json!({})),
        )
        .await
        .map(|_| ())
    }

    async fn kv_read(&self, token: &str, path: &str) -> Result<Option<KvEntry>, String> {
        let (status, v) = self
            .call(
                Method::GET,
                &format!("{KV_MOUNT}/data/{}", url_path(path)),
                Some(token),
                None,
            )
            .await?;
        match status {
            404 => Ok(None),
            200 => {
                if v["data"]["data"].is_null() {
                    return Ok(None);
                }
                Ok(Some(KvEntry {
                    version: v["data"]["metadata"]["version"].as_u64().unwrap_or(0),
                    data: strings(&v["data"]["data"]),
                }))
            }
            s => Err(format!("OpenBao read {path}: {s} {}", errors(&v))),
        }
    }

    async fn kv_write(
        &self,
        token: &str,
        path: &str,
        data: &BTreeMap<String, String>,
    ) -> Result<u64, String> {
        let v = self
            .ok(
                Method::POST,
                &format!("{KV_MOUNT}/data/{}", url_path(path)),
                Some(token),
                Some(json!({ "data": data })),
            )
            .await?;
        Ok(v["data"]["version"].as_u64().unwrap_or(0))
    }

    async fn kv_delete(&self, token: &str, path: &str) -> Result<(), String> {
        let (status, v) = self
            .call(
                Method::DELETE,
                &format!("{KV_MOUNT}/metadata/{}", url_path(path)),
                Some(token),
                None,
            )
            .await?;
        if (200..300).contains(&status) || status == 404 {
            Ok(())
        } else {
            Err(format!("OpenBao delete {path}: {status} {}", errors(&v)))
        }
    }

    async fn kv_list(&self, token: &str, dir: &str) -> Result<Vec<String>, String> {
        let dir = url_path(dir);
        let (status, v) = self
            .call(
                Method::from_bytes(b"LIST").expect("LIST is a method"),
                &format!("{KV_MOUNT}/metadata/{dir}"),
                Some(token),
                None,
            )
            .await?;
        match status {
            404 => Ok(Vec::new()),
            200 => Ok(v["data"]["keys"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()),
            s => Err(format!("OpenBao list {dir}: {s} {}", errors(&v))),
        }
    }

    async fn rekey(&self, shares: u8, threshold: u8, keys: &[String]) -> Result<Rekeyed, String> {
        self.rekey_cancel().await?;
        let v = self
            .ok(
                Method::PUT,
                "sys/rekey/init",
                None,
                Some(json!({
                    "secret_shares": shares,
                    "secret_threshold": threshold,
                    "require_verification": true,
                })),
            )
            .await?;
        let nonce = v["nonce"]
            .as_str()
            .ok_or("OpenBao started no rekey")?
            .to_string();
        for key in keys {
            let v = match self
                .ok(
                    Method::PUT,
                    "sys/rekey/update",
                    None,
                    Some(json!({ "key": key, "nonce": nonce })),
                )
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    let _ = self.rekey_cancel().await;
                    return Err(e);
                }
            };
            if v["complete"].as_bool() == Some(true) {
                let keys: Vec<String> = v["keys_base64"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let verify_nonce = v["verification_nonce"]
                    .as_str()
                    .ok_or("OpenBao asked for no verification")?
                    .to_string();
                if keys.len() != usize::from(shares) {
                    let _ = self.rekey_cancel().await;
                    return Err(format!("OpenBao returned {} new shares", keys.len()));
                }
                return Ok(Rekeyed { keys, verify_nonce });
            }
        }
        let _ = self.rekey_cancel().await;
        Err("OpenBao wants more unseal shares to rekey".into())
    }

    async fn rekey_verify(&self, nonce: &str, keys: &[String]) -> Result<(), String> {
        for key in keys {
            let v = self
                .ok(
                    Method::PUT,
                    "sys/rekey/verify",
                    None,
                    Some(json!({ "key": key, "nonce": nonce })),
                )
                .await?;
            if v["complete"].as_bool() == Some(true) {
                return Ok(());
            }
        }
        Err("OpenBao did not confirm the new shares".into())
    }

    async fn rekey_cancel(&self) -> Result<(), String> {
        let (status, v) = self
            .call(Method::DELETE, "sys/rekey/init", None, None)
            .await?;
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(format!("OpenBao rekey cancel: {status} {}", errors(&v)))
        }
    }

    async fn raft_peers(&self, token: &str) -> Result<Vec<String>, String> {
        let v = self
            .ok(
                Method::GET,
                "sys/storage/raft/configuration",
                Some(token),
                None,
            )
            .await?;
        Ok(v["data"]["config"]["servers"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| s["node_id"].as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn raft_remove(&self, token: &str, peer: &str) -> Result<(), String> {
        self.ok(
            Method::POST,
            "sys/storage/raft/remove-peer",
            Some(token),
            Some(json!({ "server_id": peer })),
        )
        .await
        .map(|_| ())
    }
}

#[derive(Default)]
struct SimInner {
    initialized: bool,
    sealed: bool,
    keys: Vec<String>,
    submitted: BTreeSet<String>,
    joined: Option<String>,
    root: Option<String>,
    tokens: BTreeSet<String>,
    kv: BTreeMap<String, KvEntry>,
    pending: Option<(String, Vec<String>)>,
}

pub struct SimBao {
    inner: Mutex<SimInner>,
}

impl Default for SimBao {
    fn default() -> Self {
        Self::new()
    }
}

impl SimBao {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SimInner {
                sealed: true,
                ..SimInner::default()
            }),
        }
    }

    pub fn restart(&self) {
        let mut i = self.inner.lock();
        i.sealed = true;
        i.submitted.clear();
    }

    pub fn joined(&self) -> Option<String> {
        self.inner.lock().joined.clone()
    }

    fn status_of(i: &SimInner) -> SealStatus {
        SealStatus {
            initialized: i.initialized,
            sealed: i.sealed,
            t: 2,
            n: 3,
            progress: i.submitted.len() as u32,
        }
    }

    fn check(&self, token: &str) -> Result<(), String> {
        let i = self.inner.lock();
        if i.sealed {
            return Err("OpenBao is sealed".into());
        }
        if i.tokens.contains(token) || i.root.as_deref() == Some(token) || i.joined.is_some() {
            Ok(())
        } else {
            Err("permission denied".into())
        }
    }
}

fn random_token(prefix: &str) -> String {
    let mut b = [0u8; 18];
    rand::fill(&mut b);
    format!("{prefix}{}", hex::encode(b))
}

#[async_trait]
impl Bao for SimBao {
    async fn status(&self) -> Result<SealStatus, String> {
        Ok(Self::status_of(&self.inner.lock()))
    }

    async fn init(&self, shares: u8, threshold: u8) -> Result<InitResult, String> {
        let mut i = self.inner.lock();
        if i.initialized {
            return Err("already initialized".into());
        }
        if threshold < 1 || threshold > shares {
            return Err("bad threshold".into());
        }
        i.initialized = true;
        i.keys = (0..shares).map(|_| random_token("k")).collect();
        let root = random_token("s.");
        i.root = Some(root.clone());
        Ok(InitResult {
            keys: i.keys.clone(),
            root_token: root,
        })
    }

    async fn unseal(&self, key: &str) -> Result<SealStatus, String> {
        let mut i = self.inner.lock();
        if !i.initialized {
            return Err("not initialized".into());
        }
        if !i.keys.is_empty() && !i.keys.iter().any(|k| k == key) {
            return Err("invalid key".into());
        }
        if key.is_empty() {
            return Err("empty key".into());
        }
        i.submitted.insert(key.to_string());
        if i.submitted.len() >= 2 {
            i.sealed = false;
            i.submitted.clear();
        }
        Ok(Self::status_of(&i))
    }

    async fn unseal_reset(&self) -> Result<(), String> {
        self.inner.lock().submitted.clear();
        Ok(())
    }

    async fn join(&self, leader_api: &str, leader_ca: &str) -> Result<bool, String> {
        if leader_ca.is_empty() {
            return Err("no CA".into());
        }
        let mut i = self.inner.lock();
        i.initialized = true;
        i.sealed = true;
        i.joined = Some(leader_api.to_string());
        Ok(true)
    }

    async fn setup(&self, root: &str) -> Result<(), String> {
        self.check(root)
    }

    async fn create_token(&self, root: &str) -> Result<String, String> {
        self.check(root)?;
        let t = random_token("s.");
        self.inner.lock().tokens.insert(t.clone());
        Ok(t)
    }

    async fn renew(&self, token: &str) -> Result<(), String> {
        self.check(token)
    }

    async fn revoke_self(&self, token: &str) -> Result<(), String> {
        self.inner.lock().tokens.remove(token);
        Ok(())
    }

    async fn kv_read(&self, token: &str, path: &str) -> Result<Option<KvEntry>, String> {
        self.check(token)?;
        Ok(self.inner.lock().kv.get(&kv_path(path)).cloned())
    }

    async fn kv_write(
        &self,
        token: &str,
        path: &str,
        data: &BTreeMap<String, String>,
    ) -> Result<u64, String> {
        self.check(token)?;
        let mut i = self.inner.lock();
        let key = kv_path(path);
        let version = i.kv.get(&key).map(|e| e.version + 1).unwrap_or(1);
        i.kv.insert(
            key,
            KvEntry {
                version,
                data: data.clone(),
            },
        );
        Ok(version)
    }

    async fn kv_delete(&self, token: &str, path: &str) -> Result<(), String> {
        self.check(token)?;
        self.inner.lock().kv.remove(&kv_path(path));
        Ok(())
    }

    async fn kv_list(&self, token: &str, dir: &str) -> Result<Vec<String>, String> {
        self.check(token)?;
        let dir = kv_path(dir);
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut out = BTreeSet::new();
        for k in self.inner.lock().kv.keys() {
            if let Some(rest) = k.strip_prefix(&prefix) {
                match rest.split_once('/') {
                    Some((d, _)) => out.insert(format!("{d}/")),
                    None => out.insert(rest.to_string()),
                };
            }
        }
        Ok(out.into_iter().collect())
    }

    async fn rekey(&self, shares: u8, threshold: u8, keys: &[String]) -> Result<Rekeyed, String> {
        let mut i = self.inner.lock();
        if i.sealed {
            return Err("OpenBao is sealed".into());
        }
        if threshold < 1 || threshold > shares {
            return Err("bad threshold".into());
        }
        let good: BTreeSet<&String> = keys.iter().filter(|k| i.keys.contains(k)).collect();
        if good.len() < 2 {
            return Err("OpenBao wants more unseal shares to rekey".into());
        }
        let fresh: Vec<String> = (0..shares).map(|_| random_token("k")).collect();
        let nonce = random_token("n");
        i.pending = Some((nonce.clone(), fresh.clone()));
        Ok(Rekeyed {
            keys: fresh,
            verify_nonce: nonce,
        })
    }

    async fn rekey_verify(&self, nonce: &str, keys: &[String]) -> Result<(), String> {
        let mut i = self.inner.lock();
        let Some((want, fresh)) = i.pending.clone() else {
            return Err("no rekey to verify".into());
        };
        if want != nonce || keys.iter().filter(|k| fresh.contains(k)).count() < 2 {
            return Err("OpenBao did not confirm the new shares".into());
        }
        i.keys = fresh;
        i.pending = None;
        Ok(())
    }

    async fn rekey_cancel(&self) -> Result<(), String> {
        self.inner.lock().pending = None;
        Ok(())
    }

    async fn raft_peers(&self, token: &str) -> Result<Vec<String>, String> {
        self.check(token)?;
        Ok(Vec::new())
    }

    async fn raft_remove(&self, token: &str, _peer: &str) -> Result<(), String> {
        self.check(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sim_bao_needs_two_shares_and_a_token() {
        let b = SimBao::new();
        let init = b.init(3, 2).await.unwrap();
        assert_eq!(init.keys.len(), 3);
        assert!(b.status().await.unwrap().sealed);
        assert!(b.unseal("nope").await.is_err());
        assert!(b.unseal(&init.keys[0]).await.unwrap().sealed);
        assert!(!b.unseal(&init.keys[2]).await.unwrap().sealed);
        let t = b.create_token(&init.root_token).await.unwrap();
        let mut d = BTreeMap::new();
        d.insert("value".to_string(), "x".to_string());
        assert_eq!(b.kv_write(&t, "app/a/b", &d).await.unwrap(), 1);
        assert_eq!(b.kv_write(&t, "app/a/c", &d).await.unwrap(), 1);
        assert_eq!(b.kv_list(&t, "app").await.unwrap(), ["a/"]);
        assert_eq!(b.kv_list(&t, "app/a").await.unwrap(), ["b", "c"]);
        assert_eq!(b.kv_read(&t, "app/a/b").await.unwrap().unwrap().version, 1);
        assert!(b.kv_read("bad", "app/a/b").await.is_err());
        b.restart();
        assert!(b.kv_read(&t, "app/a/b").await.is_err());
    }
}
