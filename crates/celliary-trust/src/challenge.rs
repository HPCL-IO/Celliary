use crate::secret::random_array;
use crate::{Result, TrustError};
use celliary_core::crypto::{KeyPair, encode, verify_b64};
use celliary_core::id::AdminId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const CHALLENGE_TTL_SECS: u64 = 120;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Challenge {
    pub admin: AdminId,
    pub nonce: String,
    pub expires: u64,
}

impl Challenge {
    pub fn message(&self) -> Vec<u8> {
        format!(
            "celliary-login-v1\n{}\n{}\n{}",
            self.admin, self.nonce, self.expires
        )
        .into_bytes()
    }

    pub fn sign(&self, key: &KeyPair) -> String {
        key.sign_b64(&self.message())
    }

    pub fn verify(&self, public_key: &str, signature: &str, now: u64) -> Result<()> {
        if now >= self.expires {
            return Err(TrustError::Challenge);
        }
        verify_b64(public_key, &self.message(), signature).map_err(|_| TrustError::BadSignature)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct RedeemedChallenge(Challenge);

impl RedeemedChallenge {
    pub fn challenge(&self) -> &Challenge {
        &self.0
    }
}

#[derive(Clone, Debug)]
pub struct ChallengeStore {
    ttl_secs: u64,
    pending: HashMap<String, Challenge>,
}

impl Default for ChallengeStore {
    fn default() -> Self {
        Self::new(CHALLENGE_TTL_SECS)
    }
}

impl ChallengeStore {
    pub fn new(ttl_secs: u64) -> Self {
        Self {
            ttl_secs,
            pending: HashMap::new(),
        }
    }

    pub fn issue(&mut self, admin: AdminId, now: u64) -> Challenge {
        self.prune(now);
        let challenge = Challenge {
            admin,
            nonce: encode(&random_array::<32>()[..]),
            expires: now.saturating_add(self.ttl_secs),
        };
        self.pending
            .insert(challenge.nonce.clone(), challenge.clone());
        challenge
    }

    pub fn take(&mut self, nonce: &str, now: u64) -> Result<RedeemedChallenge> {
        match self.pending.remove(nonce) {
            Some(challenge) if now < challenge.expires => Ok(RedeemedChallenge(challenge)),
            _ => Err(TrustError::Challenge),
        }
    }

    pub fn prune(&mut self, now: u64) {
        self.pending.retain(|_, c| now < c.expires);
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_flow() {
        let admin = AdminId::new("ann").unwrap();
        let key = KeyPair::generate();
        let mut store = ChallengeStore::default();
        let now = 5_000;
        let issued = store.issue(admin.clone(), now);
        assert_eq!(issued.expires, now + CHALLENGE_TTL_SECS);
        let signature = issued.sign(&key);
        let redeemed = store.take(&issued.nonce, now + 10).unwrap();
        let taken = redeemed.challenge();
        assert_eq!(*taken, issued);
        taken
            .verify(&key.public_b64(), &signature, now + 10)
            .unwrap();
        assert_eq!(
            store.take(&issued.nonce, now + 11).unwrap_err(),
            TrustError::Challenge
        );
        assert_eq!(
            taken
                .verify(&KeyPair::generate().public_b64(), &signature, now + 10)
                .unwrap_err(),
            TrustError::BadSignature
        );
        assert_eq!(
            taken
                .verify(&key.public_b64(), &signature, taken.expires)
                .unwrap_err(),
            TrustError::Challenge
        );

        let late = store.issue(admin.clone(), now);
        assert_eq!(
            store
                .take(&late.nonce, now + CHALLENGE_TTL_SECS)
                .unwrap_err(),
            TrustError::Challenge
        );
        store.issue(admin.clone(), now);
        store.issue(admin, now + CHALLENGE_TTL_SECS);
        assert_eq!(store.len(), 1);
    }
}
