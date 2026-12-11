use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    #[error("bad base64: {0}")]
    Encoding(String),
    #[error("bad key length")]
    KeyLength,
    #[error("bad public key")]
    PublicKey,
    #[error("bad signature")]
    Signature,
}

pub struct KeyPair {
    signing: SigningKey,
}

impl KeyPair {
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        rand::fill(&mut seed);
        Self::from_seed(&seed)
    }

    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self {
            signing: SigningKey::from_bytes(seed),
        }
    }

    pub fn from_secret_b64(s: &str) -> Result<Self, CryptoError> {
        let raw = decode(s)?;
        let seed: [u8; 32] = raw.try_into().map_err(|_| CryptoError::KeyLength)?;
        Ok(Self::from_seed(&seed))
    }

    pub fn secret_b64(&self) -> String {
        B64.encode(self.signing.to_bytes())
    }

    pub fn seed(&self) -> [u8; 32] {
        self.signing.to_bytes()
    }

    pub fn public_b64(&self) -> String {
        B64.encode(self.signing.verifying_key().to_bytes())
    }

    pub fn sign_b64(&self, message: &[u8]) -> String {
        B64.encode(self.signing.sign(message).to_bytes())
    }
}

impl Clone for KeyPair {
    fn clone(&self) -> Self {
        Self::from_seed(&self.signing.to_bytes())
    }
}

impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KeyPair({})", self.public_b64())
    }
}

pub fn encode(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub fn decode(s: &str) -> Result<Vec<u8>, CryptoError> {
    B64.decode(s.trim())
        .map_err(|e| CryptoError::Encoding(e.to_string()))
}

pub fn verify_b64(
    public_b64: &str,
    message: &[u8],
    signature_b64: &str,
) -> Result<(), CryptoError> {
    let pk: [u8; 32] = decode(public_b64)?
        .try_into()
        .map_err(|_| CryptoError::KeyLength)?;
    let key = VerifyingKey::from_bytes(&pk).map_err(|_| CryptoError::PublicKey)?;
    let sig: [u8; 64] = decode(signature_b64)?
        .try_into()
        .map_err(|_| CryptoError::Signature)?;
    key.verify(message, &Signature::from_bytes(&sig))
        .map_err(|_| CryptoError::Signature)
}

pub fn fingerprint(public_b64: &str) -> String {
    let digest = Sha256::digest(public_b64.as_bytes());
    digest[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify() {
        let kp = KeyPair::generate();
        let sig = kp.sign_b64(b"hello");
        verify_b64(&kp.public_b64(), b"hello", &sig).unwrap();
        assert!(verify_b64(&kp.public_b64(), b"hellO", &sig).is_err());
        let again = KeyPair::from_secret_b64(&kp.secret_b64()).unwrap();
        assert_eq!(again.public_b64(), kp.public_b64());
        assert_eq!(fingerprint(&kp.public_b64()).len(), 23);
    }
}
