use celliary_core::crypto::{KeyPair, decode, encode};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use curve25519_dalek::montgomery::MontgomeryPoint;
use ed25519_dalek::{SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

const LABEL: &[u8] = b"celliary-ops-seal-v1";

fn montgomery_of(public_b64: &str) -> Result<MontgomeryPoint, String> {
    let raw: [u8; 32] = decode(public_b64)
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "the public key must be 32 bytes".to_string())?;
    let key = VerifyingKey::from_bytes(&raw).map_err(|_| "bad public key".to_string())?;
    Ok(key.to_montgomery())
}

fn derive(shared: &MontgomeryPoint, ephemeral: &[u8; 32], recipient: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(LABEL);
    h.update(shared.to_bytes());
    h.update(ephemeral);
    h.update(recipient);
    h.finalize().into()
}

pub fn seal_to(public_b64: &str, plaintext: &[u8], context: &[u8]) -> Result<String, String> {
    let recipient = montgomery_of(public_b64)?;
    let mut secret = [0u8; 32];
    rand::fill(&mut secret);
    let ephemeral = MontgomeryPoint::mul_base_clamped(secret);
    let shared = recipient.mul_clamped(secret);
    if shared.to_bytes() == [0u8; 32] {
        return Err("the recipient key is not usable for sealing".into());
    }
    let key = derive(&shared, &ephemeral.to_bytes(), &recipient.to_bytes());
    let cipher = ChaCha20Poly1305::new_from_slice(&key).map_err(|e| e.to_string())?;
    let mut nonce = [0u8; 12];
    rand::fill(&mut nonce);
    let ciphertext = cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plaintext,
                aad: context,
            },
        )
        .map_err(|_| "sealing failed".to_string())?;
    let mut out = ephemeral.to_bytes().to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    Ok(encode(&out))
}

pub fn open_with(key: &KeyPair, sealed: &str, context: &[u8]) -> Result<Vec<u8>, String> {
    let raw = decode(sealed).map_err(|e| e.to_string())?;
    if raw.len() < 32 + 12 + 16 {
        return Err("the sealed value is too short".into());
    }
    let ephemeral: [u8; 32] = raw[..32].try_into().expect("32 bytes");
    let nonce: [u8; 12] = raw[32..44].try_into().expect("12 bytes");
    let signing = SigningKey::from_bytes(&key.seed());
    let own = signing.verifying_key().to_montgomery();
    let shared = MontgomeryPoint(ephemeral).mul_clamped(signing.to_scalar_bytes());
    if shared.to_bytes() == [0u8; 32] {
        return Err("the sealed value is not usable".into());
    }
    let k = derive(&shared, &ephemeral, &own.to_bytes());
    let cipher = ChaCha20Poly1305::new_from_slice(&k).map_err(|e| e.to_string())?;
    cipher
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &raw[44..],
                aad: context,
            },
        )
        .map_err(|_| "the sealed value does not open with this server's key".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_values_open_only_for_their_recipient_and_context() {
        let alice = KeyPair::generate();
        let bob = KeyPair::generate();
        let sealed = seal_to(&alice.public_b64(), b"token=abc", b"ch-1#v1").unwrap();
        assert_eq!(
            open_with(&alice, &sealed, b"ch-1#v1").unwrap(),
            b"token=abc"
        );
        assert!(open_with(&bob, &sealed, b"ch-1#v1").is_err());
        assert!(open_with(&alice, &sealed, b"ch-1#v2").is_err());
        let other = seal_to(&alice.public_b64(), b"token=abc", b"ch-1#v1").unwrap();
        assert_ne!(sealed, other);
        assert!(open_with(&alice, "AAAA", b"").is_err());
        assert!(seal_to("not a key", b"x", b"").is_err());
    }
}
