use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum LeaseError {
    #[error("etcd: {0}")]
    Etcd(String),
}

#[async_trait]
pub trait Lease: Send + Sync {
    async fn hold(&self, holder: &str, now_ms: u64) -> Result<bool, LeaseError>;
    async fn holder(&self) -> Result<Option<String>, LeaseError>;
    async fn release(&self, holder: &str) -> Result<(), LeaseError>;
}

#[derive(Clone, Default)]
pub struct LocalLease {
    inner: Arc<Mutex<Option<(String, u64)>>>,
    ttl_ms: u64,
}

impl LocalLease {
    pub fn new(ttl_ms: u64) -> Self {
        Self {
            inner: Arc::default(),
            ttl_ms,
        }
    }
}

#[async_trait]
impl Lease for LocalLease {
    async fn hold(&self, holder: &str, now_ms: u64) -> Result<bool, LeaseError> {
        let mut g = self.inner.lock();
        match g.as_ref() {
            Some((h, until)) if h != holder && *until > now_ms => Ok(false),
            _ => {
                *g = Some((holder.to_string(), now_ms + self.ttl_ms));
                Ok(true)
            }
        }
    }

    async fn holder(&self) -> Result<Option<String>, LeaseError> {
        Ok(self.inner.lock().as_ref().map(|(h, _)| h.clone()))
    }

    async fn release(&self, holder: &str) -> Result<(), LeaseError> {
        let mut g = self.inner.lock();
        if g.as_ref().is_some_and(|(h, _)| h == holder) {
            *g = None;
        }
        Ok(())
    }
}

pub struct EtcdLease {
    http: reqwest::Client,
    endpoints: Vec<String>,
    key: String,
    ttl_s: u64,
    lease: Mutex<Option<String>>,
    cursor: Mutex<usize>,
}

fn b64(s: &str) -> String {
    B64.encode(s.as_bytes())
}

impl EtcdLease {
    pub fn new(endpoints: Vec<String>, cell: &str, ttl_s: u64) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(3))
                .build()
                .expect("http client"),
            endpoints,
            key: format!("/celliary/cell/{cell}/controller"),
            ttl_s,
            lease: Mutex::new(None),
            cursor: Mutex::new(0),
        }
    }

    async fn call(&self, path: &str, body: Value) -> Result<Value, LeaseError> {
        let n = self.endpoints.len().max(1);
        let start = *self.cursor.lock();
        let mut last = String::from("no etcd endpoints");
        for i in 0..n {
            let idx = (start + i) % n;
            let Some(base) = self.endpoints.get(idx) else {
                break;
            };
            let url = format!("{}{}", base.trim_end_matches('/'), path);
            match self.http.post(&url).json(&body).send().await {
                Ok(resp) if resp.status().is_success() => {
                    *self.cursor.lock() = idx;
                    return resp
                        .json::<Value>()
                        .await
                        .map_err(|e| LeaseError::Etcd(e.to_string()));
                }
                Ok(resp) => last = format!("{url}: HTTP {}", resp.status()),
                Err(e) => last = format!("{url}: {e}"),
            }
        }
        Err(LeaseError::Etcd(last))
    }

    async fn grant(&self) -> Result<String, LeaseError> {
        let v = self
            .call("/v3/lease/grant", json!({ "TTL": self.ttl_s }))
            .await?;
        v.get("ID")
            .and_then(|id| {
                id.as_str()
                    .map(str::to_string)
                    .or_else(|| id.as_i64().map(|n| n.to_string()))
            })
            .ok_or_else(|| LeaseError::Etcd(format!("lease grant answered {v}")))
    }

    async fn keepalive(&self, id: &str) -> Result<bool, LeaseError> {
        let v = self
            .call("/v3/lease/keepalive", json!({ "ID": id }))
            .await?;
        let ttl = v
            .pointer("/result/TTL")
            .and_then(|t| {
                t.as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .or_else(|| t.as_i64())
            })
            .unwrap_or(0);
        Ok(ttl > 0)
    }
}

#[async_trait]
impl Lease for EtcdLease {
    async fn hold(&self, holder: &str, _now_ms: u64) -> Result<bool, LeaseError> {
        let current = self.lease.lock().clone();
        if let Some(id) = current
            && self.holder().await?.as_deref() == Some(holder)
            && self.keepalive(&id).await?
        {
            return Ok(true);
        }
        let id = self.grant().await?;
        let txn = json!({
            "compare": [{ "key": b64(&self.key), "result": "EQUAL", "target": "CREATE", "create_revision": "0" }],
            "success": [{ "requestPut": { "key": b64(&self.key), "value": b64(holder), "lease": id } }],
            "failure": [{ "requestRange": { "key": b64(&self.key) } }]
        });
        let v = self.call("/v3/kv/txn", txn).await?;
        let won = v.get("succeeded").and_then(Value::as_bool).unwrap_or(false);
        if won {
            *self.lease.lock() = Some(id);
            return Ok(true);
        }
        Ok(self.holder().await?.as_deref() == Some(holder))
    }

    async fn holder(&self) -> Result<Option<String>, LeaseError> {
        let v = self
            .call("/v3/kv/range", json!({ "key": b64(&self.key) }))
            .await?;
        let value = v
            .pointer("/kvs/0/value")
            .and_then(Value::as_str)
            .and_then(|s| B64.decode(s).ok())
            .and_then(|b| String::from_utf8(b).ok());
        Ok(value)
    }

    async fn release(&self, holder: &str) -> Result<(), LeaseError> {
        let Some(id) = self.lease.lock().clone() else {
            return Ok(());
        };
        if self.holder().await?.as_deref() == Some(holder) {
            self.call("/v3/lease/revoke", json!({ "ID": id })).await?;
        }
        *self.lease.lock() = None;
        Ok(())
    }
}

pub fn local_leases() -> Arc<Mutex<BTreeMap<String, LocalLease>>> {
    Arc::default()
}
