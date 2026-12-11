use crate::seal::{KdfParams, PasswordSealed};
use crate::totp::TotpSecret;
use crate::{Result, TrustError};
use celliary_core::AdminId;

fn aad(admin: &AdminId) -> Vec<u8> {
    format!("celliary-totp-v1\n{admin}").into_bytes()
}

pub fn seal_totp(password: &str, secret: &TotpSecret, admin: &AdminId) -> Result<String> {
    seal_totp_with(password, secret, admin, &KdfParams::default())
}

pub fn seal_totp_with(
    password: &str,
    secret: &TotpSecret,
    admin: &AdminId,
    kdf: &KdfParams,
) -> Result<String> {
    let sealed = PasswordSealed::seal(password, kdf, secret.expose(), &aad(admin))?;
    serde_json::to_string(&sealed).map_err(|e| TrustError::format("sealed totp", e.to_string()))
}

pub fn open_totp(password: &str, sealed: &str, admin: &AdminId) -> Result<TotpSecret> {
    let sealed: PasswordSealed = serde_json::from_str(sealed)
        .map_err(|e| TrustError::format("sealed totp", e.to_string()))?;
    let bytes = sealed.open(password, &aad(admin))?;
    Ok(TotpSecret::from_bytes(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seal::TEST_KDF;

    #[test]
    fn totp_secret_opens_only_with_the_password_and_admin() {
        let secret = TotpSecret::generate();
        let admin = AdminId::new("ana").unwrap();
        let sealed = seal_totp_with("pw", &secret, &admin, &TEST_KDF).unwrap();
        assert_eq!(
            open_totp("pw", &sealed, &admin).unwrap().expose(),
            secret.expose()
        );
        assert!(open_totp("nope", &sealed, &admin).is_err());
        assert!(open_totp("pw", &sealed, &AdminId::new("bob").unwrap()).is_err());
    }
}
