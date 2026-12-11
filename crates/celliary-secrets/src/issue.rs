use crate::acme::{Challenge, Method, Publisher};
use crate::certs::CertRecord;
use crate::dns::Cloudflare;
use crate::names::{domain_cells, entry_servers, public_domains};
use crate::store::DUTY;
use async_trait::async_trait;
use celliary_cell::Placement;
use celliary_core::*;
use celliary_duty::NodeHandle;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const CHALLENGE_CALL: &str = "challenge";
pub const CHALLENGE_TTL_MS: u64 = 20 * 60_000;
pub const RENEW_BEFORE_MS: u64 = 30 * 86_400_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WantedCert {
    pub domain: String,
    pub mode: CertMode,
    pub cells: BTreeSet<CellId>,
}

pub fn default_mode(domain: &str) -> CertMode {
    if domain.starts_with("*.") {
        CertMode::AcmeDns
    } else {
        CertMode::AcmeHttp
    }
}

fn covered_by_configured_wildcard(state: &CombState, domain: &str) -> bool {
    match crate::edge::wildcard_of(domain) {
        Some(w) => state.certs.contains_key(&w) && !state.certs.contains_key(domain),
        None => false,
    }
}

pub fn wanted_certs(state: &CombState, placement: &Placement) -> Vec<WantedCert> {
    domain_cells(state, placement, &public_domains(state))
        .into_iter()
        .filter(|(domain, _)| !covered_by_configured_wildcard(state, domain))
        .map(|(domain, cells)| WantedCert {
            mode: state
                .certs
                .get(&domain)
                .cloned()
                .unwrap_or_else(|| default_mode(&domain)),
            domain,
            cells,
        })
        .collect()
}

pub fn renew_due(record: Option<&CertRecord>, now_ms: u64, rotate_after_ms: u64) -> bool {
    match record {
        None => true,
        Some(r) => {
            r.not_after_ms.saturating_sub(now_ms) < RENEW_BEFORE_MS
                || (r.source == "acme" && r.issued_ms < rotate_after_ms)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ChallengeCall {
    Put {
        domain: String,
        challenge: Challenge,
    },
    Delete {
        domain: String,
        challenge: Challenge,
    },
}

#[derive(Default)]
pub struct Challenges {
    http: Mutex<BTreeMap<String, (String, u64)>>,
    txt: Mutex<BTreeMap<(String, String), u64>>,
}

impl Challenges {
    pub fn put(&self, c: &Challenge, now_ms: u64) {
        let until = now_ms + CHALLENGE_TTL_MS;
        match c {
            Challenge::Http { token, key_auth } => {
                self.http
                    .lock()
                    .insert(token.clone(), (key_auth.clone(), until));
            }
            Challenge::Dns { name, value } => {
                self.txt
                    .lock()
                    .insert((name.to_ascii_lowercase(), value.clone()), until);
            }
        }
    }

    pub fn delete(&self, c: &Challenge) {
        match c {
            Challenge::Http { token, .. } => {
                self.http.lock().remove(token);
            }
            Challenge::Dns { name, value } => {
                self.txt
                    .lock()
                    .remove(&(name.to_ascii_lowercase(), value.clone()));
            }
        }
    }

    pub fn http(&self, token: &str, now_ms: u64) -> Option<String> {
        let mut m = self.http.lock();
        m.retain(|_, (_, until)| *until > now_ms);
        m.get(token).map(|(k, _)| k.clone())
    }

    pub fn txt(&self, now_ms: u64) -> Vec<(String, String)> {
        let mut m = self.txt.lock();
        m.retain(|_, until| *until > now_ms);
        m.keys().cloned().collect()
    }
}

pub fn valid_challenge(c: &Challenge) -> bool {
    let token_ok = |t: &str| {
        !t.is_empty()
            && t.len() <= 256
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    };
    match c {
        Challenge::Http { token, key_auth } => token_ok(token) && token_ok(key_auth),
        Challenge::Dns { name, value } => {
            name.starts_with("_acme-challenge.")
                && celliary_net::valid_domain(
                    name.trim_start_matches('_')
                        .trim_start_matches("acme-challenge."),
                )
                && token_ok(value)
        }
    }
}

pub enum DnsWay {
    Provider(Cloudflare),
    Own,
    None,
}

pub struct ChallengePublisher<'a> {
    pub node: &'a dyn NodeHandle,
    pub state: &'a CombState,
    pub cells: BTreeSet<CellId>,
    pub local: &'a Challenges,
    pub dns: DnsWay,
}

impl ChallengePublisher<'_> {
    fn targets(&self, c: &Challenge) -> Vec<ServerInfo> {
        let cells: Vec<CellId> = match c {
            Challenge::Http { .. } => self.cells.iter().cloned().collect(),
            Challenge::Dns { .. } => self.state.cells.keys().cloned().collect(),
        };
        cells
            .iter()
            .flat_map(|cell| entry_servers(self.state, cell))
            .collect()
    }

    async fn push(&self, call: &ChallengeCall, c: &Challenge) -> Result<usize, String> {
        let body = serde_json::to_vec(call).map_err(|e| e.to_string())?;
        let me = self.node.server();
        let mut ok = 0;
        let mut errors = Vec::new();
        for s in self.targets(c) {
            if s.id == me {
                match call {
                    ChallengeCall::Put { .. } => self.local.put(c, self.node.now_ms()),
                    ChallengeCall::Delete { .. } => self.local.delete(c),
                }
                ok += 1;
                continue;
            }
            match self
                .node
                .call(&s.id, DUTY, CHALLENGE_CALL, body.clone())
                .await
            {
                Ok(_) => ok += 1,
                Err(e) => errors.push(format!("{}: {e}", s.id)),
            }
        }
        if ok == 0 {
            return Err(if errors.is_empty() {
                "no entry server can answer the challenge".to_string()
            } else {
                errors.join("; ")
            });
        }
        Ok(ok)
    }
}

#[async_trait]
impl Publisher for ChallengePublisher<'_> {
    async fn publish(&self, domain: &str, challenge: &Challenge) -> Result<(), String> {
        let call = ChallengeCall::Put {
            domain: domain.to_string(),
            challenge: challenge.clone(),
        };
        match (challenge, &self.dns) {
            (Challenge::Http { .. }, _) | (Challenge::Dns { .. }, DnsWay::Own) => {
                self.push(&call, challenge).await.map(|_| ())
            }
            (Challenge::Dns { name, value }, DnsWay::Provider(cf)) => cf.add_txt(name, value).await,
            (Challenge::Dns { .. }, DnsWay::None) => Err(format!(
                "{domain} needs a DNS-01 challenge; set the DNS mode to a provider or to own DNS"
            )),
        }
    }

    async fn withdraw(&self, domain: &str, challenge: &Challenge) {
        let call = ChallengeCall::Delete {
            domain: domain.to_string(),
            challenge: challenge.clone(),
        };
        match (challenge, &self.dns) {
            (Challenge::Dns { name, value }, DnsWay::Provider(cf)) => {
                let _ = cf.remove_txt(name, value).await;
            }
            (Challenge::Dns { .. }, DnsWay::None) => {}
            _ => {
                let _ = self.push(&call, challenge).await;
            }
        }
    }
}

pub fn method_of(mode: &CertMode) -> Option<Method> {
    match mode {
        CertMode::AcmeHttp => Some(Method::Http),
        CertMode::AcmeDns => Some(Method::Dns),
        CertMode::Uploaded { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::tests::comb;
    use crate::names::placement_of;

    #[test]
    fn public_domains_want_certificates_unless_a_wildcard_covers_them() {
        let (mut f, mad, _) = comb();
        let state = f.state();
        let w = wanted_certs(&state, &placement_of(&state));
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].domain, "shop.example.org");
        assert_eq!(w[0].mode, CertMode::AcmeHttp);
        f.write(
            &mad[0],
            Author::Admin(AdminId::new("owner").unwrap()),
            Action::CertSet {
                domain: "*.example.org".into(),
                mode: CertMode::AcmeDns,
            },
        );
        let state = f.state();
        let w = wanted_certs(&state, &placement_of(&state));
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].domain, "*.example.org");
        assert_eq!(w[0].mode, CertMode::AcmeDns);
        assert_eq!(w[0].cells.len(), 2);
    }

    #[test]
    fn renewal_starts_thirty_days_before_expiry_or_after_a_rotation() {
        let r = CertRecord {
            key_pem: String::new(),
            chain_pem: String::new(),
            not_after_ms: 100 * 86_400_000,
            issued_ms: 10,
            fingerprint: String::new(),
            issuer: String::new(),
            source: "acme".into(),
        };
        assert!(renew_due(None, 0, 0));
        assert!(!renew_due(Some(&r), 69 * 86_400_000, 0));
        assert!(renew_due(Some(&r), 71 * 86_400_000, 0));
        assert!(renew_due(Some(&r), 0, 11));
        let uploaded = CertRecord {
            source: "uploaded".into(),
            ..r
        };
        assert!(!renew_due(Some(&uploaded), 0, 11));
    }

    #[test]
    fn challenges_expire_and_are_checked() {
        let c = Challenges::default();
        let http = Challenge::Http {
            token: "tok_1".into(),
            key_auth: "tok_1.thumb".into(),
        };
        c.put(&http, 0);
        assert_eq!(c.http("tok_1", 1).as_deref(), Some("tok_1.thumb"));
        assert_eq!(c.http("tok_1", CHALLENGE_TTL_MS), None);
        let txt = Challenge::Dns {
            name: "_acme-challenge.Example.org".into(),
            value: "v".into(),
        };
        c.put(&txt, 0);
        assert_eq!(
            c.txt(1),
            [("_acme-challenge.example.org".to_string(), "v".to_string())]
        );
        c.delete(&txt);
        assert!(c.txt(1).is_empty());
        assert!(valid_challenge(&http));
        assert!(valid_challenge(&txt));
        assert!(!valid_challenge(&Challenge::Http {
            token: "../x".into(),
            key_auth: "y".into()
        }));
        assert!(!valid_challenge(&Challenge::Dns {
            name: "example.org".into(),
            value: "v".into()
        }));
    }
}
