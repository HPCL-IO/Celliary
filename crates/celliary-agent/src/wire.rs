use celliary_core::crypto::{KeyPair, verify_b64};
use celliary_core::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_SKEW_MS: u64 = 120_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Call {
    Sync,
    Report,
    Reports,
    Ping,
    Duty,
}

impl Call {
    pub const ALL: [Call; 5] = [
        Call::Sync,
        Call::Report,
        Call::Reports,
        Call::Ping,
        Call::Duty,
    ];

    pub fn path(self) -> &'static str {
        match self {
            Call::Sync => "/agent/v1/sync",
            Call::Report => "/agent/v1/report",
            Call::Reports => "/agent/v1/reports",
            Call::Ping => "/agent/v1/ping",
            Call::Duty => "/agent/v1/duty",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub call: Call,
    pub from: ServerId,
    pub at_ms: u64,
    pub body: Vec<u8>,
    pub sig: String,
}

fn message(call: Call, from: &ServerId, at_ms: u64, body: &[u8]) -> Vec<u8> {
    let digest = hex::encode(Sha256::digest(body));
    format!(
        "celliary-node-v1\n{from}\n{at_ms}\n{}\n{digest}",
        call.path()
    )
    .into_bytes()
}

impl Envelope {
    pub fn seal<T: Serialize>(
        call: Call,
        from: &ServerId,
        key: &KeyPair,
        at_ms: u64,
        body: &T,
    ) -> Self {
        let body = serde_json::to_vec(body).expect("request bodies serialize");
        let sig = key.sign_b64(&message(call, from, at_ms, &body));
        Self {
            call,
            from: from.clone(),
            at_ms,
            body,
            sig,
        }
    }

    pub fn open<'s>(&self, state: &'s CombState, now_ms: u64) -> Result<&'s ServerInfo, NodeError> {
        let info = state
            .servers
            .get(&self.from)
            .ok_or_else(|| NodeError::Unknown(self.from.clone()))?;
        if info.state == ServerState::Removed {
            return Err(NodeError::Forbidden(format!(
                "{} was removed from the comb",
                self.from
            )));
        }
        if self.at_ms.abs_diff(now_ms) > MAX_SKEW_MS {
            return Err(NodeError::Forbidden(format!(
                "request time is {} ms away from ours",
                self.at_ms.abs_diff(now_ms)
            )));
        }
        verify_b64(
            &info.public_key,
            &message(self.call, &self.from, self.at_ms, &self.body),
            &self.sig,
        )
        .map_err(|_| NodeError::Forbidden("bad signature".into()))?;
        Ok(info)
    }

    pub fn parse<T: for<'de> Deserialize<'de>>(&self) -> Result<T, NodeError> {
        serde_json::from_slice(&self.body).map_err(|e| NodeError::BadRequest(e.to_string()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportsQuery {
    pub cell: CellId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pong {
    pub server: ServerId,
    pub cell: CellId,
    pub wall_ms: u64,
    pub version: String,
    pub entries: usize,
}

#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum NodeError {
    #[error("unknown server {0}")]
    Unknown(ServerId),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("unreachable: {0}")]
    Unreachable(String),
    #[error("internal: {0}")]
    Internal(String),
}

impl NodeError {
    pub fn status(&self) -> u16 {
        match self {
            NodeError::Unknown(_) => 401,
            NodeError::Forbidden(_) => 403,
            NodeError::BadRequest(_) => 400,
            NodeError::NotFound(_) => 404,
            NodeError::Unreachable(_) => 502,
            NodeError::Internal(_) => 500,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            NodeError::Unknown(_) => "unknown_server",
            NodeError::Forbidden(_) => "forbidden",
            NodeError::BadRequest(_) => "bad_request",
            NodeError::NotFound(_) => "not_found",
            NodeError::Unreachable(_) => "unreachable",
            NodeError::Internal(_) => "internal",
        }
    }
}

pub fn peer_url(address: &str, default_port: u16) -> String {
    let base = address.trim_end_matches('/');
    let with_scheme = if base.starts_with("http://") || base.starts_with("https://") {
        base.to_string()
    } else {
        format!("http://{base}")
    };
    let host = with_scheme
        .split_once("://")
        .map(|(_, h)| h)
        .unwrap_or(&with_scheme);
    let has_port = match host.rsplit_once(':') {
        Some((h, p)) => {
            !h.ends_with(':') && p.parse::<u16>().is_ok() && (!h.contains(':') || h.ends_with(']'))
        }
        None => false,
    };
    if has_port {
        with_scheme
    } else if host.contains(':') && !host.starts_with('[') {
        format!(
            "{}[{host}]:{default_port}",
            &with_scheme[..with_scheme.len() - host.len()]
        )
    } else {
        format!("{with_scheme}:{default_port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;

    #[test]
    fn urls_get_a_scheme_and_port() {
        assert_eq!(peer_url("10.0.0.1", 7401), "http://10.0.0.1:7401");
        assert_eq!(peer_url("10.0.0.1:9000", 7401), "http://10.0.0.1:9000");
        assert_eq!(
            peer_url("https://a.example", 7401),
            "https://a.example:7401"
        );
        assert_eq!(peer_url("2001:db8::1", 7401), "http://[2001:db8::1]:7401");
        assert_eq!(
            peer_url("[2001:db8::1]:9000", 7401),
            "http://[2001:db8::1]:9000"
        );
    }

    #[test]
    fn envelopes_are_bound_to_sender_call_time_and_body() {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        let state = f.state();
        let key = f.keys[&mad[0]].clone();
        let now = 1_000_000;
        let env = Envelope::seal(Call::Ping, &mad[0], &key, now, &());
        assert!(env.open(&state, now).is_ok());
        assert!(matches!(
            env.open(&state, now + MAX_SKEW_MS + 1),
            Err(NodeError::Forbidden(_))
        ));
        let mut wrong = env.clone();
        wrong.call = Call::Sync;
        assert!(wrong.open(&state, now).is_err());
        let mut body = env.clone();
        body.body = b"{}".to_vec();
        assert!(body.open(&state, now).is_err());
        let mut other = env.clone();
        other.from = mad[1].clone();
        assert!(other.open(&state, now).is_err());
        let mut stranger = env;
        stranger.from = ServerId::new("nobody").unwrap();
        assert!(matches!(
            stranger.open(&state, now),
            Err(NodeError::Unknown(_))
        ));
    }
}
