use celliary_core::Entry;
use parking_lot::Mutex;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

const ENTRIES: TableDefinition<(&str, u64), &[u8]> = TableDefinition::new("entries");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("store: {0}")]
    Db(String),
    #[error("store: bad record: {0}")]
    Decode(String),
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

#[derive(Clone)]
pub struct Store {
    backend: Backend,
}

#[derive(Clone)]
enum Backend {
    Disk(Arc<Database>),
    Memory(Arc<Mutex<MemoryStore>>),
}

#[derive(Default)]
struct MemoryStore {
    entries: BTreeMap<(String, u64), Vec<u8>>,
    meta: BTreeMap<String, Vec<u8>>,
}

impl Store {
    pub fn memory() -> Self {
        Self {
            backend: Backend::Memory(Arc::default()),
        }
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent).map_err(|e| StoreError::Db(e.to_string()))?;
        }
        let db = Database::create(path)?;
        let tx = db.begin_write()?;
        {
            tx.open_table(ENTRIES)?;
            tx.open_table(META)?;
        }
        tx.commit()?;
        Ok(Self {
            backend: Backend::Disk(Arc::new(db)),
        })
    }

    pub fn put_entries(&self, entries: &[Entry]) -> Result<(), StoreError> {
        if entries.is_empty() {
            return Ok(());
        }
        let encoded: Vec<(String, u64, Vec<u8>)> = entries
            .iter()
            .map(|e| {
                (
                    e.id.origin.to_string(),
                    e.id.seq,
                    serde_json::to_vec(e).expect("entry serialises"),
                )
            })
            .collect();
        match &self.backend {
            Backend::Memory(m) => {
                let mut m = m.lock();
                for (o, s, b) in encoded {
                    m.entries.insert((o, s), b);
                }
                Ok(())
            }
            Backend::Disk(db) => {
                let tx = db.begin_write()?;
                {
                    let mut t = tx.open_table(ENTRIES)?;
                    for (o, s, b) in &encoded {
                        t.insert((o.as_str(), *s), b.as_slice())?;
                    }
                }
                tx.commit()?;
                Ok(())
            }
        }
    }

    pub fn load_entries(&self) -> Result<Vec<Entry>, StoreError> {
        let decode = |b: &[u8]| {
            serde_json::from_slice::<Entry>(b).map_err(|e| StoreError::Decode(e.to_string()))
        };
        match &self.backend {
            Backend::Memory(m) => m.lock().entries.values().map(|b| decode(b)).collect(),
            Backend::Disk(db) => {
                let tx = db.begin_read()?;
                let t = tx.open_table(ENTRIES)?;
                let mut out = Vec::new();
                for row in t.iter()? {
                    let (_, v) = row?;
                    out.push(decode(v.value())?);
                }
                Ok(out)
            }
        }
    }

    pub fn meta_put(&self, key: &str, value: &[u8]) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Memory(m) => {
                m.lock().meta.insert(key.to_string(), value.to_vec());
                Ok(())
            }
            Backend::Disk(db) => {
                let tx = db.begin_write()?;
                {
                    let mut t = tx.open_table(META)?;
                    t.insert(key, value)?;
                }
                tx.commit()?;
                Ok(())
            }
        }
    }

    pub fn meta_get(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        match &self.backend {
            Backend::Memory(m) => Ok(m.lock().meta.get(key).cloned()),
            Backend::Disk(db) => {
                let tx = db.begin_read()?;
                let t = tx.open_table(META)?;
                Ok(t.get(key)?.map(|v| v.value().to_vec()))
            }
        }
    }

    pub fn meta_delete(&self, key: &str) -> Result<(), StoreError> {
        match &self.backend {
            Backend::Memory(m) => {
                m.lock().meta.remove(key);
                Ok(())
            }
            Backend::Disk(db) => {
                let tx = db.begin_write()?;
                {
                    let mut t = tx.open_table(META)?;
                    t.remove(key)?;
                }
                tx.commit()?;
                Ok(())
            }
        }
    }

    pub fn meta_scan(&self, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        match &self.backend {
            Backend::Memory(m) => Ok(m
                .lock()
                .meta
                .range(prefix.to_string()..)
                .take_while(|(k, _)| k.starts_with(prefix))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()),
            Backend::Disk(db) => {
                let tx = db.begin_read()?;
                let t = tx.open_table(META)?;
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
        }
    }
}
