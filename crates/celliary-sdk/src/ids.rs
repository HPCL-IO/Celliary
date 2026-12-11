use celliary_core::{AppId, CellId, LevelId};
use serde::{Deserialize, Serialize};
use std::fmt;

pub const MAX_KEY: usize = 200;
pub const MAX_OP: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error(
        "invalid {what} {value:?}: use 1 to 63 characters of a-z, 0-9, '_' and '-', starting with a letter"
    )]
    Name { what: &'static str, value: String },
    #[error(
        "invalid {what} {value:?}: use 1 to 200 visible ASCII characters without '/', '|' or spaces"
    )]
    Key { what: &'static str, value: String },
    #[error("invalid operation {0:?}: use 1 to 400 visible ASCII characters without '|' or spaces")]
    Op(String),
}

pub fn valid_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-' || *c == b'_')
}

pub fn valid_key(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_KEY
        && s.bytes()
            .all(|c| c.is_ascii_graphic() && c != b'/' && c != b'|')
}

pub fn valid_op(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_OP && s.bytes().all(|c| c.is_ascii_graphic() && c != b'|')
}

pub fn check_op(s: &str) -> Result<(), IdError> {
    if valid_op(s) {
        Ok(())
    } else {
        Err(IdError::Op(s.to_string()))
    }
}

pub fn check_name(what: &'static str, s: &str) -> Result<(), IdError> {
    if valid_name(s) {
        Ok(())
    } else {
        Err(IdError::Name {
            what,
            value: s.to_string(),
        })
    }
}

pub fn check_key(what: &'static str, s: &str) -> Result<(), IdError> {
    if valid_key(s) {
        Ok(())
    } else {
        Err(IdError::Key {
            what,
            value: s.to_string(),
        })
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AppRef {
    pub level: LevelId,
    pub app: AppId,
}

impl AppRef {
    pub fn new(level: LevelId, app: AppId) -> Self {
        Self { level, app }
    }

    pub fn parse(level: &str, app: &str) -> Option<Self> {
        Some(Self {
            level: LevelId::new(level).ok()?,
            app: AppId::new(app).ok()?,
        })
    }

    pub fn key(&self) -> String {
        format!("{}/{}", self.level, self.app)
    }

    pub fn from_key(s: &str) -> Option<Self> {
        let (level, app) = s.split_once('/')?;
        Self::parse(level, app)
    }
}

impl fmt::Display for AppRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.level, self.app)
    }
}

impl fmt::Debug for AppRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "app:{}/{}", self.level, self.app)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UnitRef {
    pub kind: String,
    pub unit: String,
}

impl UnitRef {
    pub fn new(kind: impl Into<String>, unit: impl Into<String>) -> Result<Self, IdError> {
        let (kind, unit) = (kind.into(), unit.into());
        check_name("kind", &kind)?;
        check_key("unit", &unit)?;
        Ok(Self { kind, unit })
    }

    pub fn check(&self) -> Result<(), IdError> {
        check_name("kind", &self.kind)?;
        check_key("unit", &self.unit)
    }

    pub fn key(&self) -> String {
        format!("{}/{}", self.kind, self.unit)
    }

    pub fn from_key(s: &str) -> Option<Self> {
        let (kind, unit) = s.split_once('/')?;
        Self::new(kind, unit).ok()
    }
}

impl fmt::Display for UnitRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.kind, self.unit)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recipient {
    Unit(UnitRef),
    Cell(CellId),
}

impl Recipient {
    pub fn key(&self) -> String {
        match self {
            Recipient::Unit(u) => format!("unit:{}", u.key()),
            Recipient::Cell(c) => format!("cell:{c}"),
        }
    }

    pub fn check(&self) -> Result<(), IdError> {
        match self {
            Recipient::Unit(u) => u.check(),
            Recipient::Cell(_) => Ok(()),
        }
    }
}

pub fn journal_kind(app: &AppRef, kind: &str) -> String {
    format!("{}/{}/{kind}", app.level, app.app)
}

pub fn split_journal_kind(s: &str) -> Option<(AppRef, String)> {
    let mut it = s.splitn(3, '/');
    let level = it.next()?;
    let app = it.next()?;
    let kind = it.next()?;
    if !valid_name(kind) {
        return None;
    }
    Some((AppRef::parse(level, app)?, kind.to_string()))
}

pub fn journal_unit_key(app: &AppRef, unit: &UnitRef) -> String {
    celliary_core::unit_key(&journal_kind(app, &unit.kind), &unit.unit)
}

pub fn journal_name(app: &AppRef, space: &str, name: &str) -> String {
    format!("{}/{}/{space}/{name}", app.level, app.app)
}

pub fn split_journal_name(s: &str) -> Option<(AppRef, String, String)> {
    let mut it = s.splitn(4, '/');
    let level = it.next()?;
    let app = it.next()?;
    let space = it.next()?;
    let name = it.next()?;
    if !valid_name(space) || !valid_key(name) {
        return None;
    }
    Some((
        AppRef::parse(level, app)?,
        space.to_string(),
        name.to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> AppRef {
        AppRef::parse("prod", "chat").unwrap()
    }

    #[test]
    fn names_and_keys_are_checked() {
        assert!(valid_name("room"));
        assert!(valid_name("user_name-2"));
        assert!(!valid_name("Room"));
        assert!(!valid_name("2room"));
        assert!(!valid_name(""));
        assert!(valid_key("a1b2-C3.d4~e:f@g+h=i"));
        assert!(!valid_key("a/b"));
        assert!(!valid_key("a b"));
        assert!(!valid_key("a|b"));
        assert!(!valid_key(&"x".repeat(MAX_KEY + 1)));
        assert!(valid_op("merge/17/msg/m1"));
        assert!(!valid_op("a|b"));
        assert!(!valid_op("a b"));
        assert!(check_op(&"x".repeat(MAX_OP + 1)).is_err());
        assert!(UnitRef::new("Room", "x").is_err());
        assert!(UnitRef::new("room", "x/y").is_err());
    }

    #[test]
    fn journal_encodings_round_trip() {
        let k = journal_kind(&app(), "room");
        assert_eq!(k, "prod/chat/room");
        assert_eq!(split_journal_kind(&k), Some((app(), "room".to_string())));
        let u = UnitRef::new("room", "r-1").unwrap();
        assert_eq!(journal_unit_key(&app(), &u), "prod/chat/room/r-1");
        let n = journal_name(&app(), "username", "alice");
        assert_eq!(
            split_journal_name(&n),
            Some((app(), "username".to_string(), "alice".to_string()))
        );
        assert_eq!(split_journal_kind("plain"), None);
        assert_eq!(split_journal_name("prod/chat/username"), None);
        assert_eq!(UnitRef::from_key(&u.key()), Some(u));
        assert_eq!(AppRef::from_key(&app().key()), Some(app()));
    }

    #[test]
    fn recipients_have_distinct_keys() {
        let u = Recipient::Unit(UnitRef::new("room", "madrid").unwrap());
        let c = Recipient::Cell(CellId::new("madrid").unwrap());
        assert_ne!(u.key(), c.key());
        let text = serde_json::to_string(&u).unwrap();
        assert_eq!(text, r#"{"unit":{"kind":"room","unit":"madrid"}}"#);
        assert_eq!(serde_json::from_str::<Recipient>(&text).unwrap(), u);
    }
}
