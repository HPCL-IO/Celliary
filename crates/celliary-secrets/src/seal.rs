use celliary_core::crypto::{self, KeyPair};
use celliary_core::{CombState, ServerId};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};
use zeroize::Zeroizing;

const VERSION: u8 = 1;
const REPLY_DOMAIN: &str = "celliary-secrets-reply-v1";

pub fn x25519_public(public_b64: &str) -> Result<[u8; 32], String> {
    let raw: [u8; 32] = crypto::decode(public_b64)
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "a node key is 32 bytes".to_string())?;
    let key =
        VerifyingKey::from_bytes(&raw).map_err(|_| "not an Ed25519 public key".to_string())?;
    Ok(key.to_montgomery().to_bytes())
}

pub fn x25519_secret(key: &KeyPair) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(SigningKey::from_bytes(&key.seed()).to_scalar_bytes())
}

fn derive(
    shared: &[u8; 32],
    ephemeral: &[u8; 32],
    to: &[u8; 32],
    context: &str,
) -> Zeroizing<[u8; 32]> {
    let mut h = blake3::Hasher::new_derive_key("celliary-secrets seal v1");
    h.update(shared);
    h.update(ephemeral);
    h.update(to);
    h.update(context.as_bytes());
    Zeroizing::new(*h.finalize().as_bytes())
}

fn cipher(key: &[u8; 32]) -> Result<ChaCha20Poly1305, String> {
    ChaCha20Poly1305::new_from_slice(key).map_err(|_| "bad key length".to_string())
}

pub fn seal_to(public_b64: &str, context: &str, plaintext: &[u8]) -> Result<String, String> {
    let to = x25519_public(public_b64)?;
    let mut secret = Zeroizing::new([0u8; 32]);
    rand::fill(&mut *secret);
    let ephemeral = x25519(*secret, X25519_BASEPOINT_BYTES);
    let shared = Zeroizing::new(x25519(*secret, to));
    if shared.iter().all(|b| *b == 0) {
        return Err("the recipient key is of low order".into());
    }
    let key = derive(&shared, &ephemeral, &to, context);
    let ciphertext = cipher(&key)?
        .encrypt(
            &Nonce::from([0u8; 12]),
            Payload {
                msg: plaintext,
                aad: context.as_bytes(),
            },
        )
        .map_err(|_| "encryption failed".to_string())?;
    let mut out = Vec::with_capacity(1 + 32 + ciphertext.len());
    out.push(VERSION);
    out.extend_from_slice(&ephemeral);
    out.extend_from_slice(&ciphertext);
    Ok(crypto::encode(&out))
}

pub fn open_with(key: &KeyPair, context: &str, sealed: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    let raw = crypto::decode(sealed).map_err(|e| e.to_string())?;
    if raw.len() < 1 + 32 + 16 || raw[0] != VERSION {
        return Err("not a sealed value".into());
    }
    let ephemeral: [u8; 32] = raw[1..33].try_into().expect("32 bytes");
    let mine = x25519_secret(key);
    let to = x25519(*mine, X25519_BASEPOINT_BYTES);
    let shared = Zeroizing::new(x25519(*mine, ephemeral));
    let k = derive(&shared, &ephemeral, &to, context);
    cipher(&k)?
        .decrypt(
            &Nonce::from([0u8; 12]),
            Payload {
                msg: &raw[33..],
                aad: context.as_bytes(),
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| "the sealed value is not for this key or was changed".to_string())
}

pub fn seal_json<T: Serialize>(
    public_b64: &str,
    context: &str,
    value: &T,
) -> Result<String, String> {
    let bytes = Zeroizing::new(serde_json::to_vec(value).map_err(|e| e.to_string())?);
    seal_to(public_b64, context, &bytes)
}

pub fn open_json<T: for<'de> Deserialize<'de>>(
    key: &KeyPair,
    context: &str,
    sealed: &str,
) -> Result<T, String> {
    let bytes = open_with(key, context, sealed)?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

#[derive(Serialize, Deserialize)]
struct Signed {
    by: ServerId,
    body: String,
    sig: String,
}

fn reply_message(context: &str, by: &ServerId, body: &[u8]) -> Vec<u8> {
    let mut m = format!("{REPLY_DOMAIN}\n{context}\n{by}\n").into_bytes();
    m.extend_from_slice(body);
    m
}

pub fn sign_reply(key: &KeyPair, by: &ServerId, context: &str, body: &[u8]) -> Vec<u8> {
    let signed = Signed {
        by: by.clone(),
        body: crypto::encode(body),
        sig: key.sign_b64(&reply_message(context, by, body)),
    };
    serde_json::to_vec(&signed).expect("signed replies serialise")
}

pub fn verify_reply(
    state: &CombState,
    expected: &ServerId,
    context: &str,
    bytes: &[u8],
) -> Result<Vec<u8>, String> {
    let signed: Signed = serde_json::from_slice(bytes).map_err(|e| format!("bad reply: {e}"))?;
    if &signed.by != expected {
        return Err(format!(
            "reply signed by {} instead of {expected}",
            signed.by
        ));
    }
    let server = state
        .servers
        .get(expected)
        .ok_or_else(|| format!("server {expected} is unknown"))?;
    let body = crypto::decode(&signed.body).map_err(|e| e.to_string())?;
    crypto::verify_b64(
        &server.public_key,
        &reply_message(context, expected, &body),
        &signed.sig,
    )
    .map_err(|_| format!("reply of {expected} has a bad signature"))?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::Role;
    use celliary_core::fixture::Fixture;

    #[test]
    fn x25519_from_node_keys_agrees_on_both_sides() {
        let k = KeyPair::generate();
        let public = x25519_public(&k.public_b64()).unwrap();
        let secret = x25519_secret(&k);
        assert_eq!(x25519(*secret, X25519_BASEPOINT_BYTES), public);
    }

    #[test]
    fn sealed_values_open_only_with_the_right_key_and_context() {
        let a = KeyPair::generate();
        let b = KeyPair::generate();
        let sealed = seal_to(&a.public_b64(), "ctx", b"share-1").unwrap();
        assert_eq!(&**open_with(&a, "ctx", &sealed).unwrap(), b"share-1");
        assert!(open_with(&b, "ctx", &sealed).is_err());
        assert!(open_with(&a, "other", &sealed).is_err());
        let again = seal_to(&a.public_b64(), "ctx", b"share-1").unwrap();
        assert_ne!(sealed, again);
        let mut raw = crypto::decode(&sealed).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        assert!(open_with(&a, "ctx", &crypto::encode(&raw)).is_err());
        assert!(open_with(&a, "ctx", "AAAA").is_err());
        assert!(seal_to("not-a-key", "ctx", b"x").is_err());
    }

    #[test]
    fn json_values_round_trip() {
        let a = KeyPair::generate();
        let sealed = seal_json(&a.public_b64(), "c", &vec!["x".to_string()]).unwrap();
        let back: Vec<String> = open_json(&a, "c", &sealed).unwrap();
        assert_eq!(back, ["x"]);
    }

    #[test]
    fn replies_are_signed_by_the_named_server() {
        let mut f = Fixture::new("acme");
        f.add_cell(
            "mad",
            "eu",
            "Madrid",
            40.0,
            -3.0,
            &[celliary_core::fixture::SiteSpec {
                id: "mad-a",
                city: "Madrid",
                lat: 40.0,
                lon: -3.0,
            }],
        );
        let a = f.add_server("mad-a-1", "mad", "mad-a", &[Role::Voter]);
        let b = f.add_server("mad-a-2", "mad", "mad-a", &[Role::Voter]);
        let state = f.state();
        let bytes = sign_reply(&f.keys[&a], &a, "ca", b"pem");
        assert_eq!(verify_reply(&state, &a, "ca", &bytes).unwrap(), b"pem");
        assert!(verify_reply(&state, &b, "ca", &bytes).is_err());
        assert!(verify_reply(&state, &a, "share", &bytes).is_err());
        let forged = sign_reply(&f.keys[&b], &a, "ca", b"pem");
        assert!(verify_reply(&state, &a, "ca", &forged).is_err());
    }
}
