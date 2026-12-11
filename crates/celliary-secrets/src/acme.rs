use crate::certs::{self, CertRecord};
use crate::names::ACME_ACCOUNT;
use async_trait::async_trait;
use celliary_duty::SecretStore;
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, ChallengeType, Identifier, NewAccount,
    NewOrder, OrderStatus,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

pub const ORDER_TIMEOUT_MS: u64 = 15 * 60_000;
pub const RETRY_AFTER_MS: u64 = 30 * 60_000;
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Challenge {
    Http { token: String, key_auth: String },
    Dns { name: String, value: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Http,
    Dns,
}

#[async_trait]
pub trait Publisher: Send + Sync {
    async fn publish(&self, domain: &str, challenge: &Challenge) -> Result<(), String>;
    async fn withdraw(&self, domain: &str, challenge: &Challenge);
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcmeSettings {
    pub directory: String,
    pub root: Option<PathBuf>,
    pub contact: Option<String>,
}

impl Default for AcmeSettings {
    fn default() -> Self {
        Self {
            directory: instant_acme::LetsEncrypt::Production.url().to_string(),
            root: None,
            contact: None,
        }
    }
}

struct Pending {
    url: String,
    started_ms: u64,
    challenges: Vec<Challenge>,
    key_pem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Progress {
    Ordered,
    Waiting(String),
    Issued,
}

pub struct Acme {
    pub settings: AcmeSettings,
    account: tokio::sync::Mutex<Option<Account>>,
    pending: Mutex<BTreeMap<String, Pending>>,
    failures: Mutex<BTreeMap<String, (u64, String)>>,
}

pub fn dns_name(domain: &str) -> String {
    format!(
        "_acme-challenge.{}",
        domain.strip_prefix("*.").unwrap_or(domain)
    )
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Acme {
    pub fn new(settings: AcmeSettings) -> Self {
        Self {
            settings,
            account: tokio::sync::Mutex::new(None),
            pending: Mutex::new(BTreeMap::new()),
            failures: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn busy(&self, domain: &str) -> bool {
        self.pending.lock().contains_key(domain)
    }

    pub fn failure(&self, domain: &str) -> Option<(u64, String)> {
        self.failures.lock().get(domain).cloned()
    }

    pub fn may_try(&self, domain: &str, now_ms: u64) -> bool {
        self.failures
            .lock()
            .get(domain)
            .is_none_or(|(at, _)| now_ms.saturating_sub(*at) >= RETRY_AFTER_MS)
    }

    pub fn clear_failure(&self, domain: &str) {
        self.failures.lock().remove(domain);
    }

    fn builder(&self) -> Result<instant_acme::AccountBuilder, String> {
        match &self.settings.root {
            Some(root) => Account::builder_with_root(root).map_err(err),
            None => Account::builder().map_err(err),
        }
    }

    async fn account(&self, store: &dyn SecretStore) -> Result<Account, String> {
        let mut slot = self.account.lock().await;
        if let Some(a) = slot.as_ref() {
            return Ok(a.clone());
        }
        let saved = store.read(ACME_ACCOUNT).await?;
        let wanted_dir = self.settings.directory.clone();
        if let Some(saved) = saved
            && saved.get("directory") == Some(&wanted_dir)
            && let Some(creds) = saved.get("credentials")
        {
            let creds: AccountCredentials = serde_json::from_str(creds).map_err(err)?;
            let account = self.builder()?.from_credentials(creds).await.map_err(err)?;
            *slot = Some(account.clone());
            return Ok(account);
        }
        let contact: Vec<String> = self
            .settings
            .contact
            .iter()
            .map(|c| format!("mailto:{c}"))
            .collect();
        let contact_refs: Vec<&str> = contact.iter().map(String::as_str).collect();
        let (account, creds) = self
            .builder()?
            .create(
                &NewAccount {
                    contact: &contact_refs,
                    terms_of_service_agreed: true,
                    only_return_existing: false,
                },
                wanted_dir.clone(),
                None,
            )
            .await
            .map_err(err)?;
        let data = BTreeMap::from([
            ("directory".to_string(), wanted_dir),
            (
                "credentials".to_string(),
                serde_json::to_string(&creds).map_err(err)?,
            ),
        ]);
        store.write(ACME_ACCOUNT, &data).await?;
        *slot = Some(account.clone());
        Ok(account)
    }

    pub async fn step(
        &self,
        domain: &str,
        method: Method,
        store: &dyn SecretStore,
        publisher: &dyn Publisher,
        now_ms: u64,
    ) -> Result<(Progress, Option<CertRecord>), String> {
        let result = tokio::time::timeout(
            STEP_TIMEOUT,
            self.step_inner(domain, method, store, publisher, now_ms),
        )
        .await
        .unwrap_or_else(|_| Err("the ACME server did not answer in time".into()));
        match &result {
            Ok((Progress::Issued, _)) => self.clear_failure(domain),
            Ok(_) => {}
            Err(e) => {
                let challenges = self
                    .pending
                    .lock()
                    .remove(domain)
                    .map(|p| p.challenges)
                    .unwrap_or_default();
                for c in &challenges {
                    publisher.withdraw(domain, c).await;
                }
                self.failures
                    .lock()
                    .insert(domain.to_string(), (now_ms, e.clone()));
            }
        }
        result
    }

    async fn step_inner(
        &self,
        domain: &str,
        method: Method,
        store: &dyn SecretStore,
        publisher: &dyn Publisher,
        now_ms: u64,
    ) -> Result<(Progress, Option<CertRecord>), String> {
        let account = self.account(store).await?;
        let pending = self
            .pending
            .lock()
            .get(domain)
            .map(|p| (p.url.clone(), p.started_ms, p.key_pem.clone()));
        let Some((url, started, key_pem)) = pending else {
            return self
                .order(&account, domain, method, publisher, now_ms)
                .await
                .map(|_| (Progress::Ordered, None));
        };
        let mut order = account.order(url).await.map_err(err)?;
        let status = order.refresh().await.map_err(err)?.status;
        match status {
            OrderStatus::Pending | OrderStatus::Processing => {
                if now_ms.saturating_sub(started) > ORDER_TIMEOUT_MS {
                    return Err(format!("the order for {domain} did not complete in time"));
                }
                Ok((
                    Progress::Waiting(format!("{status:?}").to_lowercase()),
                    None,
                ))
            }
            OrderStatus::Ready => {
                let (key, csr) = certs::csr_for(&[domain.to_string()])?;
                order.finalize_csr(&csr).await.map_err(err)?;
                if let Some(p) = self.pending.lock().get_mut(domain) {
                    p.key_pem = Some(key);
                }
                Ok((Progress::Waiting("finalising".into()), None))
            }
            OrderStatus::Valid => {
                let key_pem = key_pem.ok_or("the order was finalised by an earlier process")?;
                let Some(chain) = order.certificate().await.map_err(err)? else {
                    return Ok((Progress::Waiting("certificate".into()), None));
                };
                let info = certs::inspect_chain(&chain)?;
                let challenges = self
                    .pending
                    .lock()
                    .remove(domain)
                    .map(|p| p.challenges)
                    .unwrap_or_default();
                for c in &challenges {
                    publisher.withdraw(domain, c).await;
                }
                Ok((
                    Progress::Issued,
                    Some(CertRecord {
                        key_pem,
                        chain_pem: chain,
                        not_after_ms: info.not_after_ms,
                        issued_ms: now_ms,
                        fingerprint: info.fingerprint,
                        issuer: info.issuer,
                        source: "acme".into(),
                    }),
                ))
            }
            OrderStatus::Invalid => {
                let detail = order
                    .state()
                    .error
                    .as_ref()
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "the ACME server refused the order".into());
                Err(format!("order for {domain} is invalid: {detail}"))
            }
        }
    }

    async fn order(
        &self,
        account: &Account,
        domain: &str,
        method: Method,
        publisher: &dyn Publisher,
        now_ms: u64,
    ) -> Result<(), String> {
        let ids = [Identifier::Dns(domain.to_string())];
        let mut order = account.new_order(&NewOrder::new(&ids)).await.map_err(err)?;
        let url = order.url().to_string();
        self.pending.lock().insert(
            domain.to_string(),
            Pending {
                url,
                started_ms: now_ms,
                challenges: Vec::new(),
                key_pem: None,
            },
        );
        let mut authorizations = order.authorizations();
        while let Some(next) = authorizations.next().await {
            let mut authz = next.map_err(err)?;
            match authz.status {
                AuthorizationStatus::Valid => continue,
                AuthorizationStatus::Pending => {}
                other => return Err(format!("authorization is {other:?}")),
            }
            let kind = match method {
                Method::Http => ChallengeType::Http01,
                Method::Dns => ChallengeType::Dns01,
            };
            let mut challenge = authz
                .challenge(kind.clone())
                .ok_or_else(|| format!("the ACME server offers no {kind:?} challenge"))?;
            let key_auth = challenge.key_authorization();
            let c = match method {
                Method::Http => Challenge::Http {
                    token: challenge.token.clone(),
                    key_auth: key_auth.as_str().to_string(),
                },
                Method::Dns => Challenge::Dns {
                    name: dns_name(domain),
                    value: key_auth.dns_value(),
                },
            };
            if let Some(p) = self.pending.lock().get_mut(domain) {
                p.challenges.push(c.clone());
            }
            publisher.publish(domain, &c).await?;
            challenge.set_ready().await.map_err(err)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_names_drop_the_wildcard() {
        assert_eq!(dns_name("*.example.org"), "_acme-challenge.example.org");
        assert_eq!(dns_name("a.example.org"), "_acme-challenge.a.example.org");
    }

    #[test]
    fn failures_back_off() {
        let a = Acme::new(AcmeSettings::default());
        assert!(a.may_try("a.org", 0));
        a.failures
            .lock()
            .insert("a.org".into(), (1_000, "x".into()));
        assert!(!a.may_try("a.org", 2_000));
        assert!(a.may_try("a.org", 1_000 + RETRY_AFTER_MS));
        a.clear_failure("a.org");
        assert!(a.failure("a.org").is_none());
        assert!(!a.busy("a.org"));
    }
}
