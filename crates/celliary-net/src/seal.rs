use crate::NetError;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use celliary_core::crypto::{KeyPair, verify_b64};
use chacha20poly1305::aead::Aead;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    pub epk: String,
    pub ct: String,
    pub sig: String,
}

pub struct OpenKey {
    secret: StaticSecret,
    public: String,
}

impl OpenKey {
    pub fn generate() -> Self {
        let secret = StaticSecret::random();
        let public = STANDARD.encode(PublicKey::from(&secret).as_bytes());
        Self { secret, public }
    }

    pub fn public(&self) -> &str {
        &self.public
    }

    pub fn open(
        &self,
        sealed: &Sealed,
        sender_public: &str,
        context: &str,
    ) -> Result<Vec<u8>, NetError> {
        let bad = |why: &str| NetError::Seal(why.to_string());
        verify_b64(
            sender_public,
            &signed_message(context, &self.public, sealed),
            &sealed.sig,
        )
        .map_err(|_| bad("the sealed answer is not signed by the expected server"))?;
        let epk = key32(&sealed.epk).ok_or_else(|| bad("bad ephemeral key"))?;
        let shared = self.secret.diffie_hellman(&PublicKey::from(epk));
        let cipher = cipher(shared.as_bytes(), &sealed.epk, &self.public);
        let ct = STANDARD
            .decode(&sealed.ct)
            .map_err(|_| bad("bad ciphertext encoding"))?;
        cipher
            .decrypt(&Nonce::from([0u8; 12]), ct.as_slice())
            .map_err(|_| bad("cannot decrypt the sealed answer"))
    }
}

pub fn seal(
    recipient: &str,
    plaintext: &[u8],
    signer: &KeyPair,
    context: &str,
) -> Result<Sealed, NetError> {
    let to = key32(recipient).ok_or_else(|| NetError::Seal("bad recipient key".into()))?;
    let eph = StaticSecret::random();
    let epk = STANDARD.encode(PublicKey::from(&eph).as_bytes());
    let shared = eph.diffie_hellman(&PublicKey::from(to));
    let ct = cipher(shared.as_bytes(), &epk, recipient)
        .encrypt(&Nonce::from([0u8; 12]), plaintext)
        .map_err(|_| NetError::Seal("encryption failed".into()))?;
    let mut sealed = Sealed {
        epk,
        ct: STANDARD.encode(ct),
        sig: String::new(),
    };
    sealed.sig = signer.sign_b64(&signed_message(context, recipient, &sealed));
    Ok(sealed)
}

fn cipher(shared: &[u8], epk: &str, recipient: &str) -> ChaCha20Poly1305 {
    let mut h = Sha256::new();
    h.update(b"celliary-net-seal-v1");
    h.update(shared);
    h.update(epk.as_bytes());
    h.update(recipient.as_bytes());
    let key: [u8; 32] = h.finalize().into();
    ChaCha20Poly1305::new_from_slice(&key).expect("32-byte key")
}

fn signed_message(context: &str, recipient: &str, sealed: &Sealed) -> Vec<u8> {
    format!(
        "celliary-net-seal-v1\n{context}\n{recipient}\n{}\n{}",
        sealed.epk, sealed.ct
    )
    .into_bytes()
}

fn key32(b64: &str) -> Option<[u8; 32]> {
    STANDARD.decode(b64.trim()).ok()?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_to_the_requester_and_proves_the_sender() {
        let sender = KeyPair::generate();
        let key = OpenKey::generate();
        let sealed = seal(key.public(), b"enrolment token", &sender, "enrol").unwrap();
        assert!(!sealed.ct.contains("enrolment"));
        assert_eq!(
            key.open(&sealed, &sender.public_b64(), "enrol").unwrap(),
            b"enrolment token"
        );
        assert!(key.open(&sealed, &sender.public_b64(), "ca").is_err());
        let other = KeyPair::generate();
        assert!(key.open(&sealed, &other.public_b64(), "enrol").is_err());
        let stranger = OpenKey::generate();
        assert!(
            stranger
                .open(&sealed, &sender.public_b64(), "enrol")
                .is_err()
        );
        let mut forged = seal(key.public(), b"evil", &other, "enrol").unwrap();
        forged.sig = sealed.sig.clone();
        assert!(key.open(&forged, &sender.public_b64(), "enrol").is_err());
        assert!(seal("short", b"x", &sender, "enrol").is_err());
    }
}
