use celliary_core::crypto::CryptoError;
use celliary_core::model::AdapterKind;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    #[error("invalid threshold: {k} of {n}")]
    InvalidThreshold { k: usize, n: usize },
    #[error("the secret is empty")]
    EmptySecret,
    #[error("{have} shares given, at least {need} needed")]
    TooFewShares { have: usize, need: usize },
    #[error("share index {0} appears more than once")]
    DuplicateShare(u8),
    #[error("share index 0 is invalid")]
    ZeroShareIndex,
    #[error("the shares have different or empty lengths")]
    ShareLength,
    #[error("the password must not be empty")]
    EmptyPassword,
    #[error("this key is encrypted; a password is required")]
    PasswordRequired,
    #[error("this key file is not encrypted; no password is needed")]
    PasswordNotExpected,
    #[error("wrong password")]
    WrongPassword,
    #[error("invalid code")]
    BadCode,
    #[error("this code was already used; wait for the next one")]
    CodeReused,
    #[error("too many failed attempts; locked until unix time {until}")]
    Locked { until: u64 },
    #[error("the signature does not match the public key")]
    BadSignature,
    #[error("the recovered key does not match the root public key")]
    KeyMismatch,
    #[error("sealed data does not open with this key")]
    Unseal,
    #[error("this share is released with {0}")]
    WrongUnlock(&'static str),
    #[error("key {0} is not one of the threshold keys")]
    UnknownKey(String),
    #[error("collected {have} of {need} root signatures{}", failure_list(.failures))]
    Threshold {
        have: usize,
        need: usize,
        failures: Vec<String>,
    },
    #[error("external signer failed: {0}")]
    Signer(String),
    #[error("the login challenge is unknown, used, expired or for another admin")]
    Challenge,
    #[error("the session is unknown, expired or revoked")]
    Session,
    #[error("{} is not allowed by the login policy", adapter_label(.0))]
    FactorNotAllowed(AdapterKind),
    #[error("{} is not enrolled for this admin", adapter_label(.0))]
    FactorNotEnrolled(AdapterKind),
    #[error("{0}")]
    NotSupported(&'static str),
    #[error("invalid {what}: {detail}")]
    Format { what: &'static str, detail: String },
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error("key derivation or encryption failed: {0}")]
    Cipher(String),
}

pub type Result<T> = std::result::Result<T, TrustError>;

impl TrustError {
    pub fn is_auth_failure(&self) -> bool {
        matches!(
            self,
            Self::WrongPassword | Self::BadCode | Self::CodeReused | Self::BadSignature
        )
    }

    pub(crate) fn format(what: &'static str, detail: impl Into<String>) -> Self {
        Self::Format {
            what,
            detail: detail.into(),
        }
    }
}

pub fn adapter_label(kind: &AdapterKind) -> &'static str {
    match kind {
        AdapterKind::HardwareKey => "hardware key",
        AdapterKind::KeyFile => "key file",
        AdapterKind::Password => "password",
        AdapterKind::Otp => "OTP",
        AdapterKind::Passkey => "passkey",
    }
}

fn failure_list(failures: &[String]) -> String {
    if failures.is_empty() {
        String::new()
    } else {
        format!(": {}", failures.join("; "))
    }
}
