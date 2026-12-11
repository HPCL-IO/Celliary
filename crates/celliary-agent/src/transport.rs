use crate::wire::{Envelope, NodeError};
use async_trait::async_trait;
use std::time::Duration;

#[async_trait]
pub trait Transport: Send + Sync {
    async fn call(&self, address: &str, envelope: Envelope) -> Result<Vec<u8>, NodeError>;
}

pub struct HttpTransport {
    client: reqwest::Client,
    default_port: u16,
}

impl HttpTransport {
    pub fn new(default_port: u16, timeout: Duration) -> Self {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout)
            .build()
            .expect("http client");
        Self {
            client,
            default_port,
        }
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn call(&self, address: &str, envelope: Envelope) -> Result<Vec<u8>, NodeError> {
        let url = format!(
            "{}{}",
            crate::wire::peer_url(address, self.default_port),
            envelope.call.path()
        );
        let resp = self
            .client
            .post(url)
            .header("content-type", "application/json")
            .header("x-celliary-from", envelope.from.as_str())
            .header("x-celliary-at", envelope.at_ms.to_string())
            .header("x-celliary-sig", envelope.sig)
            .body(envelope.body)
            .send()
            .await
            .map_err(|e| NodeError::Unreachable(e.to_string()))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| NodeError::Unreachable(e.to_string()))?;
        if status.is_success() {
            return Ok(bytes.to_vec());
        }
        let message = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| {
                v.get("message")
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| status.to_string());
        Err(match status.as_u16() {
            400 => NodeError::BadRequest(message),
            401 | 403 => NodeError::Forbidden(message),
            404 => NodeError::NotFound(message),
            500 => NodeError::Internal(message),
            _ => NodeError::Unreachable(message),
        })
    }
}
