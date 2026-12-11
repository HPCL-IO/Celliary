use crate::secret::random_array;
use crate::{Result, TrustError};
use celliary_core::crypto::encode;
use celliary_core::id::AdminId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPolicy {
    pub lifetime_secs: u64,
    pub idle_secs: u64,
}

impl Default for SessionPolicy {
    fn default() -> Self {
        Self {
            lifetime_secs: 12 * 3600,
            idle_secs: 30 * 60,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub token_hash: String,
    pub admin: AdminId,
    pub created: u64,
    pub last_seen: u64,
    pub expires: u64,
}

impl Session {
    pub fn is_live(&self, policy: &SessionPolicy, now: u64) -> bool {
        now < self.expires && now < self.last_seen.saturating_add(policy.idle_secs)
    }
}

#[derive(Clone, Debug, Default)]
pub struct SessionStore {
    policy: SessionPolicy,
    sessions: HashMap<String, Session>,
}

impl SessionStore {
    pub fn new(policy: SessionPolicy) -> Self {
        Self {
            policy,
            sessions: HashMap::new(),
        }
    }

    pub fn restore(policy: SessionPolicy, sessions: impl IntoIterator<Item = Session>) -> Self {
        Self {
            policy,
            sessions: sessions
                .into_iter()
                .map(|s| (s.token_hash.clone(), s))
                .collect(),
        }
    }

    pub fn policy(&self) -> &SessionPolicy {
        &self.policy
    }

    pub fn create(&mut self, admin: AdminId, now: u64) -> Zeroizing<String> {
        let token = Zeroizing::new(encode(&random_array::<32>()[..]));
        let session = Session {
            token_hash: token_hash(&token),
            admin,
            created: now,
            last_seen: now,
            expires: now.saturating_add(self.policy.lifetime_secs),
        };
        self.sessions.insert(session.token_hash.clone(), session);
        token
    }

    pub fn validate(&mut self, token: &str, now: u64) -> Result<&Session> {
        let hash = token_hash(token);
        let live = self
            .sessions
            .get(&hash)
            .is_some_and(|s| s.is_live(&self.policy, now));
        if !live {
            self.sessions.remove(&hash);
            return Err(TrustError::Session);
        }
        let session = self.sessions.get_mut(&hash).ok_or(TrustError::Session)?;
        session.last_seen = session.last_seen.max(now);
        Ok(session)
    }

    pub fn revoke(&mut self, token: &str) -> bool {
        self.sessions.remove(&token_hash(token)).is_some()
    }

    pub fn revoke_admin(&mut self, admin: &AdminId) -> usize {
        let before = self.sessions.len();
        self.sessions.retain(|_, s| s.admin != *admin);
        before - self.sessions.len()
    }

    pub fn prune(&mut self, now: u64) -> usize {
        let before = self.sessions.len();
        let policy = self.policy;
        self.sessions.retain(|_, s| s.is_live(&policy, now));
        before - self.sessions.len()
    }

    pub fn sessions(&self) -> impl Iterator<Item = &Session> {
        self.sessions.values()
    }

    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
}

fn token_hash(token: &str) -> String {
    encode(&Sha256::digest(token.trim().as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin(name: &str) -> AdminId {
        AdminId::new(name).unwrap()
    }

    #[test]
    fn tokens_are_hashed() {
        let mut store = SessionStore::default();
        let token = store.create(admin("ann"), 0);
        assert_eq!(token.len(), 43);
        let session = store.sessions().next().unwrap();
        assert_ne!(session.token_hash, *token);
        assert_eq!(session.token_hash, token_hash(&token));
        assert_eq!(store.validate("bogus", 1).unwrap_err(), TrustError::Session);
    }

    #[test]
    fn idle_and_absolute_expiry() {
        let policy = SessionPolicy {
            lifetime_secs: 3600,
            idle_secs: 600,
        };
        let mut store = SessionStore::new(policy);
        let token = store.create(admin("ann"), 1_000);
        assert_eq!(store.validate(&token, 1_500).unwrap().last_seen, 1_500);
        assert!(store.validate(&token, 2_099).is_ok());
        assert_eq!(store.validate(&token, 2_698).unwrap().expires, 4_600);
        for t in [3_200, 3_700, 4_200] {
            assert!(store.validate(&token, t).is_ok());
        }
        assert_eq!(
            store.validate(&token, 4_600).unwrap_err(),
            TrustError::Session
        );
        assert!(store.is_empty());

        let idle = store.create(admin("ann"), 10_000);
        assert_eq!(
            store.validate(&idle, 10_600).unwrap_err(),
            TrustError::Session
        );
        assert_eq!(
            store.validate(&idle, 10_000).unwrap_err(),
            TrustError::Session
        );
    }

    #[test]
    fn revocation_and_restore() {
        let mut store = SessionStore::default();
        let ann_one = store.create(admin("ann"), 0);
        let ann_two = store.create(admin("ann"), 0);
        let bob = store.create(admin("bob"), 0);
        assert!(store.revoke(&ann_one));
        assert!(!store.revoke(&ann_one));
        assert_eq!(
            store.validate(&ann_one, 1).unwrap_err(),
            TrustError::Session
        );
        store.create(admin("ann"), 0);
        assert_eq!(store.revoke_admin(&admin("ann")), 2);
        assert_eq!(
            store.validate(&ann_two, 1).unwrap_err(),
            TrustError::Session
        );
        assert!(store.validate(&bob, 1).is_ok());

        let saved: Vec<Session> = store.sessions().cloned().collect();
        let json = serde_json::to_string(&saved).unwrap();
        assert!(!json.contains(bob.as_str()));
        let mut restored = SessionStore::restore(
            SessionPolicy::default(),
            serde_json::from_str::<Vec<Session>>(&json).unwrap(),
        );
        assert_eq!(restored.validate(&bob, 2).unwrap().admin, admin("bob"));
        assert_eq!(restored.prune(1_000_000), 1);
    }
}
