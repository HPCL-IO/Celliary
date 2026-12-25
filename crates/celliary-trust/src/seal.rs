use crate::secret::{b64, random_array};
use crate::{Result, TrustError};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const MAX_M_COST: u32 = 4 * 1024 * 1024;
const MAX_T_COST: u32 = 64;
const MAX_P_COST: u32 = 64;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KdfAlgorithm {
    #[default]
    Argon2id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KdfParams {
    pub algorithm: KdfAlgorithm,
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        Self::argon2id(64 * 1024, 3, 1)
    }
}

impl KdfParams {
    pub const fn argon2id(m_cost: u32, t_cost: u32, p_cost: u32) -> Self {
        Self {
            algorithm: KdfAlgorithm::Argon2id,
            m_cost,
            t_cost,
            p_cost,
        }
    }

    pub(crate) fn argon2(&self) -> Result<Argon2<'static>> {
        if self.m_cost > MAX_M_COST || self.t_cost > MAX_T_COST || self.p_cost > MAX_P_COST {
            return Err(TrustError::Cipher(
                "argon2id parameters are out of range".into(),
            ));
        }
        let params = Params::new(self.m_cost, self.t_cost, self.p_cost, Some(32))
            .map_err(|e| TrustError::Cipher(e.to_string()))?;
        Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }

    pub(crate) fn derive(&self, password: &[u8], salt: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        let mut key = Zeroizing::new([0u8; 32]);
        self.argon2()?
            .hash_password_into(password, salt, &mut key[..])
            .map_err(|e| TrustError::Cipher(e.to_string()))?;
        Ok(key)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    #[serde(with = "b64")]
    pub nonce: Vec<u8>,
    #[serde(with = "b64")]
    pub ciphertext: Vec<u8>,
}

impl Sealed {
    pub(crate) fn seal(key: &[u8], plaintext: &[u8], aad: &[u8]) -> Result<Self> {
        let cipher = XChaCha20Poly1305::new_from_slice(key)
            .map_err(|_| TrustError::Cipher("the sealing key must be 32 bytes".into()))?;
        let nonce = random_array::<NONCE_LEN>();
        let ciphertext = cipher
            .encrypt(
                &XNonce::from(*nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| TrustError::Cipher("encryption failed".into()))?;
        Ok(Self {
            nonce: nonce.to_vec(),
            ciphertext,
        })
    }

    pub(crate) fn open(&self, key: &[u8], aad: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let cipher = XChaCha20Poly1305::new_from_slice(key).ok()?;
        let nonce: [u8; NONCE_LEN] = self.nonce.as_slice().try_into().ok()?;
        cipher
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &self.ciphertext,
                    aad,
                },
            )
            .ok()
            .map(Zeroizing::new)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordSealed {
    pub kdf: KdfParams,
    #[serde(with = "b64")]
    pub salt: Vec<u8>,
    #[serde(flatten)]
    pub sealed: Sealed,
}

impl PasswordSealed {
    pub(crate) fn seal(
        password: &str,
        kdf: &KdfParams,
        plaintext: &[u8],
        aad: &[u8],
    ) -> Result<Self> {
        if password.is_empty() {
            return Err(TrustError::EmptyPassword);
        }
        let salt = random_array::<SALT_LEN>();
        let key = kdf.derive(password.as_bytes(), &salt[..])?;
        Ok(Self {
            kdf: *kdf,
            salt: salt.to_vec(),
            sealed: Sealed::seal(&key[..], plaintext, aad)?,
        })
    }

    pub(crate) fn open(&self, password: &str, aad: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let key = self.kdf.derive(password.as_bytes(), &self.salt)?;
        self.sealed
            .open(&key[..], aad)
            .ok_or(TrustError::WrongPassword)
    }
}

#[cfg(test)]
pub(crate) const TEST_KDF: KdfParams = KdfParams::argon2id(256, 1, 1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_round_trip_and_tamper() {
        let key = [7u8; 32];
        let sealed = Sealed::seal(&key, b"payload", b"context").unwrap();
        assert_eq!(
            sealed.open(&key, b"context").unwrap().as_slice(),
            b"payload"
        );
        assert!(sealed.open(&key, b"other").is_none());
        assert!(sealed.open(&[8u8; 32], b"context").is_none());
        let mut tampered = sealed.clone();
        tampered.ciphertext[0] ^= 1;
        assert!(tampered.open(&key, b"context").is_none());
    }

    #[test]
    fn password_sealed() {
        let sealed = PasswordSealed::seal("hunter22", &TEST_KDF, b"seed", b"aad").unwrap();
        assert_eq!(sealed.open("hunter22", b"aad").unwrap().as_slice(), b"seed");
        assert_eq!(
            sealed.open("hunter23", b"aad").unwrap_err(),
            TrustError::WrongPassword
        );
        assert_eq!(
            PasswordSealed::seal("", &TEST_KDF, b"seed", b"aad").unwrap_err(),
            TrustError::EmptyPassword
        );
        let huge = KdfParams::argon2id(u32::MAX, 1, 1);
        assert!(matches!(
            huge.derive(b"x", &[0; 16]),
            Err(TrustError::Cipher(_))
        ));
    }

    #[test]
    fn stored_key_files_keep_opening() {
        for (kdf, key) in [
            (
                TEST_KDF,
                "b8a708ff79928f8901dd01b9a8a9a3d0e2f6ea690a3166b5ec04272386556328",
            ),
            (
                KdfParams::default(),
                "c5a11ba75128bd1b2edc3f948cae6138eb04f2e3f066dd8ade3ed131c7ab04f2",
            ),
        ] {
            let derived = kdf.derive(b"correct horse battery", &[7; 16]).unwrap();
            assert_eq!(data_encoding::HEXLOWER.encode(&derived[..]), key);
        }
    }
}
