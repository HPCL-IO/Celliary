use crate::seal::KdfParams;
use crate::secret::random_array;
use crate::{Result, TrustError};
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{self, PasswordHasher, PasswordVerifier};
use argon2::{ARGON2ID_IDENT, Params};

pub fn hash_password(password: &str) -> Result<String> {
    hash_password_with(password, &KdfParams::default())
}

pub fn hash_password_with(password: &str, kdf: &KdfParams) -> Result<String> {
    if password.is_empty() {
        return Err(TrustError::EmptyPassword);
    }
    let hash = kdf
        .argon2()?
        .hash_password_with_salt(password.as_bytes(), &random_array::<16>()[..])
        .map_err(|e| TrustError::Cipher(e.to_string()))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, phc: &str) -> Result<()> {
    let hash =
        PasswordHash::new(phc).map_err(|e| TrustError::format("password hash", e.to_string()))?;
    if hash.algorithm != ARGON2ID_IDENT {
        return Err(TrustError::format("password hash", "not an argon2id hash"));
    }
    let params =
        Params::try_from(&hash).map_err(|e| TrustError::format("password hash", e.to_string()))?;
    KdfParams::argon2id(params.m_cost(), params.t_cost(), params.p_cost())
        .argon2()?
        .verify_password(password.as_bytes(), &hash)
        .map_err(|e| match e {
            password_hash::Error::PasswordInvalid => TrustError::WrongPassword,
            other => TrustError::format("password hash", other.to_string()),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seal::TEST_KDF;

    #[test]
    fn hash_and_verify() {
        let phc = hash_password_with("correct horse battery", &TEST_KDF).unwrap();
        assert!(phc.starts_with("$argon2id$v=19$m=256,t=1,p=1$"), "{phc}");
        verify_password("correct horse battery", &phc).unwrap();
        assert_eq!(
            verify_password("correct horse batterY", &phc).unwrap_err(),
            TrustError::WrongPassword
        );
        assert_ne!(
            phc,
            hash_password_with("correct horse battery", &TEST_KDF).unwrap()
        );
        assert!(matches!(
            verify_password("x", "not a hash"),
            Err(TrustError::Format { .. })
        ));
        assert_eq!(
            hash_password_with("", &TEST_KDF).unwrap_err(),
            TrustError::EmptyPassword
        );
        let argon2i = phc.replacen("argon2id", "argon2i", 1);
        assert!(matches!(
            verify_password("correct horse battery", &argon2i),
            Err(TrustError::Format { .. })
        ));
    }

    #[test]
    fn stored_hashes_keep_verifying() {
        for phc in [
            "$argon2id$v=19$m=256,t=1,p=1$BwcHBwcHBwcHBwcHBwcHBw$uKcI/3mSj4kB3QG5qKmj0OL26mkKMWa17AQnI4ZVYyg",
            "$argon2id$v=19$m=65536,t=3,p=1$BwcHBwcHBwcHBwcHBwcHBw$xaEbp1EovRsu3D+UjK5hOOsE8uPwZt2K3j7RMcerBPI",
        ] {
            verify_password("correct horse battery", phc).unwrap();
            assert_eq!(
                verify_password("correct horse batterY", phc).unwrap_err(),
                TrustError::WrongPassword
            );
        }
    }
}
