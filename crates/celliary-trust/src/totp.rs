use crate::secret::{SecretBytes, ct_eq};
use crate::{Result, TrustError};
use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, KeyInit, Mac};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha1::Sha1;
use std::fmt::Write as _;
use zeroize::Zeroizing;

pub const TOTP_PERIOD: u64 = 30;
pub const TOTP_DIGITS: u32 = 6;
pub const TOTP_SKEW: u64 = 1;
const SECRET_LEN: usize = 20;
const MIN_SECRET_LEN: usize = 16;

#[derive(Clone, Debug)]
pub struct TotpSecret(SecretBytes);

impl TotpSecret {
    pub fn generate() -> Self {
        Self(SecretBytes::random(SECRET_LEN))
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self(SecretBytes::new(bytes.to_vec()))
    }

    pub fn from_base32(text: &str) -> Result<Self> {
        let normalized: Zeroizing<String> = Zeroizing::new(
            text.chars()
                .filter(|c| !c.is_whitespace() && *c != '=')
                .map(|c| c.to_ascii_uppercase())
                .collect(),
        );
        let bytes = BASE32_NOPAD
            .decode(normalized.as_bytes())
            .map(SecretBytes::new)
            .map_err(|e| TrustError::format("TOTP secret", e.to_string()))?;
        if bytes.len() < MIN_SECRET_LEN {
            return Err(TrustError::format(
                "TOTP secret",
                format!("at least {MIN_SECRET_LEN} bytes are required"),
            ));
        }
        Ok(Self(bytes))
    }

    pub fn to_base32(&self) -> Zeroizing<String> {
        Zeroizing::new(BASE32_NOPAD.encode(self.0.expose()))
    }

    pub fn expose(&self) -> &[u8] {
        self.0.expose()
    }
}

impl Serialize for TotpSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_base32())
    }
}

impl<'de> Deserialize<'de> for TotpSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = Zeroizing::new(String::deserialize(deserializer)?);
        Self::from_base32(&text).map_err(D::Error::custom)
    }
}

#[derive(Clone, Debug)]
pub struct Totp {
    secret: TotpSecret,
    digits: u32,
}

impl Totp {
    pub fn new(secret: TotpSecret) -> Self {
        Self {
            secret,
            digits: TOTP_DIGITS,
        }
    }

    pub fn with_digits(mut self, digits: u32) -> Result<Self> {
        if !(6..=8).contains(&digits) {
            return Err(TrustError::format("TOTP digits", "use 6 to 8 digits"));
        }
        self.digits = digits;
        Ok(self)
    }

    pub fn secret(&self) -> &TotpSecret {
        &self.secret
    }

    pub fn digits(&self) -> u32 {
        self.digits
    }

    pub fn step(&self, unix: u64) -> u64 {
        unix / TOTP_PERIOD
    }

    pub fn code_at(&self, unix: u64) -> String {
        self.code_for_step(self.step(unix))
    }

    fn code_for_step(&self, step: u64) -> String {
        let width = self.digits as usize;
        format!("{:0width$}", hotp(self.secret.expose(), step, self.digits))
    }

    pub fn verify(&self, code: &str, now: u64, last_step: Option<u64>) -> Result<u64> {
        let presented: Zeroizing<String> =
            Zeroizing::new(code.chars().filter(|c| !c.is_whitespace()).collect());
        if presented.len() != self.digits as usize || !presented.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(TrustError::BadCode);
        }
        let current = self.step(now);
        let mut accepted = None;
        let mut reused = false;
        for step in current.saturating_sub(TOTP_SKEW)..=current.saturating_add(TOTP_SKEW) {
            if ct_eq(self.code_for_step(step).as_bytes(), presented.as_bytes()) {
                if last_step.is_none_or(|last| step > last) {
                    accepted = Some(step);
                } else {
                    reused = true;
                }
            }
        }
        match accepted {
            Some(step) => Ok(step),
            None if reused => Err(TrustError::CodeReused),
            None => Err(TrustError::BadCode),
        }
    }

    pub fn uri(&self, issuer: &str, account: &str) -> Zeroizing<String> {
        let issuer = percent_encode(issuer);
        Zeroizing::new(format!(
            "otpauth://totp/{issuer}:{}?secret={}&issuer={issuer}&algorithm=SHA1&digits={}&period={TOTP_PERIOD}",
            percent_encode(account),
            self.secret.to_base32().as_str(),
            self.digits,
        ))
    }
}

fn hotp(secret: &[u8], counter: u64, digits: u32) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC takes keys of any length");
    mac.update(&counter.to_be_bytes());
    let hash = mac.finalize().into_bytes();
    let offset = usize::from(hash[hash.len() - 1] & 0x0f);
    let word = u32::from_be_bytes([
        hash[offset],
        hash[offset + 1],
        hash[offset + 2],
        hash[offset + 3],
    ]);
    (word & 0x7fff_ffff) % 10u32.pow(digits)
}

fn percent_encode(text: &str) -> String {
    text.bytes()
        .fold(String::with_capacity(text.len()), |mut out, b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                out.push(char::from(b));
            } else {
                let _ = write!(out, "%{b:02X}");
            }
            out
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rfc_totp() -> Totp {
        Totp::new(TotpSecret::from_bytes(b"12345678901234567890"))
            .with_digits(8)
            .unwrap()
    }

    #[test]
    fn rfc6238_sha1_vectors() {
        let totp = rfc_totp();
        for (t, code) in [
            (59, "94287082"),
            (1_111_111_109, "07081804"),
            (1_111_111_111, "14050471"),
            (1_234_567_890, "89005924"),
            (2_000_000_000, "69279037"),
            (20_000_000_000, "65353130"),
        ] {
            assert_eq!(totp.code_at(t), code, "T={t}");
            assert_eq!(totp.verify(code, t, None).unwrap(), t / 30);
        }
    }

    #[test]
    fn window_and_reuse() {
        let totp = Totp::new(TotpSecret::generate());
        let now = 1_700_000_000;
        let step = totp.step(now);
        let code = totp.code_at(now);
        assert_eq!(code.len(), 6);
        assert_eq!(totp.verify(&code, now, None).unwrap(), step);
        assert_eq!(totp.verify(&code, now + 30, None).unwrap(), step);
        assert_eq!(totp.verify(&code, now - 30, None).unwrap(), step);
        assert_eq!(
            totp.verify(&code, now, Some(step)).unwrap_err(),
            TrustError::CodeReused
        );
        assert_eq!(
            totp.verify(&totp.code_at(now - 30), now, Some(step))
                .unwrap_err(),
            TrustError::CodeReused
        );
        assert_eq!(
            totp.verify(&totp.code_at(now + 30), now, Some(step))
                .unwrap(),
            step + 1
        );
        let stale = totp.code_at(now - 60);
        if stale != code && stale != totp.code_at(now - 30) && stale != totp.code_at(now + 30) {
            assert_eq!(
                totp.verify(&stale, now, None).unwrap_err(),
                TrustError::BadCode
            );
        }
        let spaced = format!("{} {}", &code[..3], &code[3..]);
        assert_eq!(totp.verify(&spaced, now, None).unwrap(), step);
        assert_eq!(
            totp.verify("12345", now, None).unwrap_err(),
            TrustError::BadCode
        );
        assert_eq!(
            totp.verify("12345a", now, None).unwrap_err(),
            TrustError::BadCode
        );
        assert_eq!(
            totp.verify("1234567", now, None).unwrap_err(),
            TrustError::BadCode
        );
        assert_eq!(totp.verify(&totp.code_at(0), 0, None).unwrap(), 0);
    }

    #[test]
    fn base32_and_uri() {
        let secret = TotpSecret::from_bytes(b"12345678901234567890");
        let encoded = secret.to_base32();
        assert_eq!(encoded.as_str(), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        let lower = encoded.to_lowercase();
        let spaced = format!("{} {}==", &lower[..8], &lower[8..]);
        assert_eq!(
            TotpSecret::from_base32(&spaced).unwrap().expose(),
            secret.expose()
        );
        assert!(TotpSecret::from_base32("GEZDGNBV").is_err());
        assert!(TotpSecret::from_base32("not base32!").is_err());
        let uri = Totp::new(secret.clone()).uri("Celliary Comb", "ann@example.com");
        assert_eq!(
            uri.as_str(),
            "otpauth://totp/Celliary%20Comb:ann%40example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Celliary%20Comb&algorithm=SHA1&digits=6&period=30"
        );
        let json = serde_json::to_string(&secret).unwrap();
        let back: TotpSecret = serde_json::from_str(&json).unwrap();
        assert_eq!(back.expose(), secret.expose());
        assert!(!format!("{secret:?}").contains("GEZ"));
        assert!(Totp::new(secret).with_digits(9).is_err());
    }
}
