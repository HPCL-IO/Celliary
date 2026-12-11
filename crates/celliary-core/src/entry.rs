use crate::action::{Action, root_message, root_message_of};
use crate::crypto::{self, CryptoError, KeyPair};
use crate::hlc::Hlc;
use crate::id::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

pub const GENESIS: &str = "genesis";

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EntryId {
    pub origin: ServerId,
    pub seq: u64,
}

impl fmt::Debug for EntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.origin, self.seq)
    }
}

impl fmt::Display for EntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.origin, self.seq)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Author {
    Root,
    Admin(AdminId),
    Controller(CellId),
    Node(ServerId),
}

impl fmt::Display for Author {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Author::Root => f.write_str("root"),
            Author::Admin(a) => write!(f, "admin {a}"),
            Author::Controller(c) => write!(f, "controller of {c}"),
            Author::Node(s) => write!(f, "server {s}"),
        }
    }
}

pub type VersionVector = BTreeMap<ServerId, u64>;

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: EntryId,
    pub hlc: Hlc,
    pub cell: Option<CellId>,
    pub author: Author,
    pub seen: VersionVector,
    pub action: Action,
    pub split_confirmed: bool,
    pub root_sigs: Vec<String>,
    pub sig: String,
    raw: Option<Value>,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.hlc == other.hlc
            && self.cell == other.cell
            && self.author == other.author
            && self.seen == other.seen
            && self.action == other.action
            && self.split_confirmed == other.split_confirmed
            && self.root_sigs == other.root_sigs
            && self.sig == other.sig
    }
}

#[derive(Serialize)]
struct EntryOut<'a> {
    id: &'a EntryId,
    hlc: &'a Hlc,
    cell: &'a Option<CellId>,
    author: &'a Author,
    seen: &'a VersionVector,
    action: ActionOut<'a>,
    split_confirmed: bool,
    root_sigs: &'a Vec<String>,
    sig: &'a str,
}

enum ActionOut<'a> {
    Received(&'a Value),
    Parsed(&'a Action),
}

impl Serialize for ActionOut<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            ActionOut::Received(v) => v.serialize(s),
            ActionOut::Parsed(a) => a.serialize(s),
        }
    }
}

#[derive(Deserialize)]
struct EntryIn {
    id: EntryId,
    hlc: Hlc,
    cell: Option<CellId>,
    author: Author,
    seen: VersionVector,
    action: Value,
    split_confirmed: bool,
    root_sigs: Vec<String>,
    sig: String,
}

impl Serialize for Entry {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let action = match &self.raw {
            Some(v) => ActionOut::Received(v),
            None => ActionOut::Parsed(&self.action),
        };
        EntryOut {
            id: &self.id,
            hlc: &self.hlc,
            cell: &self.cell,
            author: &self.author,
            seen: &self.seen,
            action,
            split_confirmed: self.split_confirmed,
            root_sigs: &self.root_sigs,
            sig: &self.sig,
        }
        .serialize(s)
    }
}

impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let w = EntryIn::deserialize(d)?;
        let (action, raw) = match Action::deserialize(&w.action) {
            Ok(a) => {
                let same = serde_json::to_value(&a).is_ok_and(|v| v == w.action);
                (a, (!same).then_some(w.action))
            }
            Err(_) => {
                let kind = w
                    .action
                    .get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or_default()
                    .to_string();
                (Action::Unknown { kind }, Some(w.action))
            }
        };
        Ok(Entry {
            id: w.id,
            hlc: w.hlc,
            cell: w.cell,
            author: w.author,
            seen: w.seen,
            action,
            split_confirmed: w.split_confirmed,
            root_sigs: w.root_sigs,
            sig: w.sig,
            raw,
        })
    }
}

pub fn canonical_json(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (n, k) in keys.into_iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).expect("string serialises"));
                out.push(':');
                write_canonical(&m[k], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (n, item) in items.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&serde_json::to_string(other).expect("value serialises")),
    }
}

#[derive(Serialize)]
struct Signed<'a> {
    id: &'a EntryId,
    hlc: &'a Hlc,
    cell: &'a Option<CellId>,
    author: &'a Author,
    seen: &'a VersionVector,
    action: &'a RawValue,
    split_confirmed: bool,
    root_sigs: &'a Vec<String>,
}

pub struct Unsigned {
    pub id: EntryId,
    pub hlc: Hlc,
    pub cell: Option<CellId>,
    pub author: Author,
    pub seen: VersionVector,
    pub action: Action,
    pub split_confirmed: bool,
    pub root_sigs: Vec<String>,
}

impl Unsigned {
    pub fn sign(self, key: &KeyPair) -> Entry {
        let mut entry = Entry {
            id: self.id,
            hlc: self.hlc,
            cell: self.cell,
            author: self.author,
            seen: self.seen,
            action: self.action,
            split_confirmed: self.split_confirmed,
            root_sigs: self.root_sigs,
            sig: String::new(),
            raw: None,
        };
        entry.sig = key.sign_b64(&entry.signing_bytes());
        entry
    }
}

impl Entry {
    pub fn action_value(&self) -> Value {
        match &self.raw {
            Some(v) => v.clone(),
            None => serde_json::to_value(&self.action).expect("action serialises"),
        }
    }

    pub fn set_action(&mut self, action: Action) {
        self.action = action;
        self.raw = None;
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self.action, Action::Unknown { .. })
    }

    pub fn signing_bytes(&self) -> Vec<u8> {
        let action = RawValue::from_string(canonical_json(&self.action_value()))
            .expect("canonical json is valid");
        let mut out = b"celliary-entry-v1\n".to_vec();
        out.extend(
            serde_json::to_vec(&Signed {
                id: &self.id,
                hlc: &self.hlc,
                cell: &self.cell,
                author: &self.author,
                seen: &self.seen,
                action: &action,
                split_confirmed: self.split_confirmed,
                root_sigs: &self.root_sigs,
            })
            .expect("entry serialises"),
        );
        out
    }

    pub fn verify(&self, public_b64: &str) -> Result<(), CryptoError> {
        crypto::verify_b64(public_b64, &self.signing_bytes(), &self.sig)
    }

    pub fn is_genesis(&self) -> bool {
        self.id.origin.as_str() == GENESIS
    }

    pub fn order_key(&self) -> (Hlc, &ServerId, u64) {
        (self.hlc, &self.id.origin, self.id.seq)
    }

    pub fn saw(&self, other: &EntryId) -> bool {
        self.seen.get(&other.origin).copied().unwrap_or(0) >= other.seq
    }

    pub fn root_message(&self) -> Vec<u8> {
        match &self.raw {
            Some(v) => root_message_of(v),
            None => root_message(&self.action),
        }
    }
}

pub fn order(a: &Entry, b: &Entry) -> Ordering {
    a.order_key().cmp(&b.order_key())
}

pub fn genesis_id(seq: u64) -> EntryId {
    EntryId {
        origin: ServerId::new(GENESIS).expect("genesis id is valid"),
        seq,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_covers_every_field() {
        let key = KeyPair::generate();
        let entry = Unsigned {
            id: EntryId {
                origin: ServerId::new("mad-a").unwrap(),
                seq: 1,
            },
            hlc: Hlc::new(10, 0),
            cell: Some(CellId::new("madrid").unwrap()),
            author: Author::Node(ServerId::new("mad-a").unwrap()),
            seen: VersionVector::new(),
            action: Action::Note { text: "hi".into() },
            split_confirmed: false,
            root_sigs: vec![],
        }
        .sign(&key);
        entry.verify(&key.public_b64()).unwrap();
        let mut tampered = entry.clone();
        tampered.set_action(Action::Note { text: "ho".into() });
        assert!(tampered.verify(&key.public_b64()).is_err());
        let mut tampered = entry.clone();
        tampered.split_confirmed = true;
        assert!(tampered.verify(&key.public_b64()).is_err());
        let json = serde_json::to_string(&entry).unwrap();
        let back: Entry = serde_json::from_str(&json).unwrap();
        back.verify(&key.public_b64()).unwrap();
    }

    #[test]
    fn entries_from_a_newer_version_keep_their_fields_and_signature() {
        let key = KeyPair::generate();
        let entry = Unsigned {
            id: EntryId {
                origin: ServerId::new("mad-a").unwrap(),
                seq: 7,
            },
            hlc: Hlc::new(10, 0),
            cell: Some(CellId::new("madrid").unwrap()),
            author: Author::Node(ServerId::new("mad-a").unwrap()),
            seen: VersionVector::new(),
            action: Action::Note { text: "hi".into() },
            split_confirmed: false,
            root_sigs: vec![],
        }
        .sign(&key);
        let newer = |action: &str| {
            let mut v: serde_json::Value = serde_json::to_value(&entry).unwrap();
            v["action"] = serde_json::from_str(action).unwrap();
            let mut e: Entry = serde_json::from_value(v).unwrap();
            e.sig = key.sign_b64(&e.signing_bytes());
            let pretty = serde_json::to_string_pretty(&e).unwrap();
            let again: Entry = serde_json::from_str(&pretty).unwrap();
            again.verify(&key.public_b64()).unwrap();
            let through_value: Entry =
                serde_json::from_value(serde_json::to_value(&again).unwrap()).unwrap();
            through_value.verify(&key.public_b64()).unwrap();
            again
        };
        let unknown = newer(r#"{"type":"teleport","to":"mars"}"#);
        assert_eq!(
            unknown.action,
            Action::Unknown {
                kind: "teleport".into()
            }
        );
        assert!(unknown.is_unknown());
        assert!(
            serde_json::to_string(&unknown)
                .unwrap()
                .contains(r#""to":"mars""#)
        );
        let extra = newer(r#"{"mood":"calm","type":"note","text":"hi"}"#);
        assert_eq!(extra.action, Action::Note { text: "hi".into() });
        assert!(serde_json::to_string(&extra).unwrap().contains("calm"));
        let mut changed = extra.clone();
        changed.set_action(Action::Note { text: "hi".into() });
        assert!(!serde_json::to_string(&changed).unwrap().contains("calm"));
        assert!(changed.verify(&key.public_b64()).is_err());
        let plain: Entry =
            serde_json::from_str(&serde_json::to_string_pretty(&entry).unwrap()).unwrap();
        plain.verify(&key.public_b64()).unwrap();
        assert_eq!(plain, entry);
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_depth() {
        let v: serde_json::Value =
            serde_json::from_str(r#"{ "b": [ {"z": 1, "a": 2.5} ], "a": "x\"y" }"#).unwrap();
        assert_eq!(canonical_json(&v), r#"{"a":"x\"y","b":[{"a":2.5,"z":1}]}"#);
    }
}
