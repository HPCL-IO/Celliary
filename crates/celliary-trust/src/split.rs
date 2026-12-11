use crate::guard::{AttemptGuard, AttemptPolicy};
use crate::root::{RootConfig, keypair_from_seed};
use crate::seal::{KdfParams, PasswordSealed, Sealed};
use crate::secret::SecretBytes;
use crate::shamir::{self, Share};
use crate::totp::{Totp, TotpSecret};
use crate::{Result, TrustError};
use celliary_core::crypto::KeyPair;
use celliary_core::id::CellId;
use celliary_core::model::AdapterKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use zeroize::Zeroizing;

const CELL_KEY_LEN: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitKind {
    Password,
    Otp,
}

impl SplitKind {
    pub fn adapter(self) -> AdapterKind {
        match self {
            Self::Password => AdapterKind::Password,
            Self::Otp => AdapterKind::Otp,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SplitMode<'a> {
    Password(&'a str),
    Otp(&'a TotpSecret),
}

impl SplitMode<'_> {
    pub fn kind(&self) -> SplitKind {
        match self {
            Self::Password(_) => SplitKind::Password,
            Self::Otp(_) => SplitKind::Otp,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Unlock<'a> {
    Password(&'a str),
    Code {
        code: &'a str,
        cell_key: &'a CellKey,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CellKey {
    pub cell: CellId,
    pub key: SecretBytes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ShareLock {
    Password { sealed: PasswordSealed },
    Otp { totp: Sealed, share: Sealed },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CellShare {
    pub cell: CellId,
    pub public_key: String,
    pub k: u8,
    pub index: u8,
    pub lock: ShareLock,
    #[serde(default)]
    pub guard: AttemptGuard,
}

#[derive(Clone, Debug)]
pub struct SplitRoot {
    pub public_key: String,
    pub k: u8,
    pub kind: SplitKind,
    pub shares: Vec<CellShare>,
    pub cell_keys: Vec<CellKey>,
}

impl SplitRoot {
    pub fn create(keypair: &KeyPair, k: u8, cells: &[CellId], mode: SplitMode<'_>) -> Result<Self> {
        Self::create_with(keypair, k, cells, mode, &KdfParams::default())
    }

    pub fn create_with(
        keypair: &KeyPair,
        k: u8,
        cells: &[CellId],
        mode: SplitMode<'_>,
        kdf: &KdfParams,
    ) -> Result<Self> {
        let n = u8::try_from(cells.len()).map_err(|_| TrustError::InvalidThreshold {
            k: k.into(),
            n: cells.len(),
        })?;
        if cells.iter().collect::<BTreeSet<_>>().len() != cells.len() {
            return Err(TrustError::format(
                "cell list",
                "a cell appears more than once",
            ));
        }
        let seed = Zeroizing::new(keypair.seed());
        let parts = shamir::split(&seed[..], k, n)?;
        let public_key = keypair.public_b64();
        let mut shares = Vec::with_capacity(cells.len());
        let mut cell_keys = Vec::new();
        for (cell, part) in cells.iter().zip(&parts) {
            let share_aad = lock_aad(&public_key, cell, part.index, k, "share");
            let lock = match mode {
                SplitMode::Password(password) => ShareLock::Password {
                    sealed: PasswordSealed::seal(password, kdf, &part.bytes, &share_aad)?,
                },
                SplitMode::Otp(totp) => {
                    let key = SecretBytes::random(CELL_KEY_LEN);
                    let totp_aad = lock_aad(&public_key, cell, part.index, k, "totp");
                    let lock = ShareLock::Otp {
                        totp: Sealed::seal(key.expose(), totp.expose(), &totp_aad)?,
                        share: Sealed::seal(key.expose(), &part.bytes, &share_aad)?,
                    };
                    cell_keys.push(CellKey {
                        cell: cell.clone(),
                        key,
                    });
                    lock
                }
            };
            shares.push(CellShare {
                cell: cell.clone(),
                public_key: public_key.clone(),
                k,
                index: part.index,
                lock,
                guard: AttemptGuard::default(),
            });
        }
        Ok(Self {
            public_key,
            k,
            kind: mode.kind(),
            shares,
            cell_keys,
        })
    }

    pub fn recover(public_key: &str, k: u8, released: &[Share]) -> Result<KeyPair> {
        if released.len() < usize::from(k) {
            return Err(TrustError::TooFewShares {
                have: released.len(),
                need: k.into(),
            });
        }
        let seed = shamir::combine(released)?;
        keypair_from_seed(&seed, public_key)
    }

    pub fn config(&self) -> RootConfig {
        RootConfig::Split {
            public_key: self.public_key.clone(),
            k: self.k,
            cells: self.shares.iter().map(|s| s.cell.clone()).collect(),
            mode: self.kind,
        }
    }
}

impl CellShare {
    pub fn kind(&self) -> SplitKind {
        match self.lock {
            ShareLock::Password { .. } => SplitKind::Password,
            ShareLock::Otp { .. } => SplitKind::Otp,
        }
    }

    pub fn release(
        &mut self,
        unlock: Unlock<'_>,
        policy: &AttemptPolicy,
        now: u64,
    ) -> Result<Share> {
        let share_aad = self.aad("share");
        let mut bytes = match (&self.lock, unlock) {
            (ShareLock::Password { sealed }, Unlock::Password(password)) => {
                self.guard
                    .attempt(policy, now, || sealed.open(password, &share_aad))?
            }
            (ShareLock::Otp { totp, share }, Unlock::Code { code, cell_key }) => {
                if cell_key.cell != self.cell {
                    return Err(TrustError::format(
                        "cell key",
                        format!(
                            "the key belongs to cell {}, not {}",
                            cell_key.cell, self.cell
                        ),
                    ));
                }
                let key = cell_key.key.expose();
                let secret = totp
                    .open(key, &self.aad("totp"))
                    .ok_or(TrustError::Unseal)?;
                let totp = Totp::new(TotpSecret::from_bytes(&secret));
                self.guard.verify_totp(policy, &totp, code, now)?;
                share.open(key, &share_aad).ok_or(TrustError::Unseal)?
            }
            (ShareLock::Password { .. }, Unlock::Code { .. }) => {
                return Err(TrustError::WrongUnlock("a password"));
            }
            (ShareLock::Otp { .. }, Unlock::Password(_)) => {
                return Err(TrustError::WrongUnlock("an OTP code"));
            }
        };
        Ok(Share {
            index: self.index,
            bytes: std::mem::take(&mut *bytes),
        })
    }

    fn aad(&self, purpose: &str) -> Vec<u8> {
        lock_aad(&self.public_key, &self.cell, self.index, self.k, purpose)
    }
}

fn lock_aad(public_key: &str, cell: &CellId, index: u8, k: u8, purpose: &str) -> Vec<u8> {
    format!("celliary-split-v1\n{public_key}\n{cell}\n{index}\n{k}\n{purpose}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seal::TEST_KDF;

    fn cells(n: usize) -> Vec<CellId> {
        (0..n)
            .map(|i| CellId::new(format!("cell-{i}")).unwrap())
            .collect()
    }

    #[test]
    fn password_mode() {
        let key = KeyPair::generate();
        let policy = AttemptPolicy::default();
        let mut root = SplitRoot::create_with(
            &key,
            3,
            &cells(5),
            SplitMode::Password("open sesame"),
            &TEST_KDF,
        )
        .unwrap();
        assert_eq!(root.shares.len(), 5);
        assert!(root.cell_keys.is_empty());
        assert_eq!(root.config().adapter(), Some(AdapterKind::Password));
        let json = serde_json::to_string(&root.shares[0]).unwrap();
        let mut restored: CellShare = serde_json::from_str(&json).unwrap();
        let now = 1_000;
        let unlock = Unlock::Password("open sesame");
        let released = vec![
            restored.release(unlock, &policy, now).unwrap(),
            root.shares[2].release(unlock, &policy, now).unwrap(),
            root.shares[4].release(unlock, &policy, now).unwrap(),
        ];
        let recovered = SplitRoot::recover(&root.public_key, root.k, &released).unwrap();
        assert_eq!(recovered.public_b64(), key.public_b64());
        assert_eq!(
            SplitRoot::recover(&root.public_key, root.k, &released[..2]).unwrap_err(),
            TrustError::TooFewShares { have: 2, need: 3 }
        );
        let other = KeyPair::generate().public_b64();
        assert_eq!(
            SplitRoot::recover(&other, 3, &released).unwrap_err(),
            TrustError::KeyMismatch
        );

        let cell = &mut root.shares[1];
        for _ in 0..4 {
            assert_eq!(
                cell.release(Unlock::Password("guess"), &policy, now)
                    .unwrap_err(),
                TrustError::WrongPassword
            );
        }
        assert_eq!(
            cell.release(Unlock::Password("guess"), &policy, now)
                .unwrap_err(),
            TrustError::Locked { until: now + 900 }
        );
        assert_eq!(
            cell.release(Unlock::Password("open sesame"), &policy, now + 10)
                .unwrap_err(),
            TrustError::Locked { until: now + 900 }
        );
        assert!(
            cell.release(Unlock::Password("open sesame"), &policy, now + 900)
                .is_ok()
        );
        let stranger = CellKey {
            cell: cell.cell.clone(),
            key: SecretBytes::random(32),
        };
        assert_eq!(
            cell.release(
                Unlock::Code {
                    code: "123456",
                    cell_key: &stranger
                },
                &policy,
                now
            )
            .unwrap_err(),
            TrustError::WrongUnlock("a password")
        );
    }

    #[test]
    fn otp_mode_with_lockout_and_reuse() {
        let key = KeyPair::generate();
        let secret = TotpSecret::generate();
        let totp = Totp::new(secret.clone());
        let policy = AttemptPolicy::default();
        let mut root = SplitRoot::create(&key, 2, &cells(3), SplitMode::Otp(&secret)).unwrap();
        assert_eq!(root.kind, SplitKind::Otp);
        assert_eq!(root.cell_keys.len(), 3);
        let keys = root.cell_keys.clone();
        let now = 1_700_000_000;
        let code = totp.code_at(now);

        let first = root.shares[0]
            .release(
                Unlock::Code {
                    code: &code,
                    cell_key: &keys[0],
                },
                &policy,
                now,
            )
            .unwrap();
        assert_eq!(
            root.shares[0]
                .release(
                    Unlock::Code {
                        code: &code,
                        cell_key: &keys[0]
                    },
                    &policy,
                    now + 1
                )
                .unwrap_err(),
            TrustError::CodeReused
        );
        assert!(matches!(
            root.shares[1].release(
                Unlock::Code {
                    code: &code,
                    cell_key: &keys[0]
                },
                &policy,
                now
            ),
            Err(TrustError::Format { .. })
        ));
        assert_eq!(
            root.shares[1]
                .release(Unlock::Password("x"), &policy, now)
                .unwrap_err(),
            TrustError::WrongUnlock("an OTP code")
        );
        let second = root.shares[1]
            .release(
                Unlock::Code {
                    code: &code,
                    cell_key: &keys[1],
                },
                &policy,
                now,
            )
            .unwrap();
        let recovered = SplitRoot::recover(&root.public_key, 2, &[first, second]).unwrap();
        assert_eq!(recovered.public_b64(), key.public_b64());

        let cell = &mut root.shares[2];
        let wrong = ["000000", "111111", "222222"]
            .into_iter()
            .find(|c| totp.verify(c, now, None).is_err())
            .unwrap();
        for _ in 0..4 {
            assert_eq!(
                cell.release(
                    Unlock::Code {
                        code: wrong,
                        cell_key: &keys[2]
                    },
                    &policy,
                    now
                )
                .unwrap_err(),
                TrustError::BadCode
            );
        }
        let locked = TrustError::Locked { until: now + 900 };
        assert_eq!(
            cell.release(
                Unlock::Code {
                    code: wrong,
                    cell_key: &keys[2]
                },
                &policy,
                now
            )
            .unwrap_err(),
            locked
        );
        assert_eq!(
            cell.release(
                Unlock::Code {
                    code: &code,
                    cell_key: &keys[2]
                },
                &policy,
                now + 1
            )
            .unwrap_err(),
            locked
        );
        let later = now + 900;
        let fresh = totp.code_at(later);
        assert!(
            cell.release(
                Unlock::Code {
                    code: &fresh,
                    cell_key: &keys[2]
                },
                &policy,
                later
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_bad_layouts() {
        let key = KeyPair::generate();
        let secret = TotpSecret::generate();
        let mut duplicate = cells(2);
        duplicate.push(duplicate[0].clone());
        assert!(matches!(
            SplitRoot::create(&key, 2, &duplicate, SplitMode::Otp(&secret)),
            Err(TrustError::Format { .. })
        ));
        assert!(matches!(
            SplitRoot::create(&key, 4, &cells(3), SplitMode::Otp(&secret)),
            Err(TrustError::InvalidThreshold { .. })
        ));
        assert_eq!(
            SplitRoot::create_with(&key, 2, &cells(3), SplitMode::Password(""), &TEST_KDF)
                .unwrap_err(),
            TrustError::EmptyPassword
        );
    }
}
