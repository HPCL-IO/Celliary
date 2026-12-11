use parking_lot::{Mutex, MutexGuard};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

const TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("sdk");

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("sdk store: {0}")]
    Db(String),
    #[error("sdk store: bad record {key}: {message}")]
    Decode { key: String, message: String },
}

macro_rules! db_err {
    ($($t:ty),*) => {
        $(impl From<$t> for StoreError {
            fn from(e: $t) -> Self {
                StoreError::Db(e.to_string())
            }
        })*
    };
}

db_err!(
    redb::DatabaseError,
    redb::TransactionError,
    redb::TableError,
    redb::StorageError,
    redb::CommitError
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Put(String, Vec<u8>),
    Delete(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub ops: Vec<Op>,
}

impl Batch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put<T: Serialize>(&mut self, key: impl Into<String>, value: &T) -> &mut Self {
        self.ops.push(Op::Put(
            key.into(),
            serde_json::to_vec(value).expect("records serialize"),
        ));
        self
    }

    pub fn delete(&mut self, key: impl Into<String>) -> &mut Self {
        self.ops.push(Op::Delete(key.into()));
        self
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn extend(&mut self, other: Batch) {
        self.ops.extend(other.ops);
    }
}

pub trait Store: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError>;
    fn scan(&self, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, StoreError>;
    fn commit(&self, batch: Batch) -> Result<(), StoreError>;
}

#[derive(Default)]
pub struct MemStore {
    data: Mutex<BTreeMap<String, Vec<u8>>>,
    pub fail_commits: std::sync::atomic::AtomicBool,
}

impl MemStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.data.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.lock().is_empty()
    }
}

impl Store for MemStore {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.data.lock().get(key).cloned())
    }

    fn scan(&self, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        Ok(self
            .data
            .lock()
            .range(prefix.to_string()..)
            .take_while(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }

    fn commit(&self, batch: Batch) -> Result<(), StoreError> {
        if self.fail_commits.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(StoreError::Db("injected failure".into()));
        }
        let mut data = self.data.lock();
        for op in batch.ops {
            match op {
                Op::Put(k, v) => {
                    data.insert(k, v);
                }
                Op::Delete(k) => {
                    data.remove(&k);
                }
            }
        }
        Ok(())
    }
}

pub struct FileStore {
    db: Database,
}

impl FileStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent).map_err(|e| StoreError::Db(e.to_string()))?;
        }
        let db = Database::create(path)?;
        let tx = db.begin_write()?;
        {
            tx.open_table(TABLE)?;
        }
        tx.commit()?;
        Ok(Self { db })
    }
}

impl Store for FileStore {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let tx = self.db.begin_read()?;
        let t = tx.open_table(TABLE)?;
        Ok(t.get(key)?.map(|v| v.value().to_vec()))
    }

    fn scan(&self, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        let tx = self.db.begin_read()?;
        let t = tx.open_table(TABLE)?;
        let mut out = Vec::new();
        for row in t.range(prefix..)? {
            let (k, v) = row?;
            if !k.value().starts_with(prefix) {
                break;
            }
            out.push((k.value().to_string(), v.value().to_vec()));
        }
        Ok(out)
    }

    fn commit(&self, batch: Batch) -> Result<(), StoreError> {
        if batch.is_empty() {
            return Ok(());
        }
        let tx = self.db.begin_write()?;
        {
            let mut t = tx.open_table(TABLE)?;
            for op in &batch.ops {
                match op {
                    Op::Put(k, v) => {
                        t.insert(k.as_str(), v.as_slice())?;
                    }
                    Op::Delete(k) => {
                        t.remove(k.as_str())?;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct Db {
    store: Arc<dyn Store>,
    lock: Arc<Mutex<()>>,
}

impl Db {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self {
            store,
            lock: Arc::default(),
        }
    }

    pub fn memory() -> Self {
        Self::new(Arc::new(MemStore::new()))
    }

    pub fn store(&self) -> &Arc<dyn Store> {
        &self.store
    }

    pub fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock()
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, StoreError> {
        match self.store.get(key)? {
            None => Ok(None),
            Some(b) => serde_json::from_slice(&b)
                .map(Some)
                .map_err(|e| StoreError::Decode {
                    key: key.to_string(),
                    message: e.to_string(),
                }),
        }
    }

    pub fn scan<T: DeserializeOwned>(&self, prefix: &str) -> Result<Vec<(String, T)>, StoreError> {
        self.store
            .scan(prefix)?
            .into_iter()
            .map(|(k, v)| match serde_json::from_slice(&v) {
                Ok(t) => Ok((k, t)),
                Err(e) => Err(StoreError::Decode {
                    key: k,
                    message: e.to_string(),
                }),
            })
            .collect()
    }

    pub fn count(&self, prefix: &str) -> Result<usize, StoreError> {
        Ok(self.store.scan(prefix)?.len())
    }

    pub fn commit(&self, batch: Batch) -> Result<(), StoreError> {
        if batch.is_empty() {
            return Ok(());
        }
        self.store.commit(batch)
    }
}

pub fn seq_key(seq: u64) -> String {
    format!("{seq:020}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(store: Arc<dyn Store>) {
        let db = Db::new(store);
        let mut b = Batch::new();
        b.put("a/1", &1u32).put("a/2", &2u32).put("b/1", &"x");
        db.commit(b).unwrap();
        assert_eq!(db.get::<u32>("a/2").unwrap(), Some(2));
        let rows: Vec<(String, u32)> = db.scan("a/").unwrap();
        assert_eq!(rows, vec![("a/1".into(), 1), ("a/2".into(), 2)]);
        let mut b = Batch::new();
        b.delete("a/1");
        db.commit(b).unwrap();
        assert_eq!(db.count("a/").unwrap(), 1);
        assert!(db.get::<u32>("b/1").is_err());
    }

    #[test]
    fn memory_store_works() {
        exercise(Arc::new(MemStore::new()));
    }

    #[test]
    fn file_store_works_and_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sdk.redb");
        exercise(Arc::new(FileStore::open(&path).unwrap()));
        let again = Db::new(Arc::new(FileStore::open(&path).unwrap()));
        assert_eq!(again.get::<u32>("a/2").unwrap(), Some(2));
        assert_eq!(again.get::<u32>("a/1").unwrap(), None);
    }

    #[test]
    fn sequence_keys_sort_numerically() {
        assert!(seq_key(9) < seq_key(10));
        assert!(seq_key(99) < seq_key(1_000));
    }
}
