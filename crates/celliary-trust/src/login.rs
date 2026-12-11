use crate::challenge::RedeemedChallenge;
use crate::guard::{AttemptGuard, AttemptPolicy};
use crate::password::verify_password;
use crate::totp::{Totp, TotpSecret};
use crate::{Result, TrustError};
use celliary_core::id::AdminId;
use celliary_core::model::AdapterKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginPolicy {
    pub allowed: BTreeSet<AdapterKind>,
    #[serde(default)]
    pub attempts: AttemptPolicy,
}

impl LoginPolicy {
    pub fn new(allowed: impl IntoIterator<Item = AdapterKind>) -> Self {
        Self {
            allowed: allowed.into_iter().collect(),
            attempts: AttemptPolicy::default(),
        }
    }

    pub fn allows(&self, kind: AdapterKind) -> bool {
        self.allowed.contains(&kind)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrolledKey {
    pub kind: AdapterKind,
    pub public_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdminFactors {
    pub admin: AdminId,
    pub key: Option<EnrolledKey>,
    pub password_hash: Option<String>,
    pub totp: Option<TotpSecret>,
    #[serde(default)]
    pub guard: AttemptGuard,
}

impl AdminFactors {
    pub fn new(admin: AdminId) -> Self {
        Self {
            admin,
            key: None,
            password_hash: None,
            totp: None,
            guard: AttemptGuard::default(),
        }
    }

    pub fn enrolled(&self) -> BTreeSet<AdapterKind> {
        let mut kinds = BTreeSet::new();
        kinds.extend(self.key.as_ref().map(|k| k.kind));
        kinds.extend(self.password_hash.as_ref().map(|_| AdapterKind::Password));
        kinds.extend(self.totp.as_ref().map(|_| AdapterKind::Otp));
        kinds
    }
}

#[derive(Debug)]
pub enum Presented<'a> {
    Password(&'a str),
    Otp(&'a str),
    Signature {
        challenge: RedeemedChallenge,
        signature: &'a str,
    },
    Passkey,
}

pub fn verify_second_factor(
    policy: &LoginPolicy,
    factors: &mut AdminFactors,
    presented: Presented<'_>,
    now: u64,
) -> Result<AdapterKind> {
    let allow = |kind: AdapterKind| {
        if policy.allows(kind) {
            Ok(kind)
        } else {
            Err(TrustError::FactorNotAllowed(kind))
        }
    };
    let attempts = &policy.attempts;
    let AdminFactors {
        admin,
        key,
        password_hash,
        totp,
        guard,
    } = factors;
    match presented {
        Presented::Passkey => Err(TrustError::NotSupported(
            "passkeys sign in through WebAuthn",
        )),
        Presented::Password(password) => {
            let kind = allow(AdapterKind::Password)?;
            let hash = password_hash
                .as_deref()
                .ok_or(TrustError::FactorNotEnrolled(kind))?;
            guard.attempt(attempts, now, || verify_password(password, hash))?;
            Ok(kind)
        }
        Presented::Otp(code) => {
            let kind = allow(AdapterKind::Otp)?;
            let secret = totp.as_ref().ok_or(TrustError::FactorNotEnrolled(kind))?;
            guard.verify_totp(attempts, &Totp::new(secret.clone()), code, now)?;
            Ok(kind)
        }
        Presented::Signature {
            challenge,
            signature,
        } => {
            let enrolled = key
                .as_ref()
                .ok_or(TrustError::FactorNotEnrolled(AdapterKind::KeyFile))?;
            let kind = allow(enrolled.kind)?;
            let challenge = challenge.challenge();
            if challenge.admin != *admin {
                return Err(TrustError::Challenge);
            }
            guard.attempt(attempts, now, || {
                challenge.verify(&enrolled.public_key, signature, now)
            })?;
            Ok(kind)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::challenge::ChallengeStore;
    use crate::password::hash_password_with;
    use crate::seal::TEST_KDF;
    use celliary_core::crypto::KeyPair;

    fn ann() -> AdminId {
        AdminId::new("ann").unwrap()
    }

    #[test]
    fn password_and_otp() {
        let policy = LoginPolicy::new([AdapterKind::Password, AdapterKind::Otp]);
        let secret = TotpSecret::generate();
        let mut factors = AdminFactors::new(ann());
        factors.password_hash = Some(hash_password_with("s3cret pass", &TEST_KDF).unwrap());
        factors.totp = Some(secret.clone());
        assert_eq!(
            factors.enrolled(),
            BTreeSet::from([AdapterKind::Password, AdapterKind::Otp])
        );
        let now = 1_700_000_000;
        assert_eq!(
            verify_second_factor(
                &policy,
                &mut factors,
                Presented::Password("s3cret pass"),
                now
            ),
            Ok(AdapterKind::Password)
        );
        assert_eq!(
            verify_second_factor(&policy, &mut factors, Presented::Password("nope"), now),
            Err(TrustError::WrongPassword)
        );
        let code = Totp::new(secret).code_at(now);
        assert_eq!(
            verify_second_factor(&policy, &mut factors, Presented::Otp(&code), now),
            Ok(AdapterKind::Otp)
        );
        assert_eq!(
            verify_second_factor(&policy, &mut factors, Presented::Otp(&code), now + 3),
            Err(TrustError::CodeReused)
        );
        let json = serde_json::to_string(&factors).unwrap();
        let restored: AdminFactors = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.guard, factors.guard);
    }

    #[test]
    fn key_challenge() {
        let key = KeyPair::generate();
        let policy = LoginPolicy::new([AdapterKind::KeyFile, AdapterKind::HardwareKey]);
        let mut factors = AdminFactors::new(ann());
        factors.key = Some(EnrolledKey {
            kind: AdapterKind::HardwareKey,
            public_key: key.public_b64(),
        });
        let mut store = ChallengeStore::default();
        let now = 100;
        let issued = store.issue(ann(), now);
        let signature = issued.sign(&key);
        let presented = Presented::Signature {
            challenge: store.take(&issued.nonce, now + 5).unwrap(),
            signature: &signature,
        };
        assert_eq!(
            verify_second_factor(&policy, &mut factors, presented, now + 5),
            Ok(AdapterKind::HardwareKey)
        );
        assert_eq!(
            store.take(&issued.nonce, now + 6).unwrap_err(),
            TrustError::Challenge
        );

        let second = store.issue(ann(), now);
        let forged = KeyPair::generate().sign_b64(&second.message());
        let presented = Presented::Signature {
            challenge: store.take(&second.nonce, now + 6).unwrap(),
            signature: &forged,
        };
        assert_eq!(
            verify_second_factor(&policy, &mut factors, presented, now + 6),
            Err(TrustError::BadSignature)
        );

        let bob = store.issue(AdminId::new("bob").unwrap(), now);
        let bob_sig = bob.sign(&key);
        let presented = Presented::Signature {
            challenge: store.take(&bob.nonce, now + 6).unwrap(),
            signature: &bob_sig,
        };
        assert_eq!(
            verify_second_factor(&policy, &mut factors, presented, now + 6),
            Err(TrustError::Challenge)
        );

        let expiring = store.issue(ann(), now);
        let signature = expiring.sign(&key);
        let redeemed = store.take(&expiring.nonce, now + 1).unwrap();
        let presented = Presented::Signature {
            challenge: redeemed,
            signature: &signature,
        };
        assert_eq!(
            verify_second_factor(&policy, &mut factors, presented, expiring.expires),
            Err(TrustError::Challenge)
        );
    }

    #[test]
    fn policy_enrolment_and_passkeys() {
        let policy = LoginPolicy::new([AdapterKind::KeyFile]);
        let mut factors = AdminFactors::new(ann());
        factors.password_hash = Some(hash_password_with("pw", &TEST_KDF).unwrap());
        assert_eq!(
            verify_second_factor(&policy, &mut factors, Presented::Password("pw"), 0),
            Err(TrustError::FactorNotAllowed(AdapterKind::Password))
        );
        assert_eq!(
            TrustError::FactorNotAllowed(AdapterKind::Password).to_string(),
            "password is not allowed by the login policy"
        );
        let open = LoginPolicy::new([AdapterKind::Otp, AdapterKind::Passkey]);
        assert_eq!(
            verify_second_factor(&open, &mut factors, Presented::Otp("123456"), 0),
            Err(TrustError::FactorNotEnrolled(AdapterKind::Otp))
        );
        let err = verify_second_factor(&open, &mut factors, Presented::Passkey, 0).unwrap_err();
        assert_eq!(err.to_string(), "passkeys sign in through WebAuthn");
    }
}
