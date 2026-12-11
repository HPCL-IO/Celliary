use crate::root::{LocalSigner, RootConfig, keypair_from_seed};
use crate::seal::{KdfParams, PasswordSealed};
use crate::secret::SecretString;
use crate::{Result, TrustError};
use celliary_core::crypto::{KeyPair, decode, encode};
use celliary_core::model::AdapterKind;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub const KEY_FILE_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyFile {
    pub version: u32,
    pub public_key: String,
    #[serde(flatten)]
    pub secret: KeyFileSecret,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyFileSecret {
    Seed(SecretString),
    Encrypted(PasswordSealed),
}

impl KeyFile {
    pub fn create(keypair: &KeyPair, password: Option<&str>) -> Result<Self> {
        Self::create_with(keypair, password, &KdfParams::default())
    }

    pub fn create_with(keypair: &KeyPair, password: Option<&str>, kdf: &KdfParams) -> Result<Self> {
        let seed = Zeroizing::new(keypair.seed());
        let public_key = keypair.public_b64();
        let secret = match password {
            None => KeyFileSecret::Seed(SecretString::new(encode(&seed[..]))),
            Some(password) => KeyFileSecret::Encrypted(PasswordSealed::seal(
                password,
                kdf,
                &seed[..],
                &aad(&public_key),
            )?),
        };
        Ok(Self {
            version: KEY_FILE_VERSION,
            public_key,
            secret,
        })
    }

    pub fn to_json(&self) -> Zeroizing<String> {
        Zeroizing::new(serde_json::to_string_pretty(self).expect("key file serialises"))
    }

    pub fn from_json(json: &str) -> Result<Self> {
        let file: Self = serde_json::from_str(json)
            .map_err(|e| TrustError::format("key file", e.to_string()))?;
        if file.version != KEY_FILE_VERSION {
            return Err(TrustError::format(
                "key file",
                format!("unsupported version {}", file.version),
            ));
        }
        if decode(&file.public_key)?.len() != 32 {
            return Err(TrustError::format(
                "key file",
                "the public key must be 32 bytes",
            ));
        }
        Ok(file)
    }

    pub fn is_encrypted(&self) -> bool {
        matches!(self.secret, KeyFileSecret::Encrypted(_))
    }

    pub fn unlock(&self, password: Option<&str>) -> Result<KeyPair> {
        let seed = match (&self.secret, password) {
            (KeyFileSecret::Seed(seed), None) => Zeroizing::new(decode(seed.expose())?),
            (KeyFileSecret::Seed(_), Some(_)) => return Err(TrustError::PasswordNotExpected),
            (KeyFileSecret::Encrypted(_), None) => return Err(TrustError::PasswordRequired),
            (KeyFileSecret::Encrypted(sealed), Some(password)) => {
                sealed.open(password, &aad(&self.public_key))?
            }
        };
        keypair_from_seed(&seed, &self.public_key)
    }

    pub fn signer(&self, password: Option<&str>) -> Result<LocalSigner> {
        Ok(LocalSigner::new(
            AdapterKind::KeyFile,
            self.unlock(password)?,
        ))
    }

    pub fn config(&self) -> RootConfig {
        RootConfig::KeyFile {
            public_key: self.public_key.clone(),
            encrypted: self.is_encrypted(),
        }
    }
}

fn aad(public_key: &str) -> Vec<u8> {
    format!("celliary-keyfile-v1\n{public_key}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::root::RootSigner;
    use crate::seal::TEST_KDF;

    #[test]
    fn plain_round_trip() {
        let key = KeyPair::generate();
        let file = KeyFile::create(&key, None).unwrap();
        assert!(!file.is_encrypted());
        let json = file.to_json();
        assert!(json.contains("\"seed\""));
        let back = KeyFile::from_json(&json).unwrap();
        assert_eq!(back.unlock(None).unwrap().public_b64(), key.public_b64());
        assert_eq!(
            back.unlock(Some("x")).unwrap_err(),
            TrustError::PasswordNotExpected
        );
        assert!(!format!("{back:?}").contains(&key.secret_b64()));
    }

    #[test]
    fn encrypted_round_trip_and_wrong_password() {
        let key = KeyPair::generate();
        let file = KeyFile::create_with(&key, Some("correct horse"), &TEST_KDF).unwrap();
        assert!(file.is_encrypted());
        let json = file.to_json();
        assert!(!json.contains(&key.secret_b64()));
        assert!(
            json.contains("\"argon2id\"")
                && json.contains("\"nonce\"")
                && json.contains("\"salt\"")
        );
        let back = KeyFile::from_json(&json).unwrap();
        let unlocked = back.unlock(Some("correct horse")).unwrap();
        assert_eq!(unlocked.public_b64(), key.public_b64());
        assert_eq!(
            back.unlock(Some("wrong horse")).unwrap_err(),
            TrustError::WrongPassword
        );
        assert_eq!(back.unlock(None).unwrap_err(), TrustError::PasswordRequired);
        assert_eq!(TrustError::WrongPassword.to_string(), "wrong password");
        let signer = back.signer(Some("correct horse")).unwrap();
        assert_eq!(signer.kind(), AdapterKind::KeyFile);
        assert_eq!(
            back.config(),
            RootConfig::KeyFile {
                public_key: key.public_b64(),
                encrypted: true
            }
        );
    }

    #[test]
    fn rejects_bad_files() {
        let key = KeyPair::generate();
        let other = KeyPair::generate();
        let mut file = KeyFile::create(&key, None).unwrap();
        file.public_key = other.public_b64();
        assert_eq!(file.unlock(None).unwrap_err(), TrustError::KeyMismatch);
        file.version = 2;
        assert!(matches!(
            KeyFile::from_json(&file.to_json()),
            Err(TrustError::Format { .. })
        ));
        assert!(matches!(
            KeyFile::from_json("{}"),
            Err(TrustError::Format { .. })
        ));
        assert!(KeyFile::create_with(&key, Some(""), &TEST_KDF).is_err());
    }
}
