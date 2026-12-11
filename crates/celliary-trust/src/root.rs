use crate::split::SplitKind;
use crate::{Result, TrustError};
use celliary_core::action::{Action, root_message};
use celliary_core::crypto::KeyPair;
use celliary_core::id::CellId;
use celliary_core::model::{AdapterKind, RootThreshold};
use serde::{Deserialize, Serialize};

pub trait RootSigner {
    fn kind(&self) -> AdapterKind;

    fn public_b64(&self) -> String;

    fn sign(&self, message: &[u8]) -> Result<String>;

    fn sign_action(&self, action: &Action) -> Result<String> {
        self.sign(&root_message(action))
    }
}

#[derive(Clone, Debug)]
pub struct LocalSigner {
    kind: AdapterKind,
    key: KeyPair,
}

impl LocalSigner {
    pub fn new(kind: AdapterKind, key: KeyPair) -> Self {
        Self { kind, key }
    }

    pub fn keypair(&self) -> &KeyPair {
        &self.key
    }
}

impl RootSigner for LocalSigner {
    fn kind(&self) -> AdapterKind {
        self.kind
    }

    fn public_b64(&self) -> String {
        self.key.public_b64()
    }

    fn sign(&self, message: &[u8]) -> Result<String> {
        Ok(self.key.sign_b64(message))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RootConfig {
    HardwareKey {
        public_key: String,
        command: Vec<String>,
    },
    KeyFile {
        public_key: String,
        encrypted: bool,
    },
    Split {
        public_key: String,
        k: u8,
        cells: Vec<CellId>,
        mode: SplitKind,
    },
    Threshold {
        threshold: RootThreshold,
    },
}

impl RootConfig {
    pub fn adapter(&self) -> Option<AdapterKind> {
        match self {
            Self::HardwareKey { .. } => Some(AdapterKind::HardwareKey),
            Self::KeyFile { .. } => Some(AdapterKind::KeyFile),
            Self::Split { mode, .. } => Some(mode.adapter()),
            Self::Threshold { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    Weakest,
    Weak,
    Good,
    Strong,
    Strongest,
}

impl Strength {
    pub fn label(self) -> &'static str {
        match self {
            Self::Weakest => "weakest",
            Self::Weak => "weak",
            Self::Good => "good",
            Self::Strong => "strong",
            Self::Strongest => "strongest",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Strongest => "Hardware key: the root key never leaves an offline device.",
            Self::Strong => {
                "Threshold: several comb-wide admins must sign together, so one stolen key is not enough."
            }
            Self::Good => {
                "Key file with a password: a copied file is useless without the password."
            }
            Self::Weak => {
                "Key file without a password: whoever copies the file holds the root key."
            }
            Self::Weakest => {
                "Split across cells, released by a password or OTP: whoever captures the cells holds the key's parts."
            }
        }
    }
}

pub fn strength_of(config: &RootConfig) -> Strength {
    match config {
        RootConfig::HardwareKey { .. } => Strength::Strongest,
        RootConfig::Threshold { .. } => Strength::Strong,
        RootConfig::KeyFile {
            encrypted: true, ..
        } => Strength::Good,
        RootConfig::KeyFile {
            encrypted: false, ..
        } => Strength::Weak,
        RootConfig::Split { .. } => Strength::Weakest,
    }
}

pub(crate) fn keypair_from_seed(seed: &[u8], public_key: &str) -> Result<KeyPair> {
    let seed: &[u8; 32] = seed.try_into().map_err(|_| TrustError::KeyMismatch)?;
    let key = KeyPair::from_seed(seed);
    if key.public_b64() == public_key {
        Ok(key)
    } else {
        Err(TrustError::KeyMismatch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_order_and_mapping() {
        let key = KeyPair::generate().public_b64();
        let configs = [
            RootConfig::Split {
                public_key: key.clone(),
                k: 2,
                cells: vec![CellId::new("a").unwrap(), CellId::new("b").unwrap()],
                mode: SplitKind::Otp,
            },
            RootConfig::KeyFile {
                public_key: key.clone(),
                encrypted: false,
            },
            RootConfig::KeyFile {
                public_key: key.clone(),
                encrypted: true,
            },
            RootConfig::Threshold {
                threshold: RootThreshold {
                    k: 2,
                    keys: vec![key.clone()],
                },
            },
            RootConfig::HardwareKey {
                public_key: key,
                command: vec!["signer".into()],
            },
        ];
        let strengths: Vec<Strength> = configs.iter().map(strength_of).collect();
        assert_eq!(
            strengths,
            [
                Strength::Weakest,
                Strength::Weak,
                Strength::Good,
                Strength::Strong,
                Strength::Strongest
            ]
        );
        assert!(strengths.is_sorted());
        assert!(strengths.iter().all(|s| s.explanation().ends_with('.')));
        assert_eq!(configs[0].adapter(), Some(AdapterKind::Otp));
        assert_eq!(configs[3].adapter(), None);
        let json = serde_json::to_string(&configs[2]).unwrap();
        assert!(json.contains("\"kind\":\"key_file\""));
        assert_eq!(
            serde_json::from_str::<RootConfig>(&json).unwrap(),
            configs[2]
        );
    }

    #[test]
    fn local_signer_signs_root_message() {
        let key = KeyPair::generate();
        let signer = LocalSigner::new(AdapterKind::KeyFile, key.clone());
        let action = Action::Note {
            text: "hello".into(),
        };
        let sig = signer.sign_action(&action).unwrap();
        celliary_core::crypto::verify_b64(&key.public_b64(), &root_message(&action), &sig).unwrap();
        assert_eq!(signer.kind(), AdapterKind::KeyFile);
    }
}
