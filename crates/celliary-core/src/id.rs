use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "invalid {kind} id {value:?}: use 1 to 63 characters of a-z, 0-9 and '-', starting with a letter and not ending with '-'"
)]
pub struct IdError {
    pub kind: &'static str,
    pub value: String,
}

pub fn valid(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && !s.ends_with('-')
}

macro_rules! id_type {
    ($name:ident, $kind:literal) => {
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn new(s: impl Into<String>) -> Result<Self, IdError> {
                let s = s.into();
                if valid(&s) {
                    Ok(Self(s))
                } else {
                    Err(IdError {
                        kind: $kind,
                        value: s,
                    })
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;
            fn try_from(s: String) -> Result<Self, IdError> {
                Self::new(s)
            }
        }

        impl TryFrom<&str> for $name {
            type Error = IdError;
            fn try_from(s: &str) -> Result<Self, IdError> {
                Self::new(s)
            }
        }

        impl From<$name> for String {
            fn from(v: $name) -> String {
                v.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}:{}", $kind, self.0)
            }
        }

        impl std::str::FromStr for $name {
            type Err = IdError;
            fn from_str(s: &str) -> Result<Self, IdError> {
                Self::new(s)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

id_type!(CombId, "comb");
id_type!(CellId, "cell");
id_type!(SiteId, "site");
id_type!(ServerId, "server");
id_type!(LevelId, "level");
id_type!(AppId, "app");
id_type!(AdminId, "admin");
id_type!(ZoneId, "zone");
id_type!(ObjectId, "object");

impl ObjectId {
    pub fn generate(prefix: &str) -> Self {
        let raw = uuid::Uuid::now_v7().simple().to_string();
        Self::new(format!("{prefix}-{raw}")).expect("generated id is valid")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_validate() {
        assert!(CellId::new("madrid").is_ok());
        assert!(CellId::new("madrid-1").is_ok());
        assert!(CellId::new("Madrid").is_err());
        assert!(CellId::new("1madrid").is_err());
        assert!(CellId::new("madrid-").is_err());
        assert!(CellId::new("").is_err());
        assert!(CellId::new("a".repeat(64)).is_err());
        let generated = ObjectId::generate("rel");
        assert!(generated.as_str().starts_with("rel-"));
    }

    #[test]
    fn ids_roundtrip_through_json() {
        let id = ServerId::new("mad-a-1").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"mad-a-1\"");
        let back: ServerId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
        assert!(serde_json::from_str::<ServerId>("\"BAD\"").is_err());
    }
}
