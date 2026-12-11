use crate::handoff::app_tag;
use crate::ids::{AppRef, UnitRef};
use crate::store::{Batch, Db, StoreError};
use celliary_core::{CellId, ServerId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelState {
    Fencing,
    Exporting,
    Shipping,
    Importing,
    Activated,
    Done,
    Aborting,
    Aborted,
    Failed,
}

impl RelState {
    pub fn finished(self) -> bool {
        matches!(self, RelState::Done | RelState::Aborted | RelState::Failed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relocation {
    pub id: String,
    pub app: AppRef,
    pub unit: UnitRef,
    pub from: CellId,
    pub to: CellId,
    pub epoch: u64,
    pub new_epoch: u64,
    pub state: RelState,
    pub coordinator: ServerId,
    pub target: Option<ServerId>,
    pub digest: Option<String>,
    pub fenced: BTreeSet<ServerId>,
    pub reason: String,
    pub abort: bool,
    #[serde(default)]
    pub recorded: bool,
    pub started_ms: u64,
    pub updated_ms: u64,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InState {
    Importing,
    Active,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Incoming {
    pub id: String,
    pub app: AppRef,
    pub unit: UnitRef,
    pub from: CellId,
    pub to: CellId,
    pub new_epoch: u64,
    pub coordinator: ServerId,
    pub digest: String,
    pub state: InState,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fence {
    pub app: AppRef,
    pub unit: UnitRef,
    pub epoch: u64,
    pub relocation: String,
    pub coordinator: ServerId,
    pub to: CellId,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    pub relocation: String,
    pub to: CellId,
    pub at_ms: u64,
}

pub fn new_id(coordinator: &ServerId) -> String {
    format!("{coordinator}~{}", uuid::Uuid::now_v7().simple())
}

pub fn coordinator_of(id: &str) -> Option<ServerId> {
    let (server, rest) = id.split_once('~')?;
    if rest.is_empty() || !rest.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    ServerId::new(server).ok()
}

fn unit_tag(app: &AppRef, unit: &UnitRef) -> String {
    format!("{}|{}", app_tag(app), unit.key())
}

fn src_key(id: &str) -> String {
    format!("r.src/{id}")
}

fn dst_key(id: &str) -> String {
    format!("r.dst/{id}")
}

fn bundle_key(id: &str) -> String {
    format!("r.bundle/{id}")
}

fn fence_key(app: &AppRef, unit: &UnitRef) -> String {
    format!("r.fence/{}", unit_tag(app, unit))
}

fn moved_key(app: &AppRef, unit: &UnitRef, epoch: u64) -> String {
    format!("r.moved/{}|{epoch:020}", unit_tag(app, unit))
}

pub fn save(db: &Db, r: &Relocation) -> Result<(), StoreError> {
    let mut b = Batch::new();
    b.put(src_key(&r.id), r);
    db.commit(b)
}

pub fn load(db: &Db, id: &str) -> Result<Option<Relocation>, StoreError> {
    db.get(&src_key(id))
}

pub fn all(db: &Db) -> Result<Vec<Relocation>, StoreError> {
    Ok(db
        .scan::<Relocation>("r.src/")?
        .into_iter()
        .map(|(_, r)| r)
        .collect())
}

pub fn active_for(db: &Db, app: &AppRef, unit: &UnitRef) -> Result<Option<Relocation>, StoreError> {
    Ok(all(db)?
        .into_iter()
        .find(|r| &r.app == app && &r.unit == unit && !r.state.finished()))
}

pub fn remove(db: &Db, id: &str) -> Result<(), StoreError> {
    let mut b = Batch::new();
    b.delete(src_key(id)).delete(bundle_key(id));
    db.commit(b)
}

pub fn put_bundle(db: &Db, id: &str, bundle_b64: &str) -> Result<(), StoreError> {
    let mut b = Batch::new();
    b.put(bundle_key(id), &bundle_b64);
    db.commit(b)
}

pub fn bundle(db: &Db, id: &str) -> Result<Option<String>, StoreError> {
    db.get(&bundle_key(id))
}

pub fn drop_bundle(db: &Db, id: &str) -> Result<(), StoreError> {
    let mut b = Batch::new();
    b.delete(bundle_key(id));
    db.commit(b)
}

pub fn incoming(db: &Db, id: &str) -> Result<Option<Incoming>, StoreError> {
    db.get(&dst_key(id))
}

pub fn incomings(db: &Db) -> Result<Vec<Incoming>, StoreError> {
    Ok(db
        .scan::<Incoming>("r.dst/")?
        .into_iter()
        .map(|(_, r)| r)
        .collect())
}

pub fn save_incoming(db: &Db, r: &Incoming) -> Result<(), StoreError> {
    let mut b = Batch::new();
    b.put(dst_key(&r.id), r);
    db.commit(b)
}

pub fn remove_incoming(db: &Db, id: &str) -> Result<(), StoreError> {
    let mut b = Batch::new();
    b.delete(dst_key(id));
    db.commit(b)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum FenceResult {
    Fenced,
    Busy { relocation: String },
}

pub fn fence(db: &Db, f: &Fence) -> Result<FenceResult, StoreError> {
    let _g = db.lock();
    let key = fence_key(&f.app, &f.unit);
    if let Some(old) = db.get::<Fence>(&key)?
        && old.relocation != f.relocation
        && old.epoch >= f.epoch
    {
        return Ok(FenceResult::Busy {
            relocation: old.relocation,
        });
    }
    let mut b = Batch::new();
    b.put(key, f);
    db.commit(b)?;
    Ok(FenceResult::Fenced)
}

pub fn unfence(
    db: &Db,
    app: &AppRef,
    unit: &UnitRef,
    relocation: &str,
    moved_to: Option<&CellId>,
    now_ms: u64,
) -> Result<bool, StoreError> {
    let _g = db.lock();
    let key = fence_key(app, unit);
    let Some(old) = db.get::<Fence>(&key)? else {
        return Ok(false);
    };
    if old.relocation != relocation {
        return Ok(false);
    }
    let mut b = Batch::new();
    b.delete(key);
    if let Some(to) = moved_to {
        b.put(
            moved_key(app, unit, old.epoch),
            &Moved {
                relocation: relocation.to_string(),
                to: to.clone(),
                at_ms: now_ms,
            },
        );
    }
    db.commit(b)?;
    Ok(true)
}

pub fn fence_of(db: &Db, app: &AppRef, unit: &UnitRef) -> Result<Option<Fence>, StoreError> {
    db.get(&fence_key(app, unit))
}

pub fn fences(db: &Db) -> Result<Vec<Fence>, StoreError> {
    Ok(db
        .scan::<Fence>("r.fence/")?
        .into_iter()
        .map(|(_, f)| f)
        .collect())
}

pub fn drop_fence(db: &Db, f: &Fence) -> Result<(), StoreError> {
    let mut b = Batch::new();
    b.delete(fence_key(&f.app, &f.unit));
    db.commit(b)
}

pub fn was_moved(db: &Db, app: &AppRef, unit: &UnitRef, epoch: u64) -> Result<bool, StoreError> {
    Ok(db.get::<Moved>(&moved_key(app, unit, epoch))?.is_some())
}

pub fn gc_moved(db: &Db, now_ms: u64, retention_ms: u64) -> Result<usize, StoreError> {
    let mut b = Batch::new();
    for (k, m) in db.scan::<Moved>("r.moved/")? {
        if now_ms.saturating_sub(m.at_ms) > retention_ms {
            b.delete(k);
        }
    }
    let n = b.ops.len();
    db.commit(b)?;
    Ok(n)
}

pub fn digest(bundle: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bundle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn app() -> AppRef {
        AppRef::parse("prod", "chat").unwrap()
    }

    fn fence_rec(rel: &str, epoch: u64) -> Fence {
        Fence {
            app: app(),
            unit: UnitRef::new("room", "r1").unwrap(),
            epoch,
            relocation: rel.into(),
            coordinator: ServerId::new("madrid-a-1").unwrap(),
            to: CellId::new("frankfurt").unwrap(),
            at_ms: 1,
        }
    }

    #[test]
    fn ids_name_their_coordinator() {
        let s = ServerId::new("madrid-a-1").unwrap();
        let id = new_id(&s);
        assert_eq!(coordinator_of(&id), Some(s));
        assert_eq!(coordinator_of("nonsense"), None);
        assert_eq!(coordinator_of("madrid-a-1~a/b"), None);
    }

    #[test]
    fn a_unit_has_one_fence_at_a_time() {
        let db = Db::memory();
        assert_eq!(fence(&db, &fence_rec("a", 5)).unwrap(), FenceResult::Fenced);
        assert_eq!(fence(&db, &fence_rec("a", 5)).unwrap(), FenceResult::Fenced);
        assert_eq!(
            fence(&db, &fence_rec("b", 5)).unwrap(),
            FenceResult::Busy {
                relocation: "a".into()
            }
        );
        assert_eq!(fence(&db, &fence_rec("c", 6)).unwrap(), FenceResult::Fenced);
        let u = UnitRef::new("room", "r1").unwrap();
        assert!(!unfence(&db, &app(), &u, "a", None, 2).unwrap());
        let to = CellId::new("frankfurt").unwrap();
        assert!(unfence(&db, &app(), &u, "c", Some(&to), 2).unwrap());
        assert!(was_moved(&db, &app(), &u, 6).unwrap());
        assert!(!was_moved(&db, &app(), &u, 5).unwrap());
        assert_eq!(gc_moved(&db, 10, 100).unwrap(), 0);
        assert_eq!(gc_moved(&db, 1_000, 100).unwrap(), 1);
    }

    proptest! {
        #[test]
        fn racing_coordinators_never_both_fence_every_server(order in prop::collection::vec(any::<bool>(), 1..12)) {
            let servers: Vec<Db> = order.iter().map(|_| Db::memory()).collect();
            let mut won_a = 0;
            let mut won_b = 0;
            for (db, a_first) in servers.iter().zip(&order) {
                let (first, second) = if *a_first { ("a", "b") } else { ("b", "a") };
                let r1 = fence(db, &fence_rec(first, 7)).unwrap();
                let r2 = fence(db, &fence_rec(second, 7)).unwrap();
                prop_assert_eq!(r1, FenceResult::Fenced);
                let busy = matches!(r2, FenceResult::Busy { .. });
                prop_assert!(busy);
                if *a_first { won_a += 1 } else { won_b += 1 }
            }
            let all = servers.len();
            prop_assert!(!(won_a == all && won_b == all));
            prop_assert!(won_a < all || won_b == 0);
        }
    }
}
