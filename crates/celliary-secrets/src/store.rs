use crate::bao::Bao;
use crate::seal;
use async_trait::async_trait;
use celliary_core::*;
use celliary_duty::{MemorySecretStore, NodeHandle, SecretStore};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock, Weak};

pub const DUTY: &str = "secrets";
pub const STORE_CALL: &str = "store";

pub struct SwitchStore {
    backend: RwLock<Result<Arc<dyn SecretStore>, String>>,
}

impl Default for SwitchStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SwitchStore {
    pub fn new() -> Self {
        Self {
            backend: RwLock::new(Err("the secret store is not ready yet".into())),
        }
    }

    pub fn set(&self, backend: Arc<dyn SecretStore>) {
        *self.backend.write() = Ok(backend);
    }

    pub fn unset(&self, why: impl Into<String>) {
        *self.backend.write() = Err(why.into());
    }

    pub fn ready(&self) -> bool {
        self.backend.read().is_ok()
    }

    fn get(&self) -> Result<Arc<dyn SecretStore>, String> {
        self.backend.read().clone()
    }
}

#[async_trait]
impl SecretStore for SwitchStore {
    async fn read(&self, path: &str) -> Result<Option<BTreeMap<String, String>>, String> {
        self.get()?.read(path).await
    }

    async fn write(&self, path: &str, data: &BTreeMap<String, String>) -> Result<u64, String> {
        self.get()?.write(path, data).await
    }

    async fn delete(&self, path: &str) -> Result<(), String> {
        self.get()?.delete(path).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        self.get()?.list(prefix).await
    }
}

pub struct KvStore {
    bao: Arc<dyn Bao>,
    token: Arc<RwLock<Option<String>>>,
}

impl KvStore {
    pub fn new(bao: Arc<dyn Bao>, token: Arc<RwLock<Option<String>>>) -> Self {
        Self { bao, token }
    }

    fn token(&self) -> Result<String, String> {
        self.token
            .read()
            .clone()
            .ok_or_else(|| "OpenBao has no token yet".to_string())
    }

    pub async fn read_versioned(
        &self,
        path: &str,
    ) -> Result<Option<(u64, BTreeMap<String, String>)>, String> {
        Ok(self
            .bao
            .kv_read(&self.token()?, path)
            .await?
            .map(|e| (e.version, e.data)))
    }
}

pub async fn list_recursive(
    prefix: &str,
    mut list_dir: impl FnMut(
        String,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<String>, String>> + Send>,
    >,
) -> Result<Vec<String>, String> {
    let dir = match prefix.rfind('/') {
        Some(i) => prefix[..=i].to_string(),
        None => String::new(),
    };
    let mut out = Vec::new();
    let mut queue = vec![dir];
    while let Some(d) = queue.pop() {
        for key in list_dir(d.clone()).await? {
            let full = format!("{d}{key}");
            if key.ends_with('/') {
                if full.starts_with(prefix) || prefix.starts_with(&full) {
                    queue.push(full);
                }
            } else if full.starts_with(prefix) {
                out.push(full);
            }
        }
        if out.len() > 100_000 {
            return Err("too many secrets to list".into());
        }
    }
    out.sort();
    Ok(out)
}

#[async_trait]
impl SecretStore for KvStore {
    async fn read(&self, path: &str) -> Result<Option<BTreeMap<String, String>>, String> {
        Ok(self.read_versioned(path).await?.map(|(_, d)| d))
    }

    async fn write(&self, path: &str, data: &BTreeMap<String, String>) -> Result<u64, String> {
        self.bao.kv_write(&self.token()?, path, data).await
    }

    async fn delete(&self, path: &str) -> Result<(), String> {
        self.bao.kv_delete(&self.token()?, path).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        let token = self.token()?;
        let bao = self.bao.clone();
        list_recursive(prefix, move |dir| {
            let bao = bao.clone();
            let token = token.clone();
            Box::pin(async move { bao.kv_list(&token, &dir).await })
        })
        .await
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum StoreRequest {
    Read { path: String },
    Write { path: String, sealed: String },
    Delete { path: String },
    List { prefix: String },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StoreReply {
    #[serde(default)]
    pub sealed: Option<String>,
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub paths: Vec<String>,
}

pub fn store_context(op: &str, path: &str, to: &ServerId) -> String {
    format!("celliary-store:{op}:{path}:{to}")
}

pub async fn remote_store(
    node: &dyn NodeHandle,
    target: &ServerInfo,
    req: StoreRequest,
) -> Result<StoreReply, String> {
    let body = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
    let raw = node.call(&target.id, DUTY, STORE_CALL, body).await?;
    let state = node.state();
    let bytes = seal::verify_reply(&state, &target.id, STORE_CALL, &raw)?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub async fn remote_read(
    node: &dyn NodeHandle,
    target: &ServerInfo,
    path: &str,
) -> Result<Option<BTreeMap<String, String>>, String> {
    let reply = remote_store(
        node,
        target,
        StoreRequest::Read {
            path: path.to_string(),
        },
    )
    .await?;
    match reply.sealed {
        Some(s) => seal::open_json(
            &node.key(),
            &store_context("read", path, &node.server()),
            &s,
        ),
        None => Ok(None),
    }
}

pub async fn remote_write(
    node: &dyn NodeHandle,
    target: &ServerInfo,
    path: &str,
    data: &BTreeMap<String, String>,
) -> Result<u64, String> {
    let sealed = seal::seal_json(
        &target.public_key,
        &store_context("write", path, &target.id),
        data,
    )?;
    Ok(remote_store(
        node,
        target,
        StoreRequest::Write {
            path: path.to_string(),
            sealed,
        },
    )
    .await?
    .version)
}

pub type SharedHandle = Arc<OnceLock<Weak<dyn NodeHandle>>>;

pub struct RemoteStore {
    node: SharedHandle,
    prefer: Mutex<usize>,
}

impl RemoteStore {
    pub fn new(node: SharedHandle) -> Self {
        Self {
            node,
            prefer: Mutex::new(0),
        }
    }

    async fn run(&self, req: StoreRequest) -> Result<(Arc<dyn NodeHandle>, StoreReply), String> {
        let node = self
            .node
            .get()
            .and_then(Weak::upgrade)
            .ok_or("this server cannot reach its voters yet")?;
        let state = node.state();
        let cell = node.cell();
        let me = node.server();
        let voters: Vec<ServerInfo> = crate::names::voters(&state, &cell)
            .into_iter()
            .filter(|v| v.id != me)
            .collect();
        if voters.is_empty() {
            return Err(format!("cell {cell} has no voters"));
        }
        let start = *self.prefer.lock();
        let mut last = String::new();
        for i in 0..voters.len() {
            let v = &voters[(start + i) % voters.len()];
            match remote_store(node.as_ref(), v, req.clone()).await {
                Ok(reply) => {
                    *self.prefer.lock() = (start + i) % voters.len();
                    return Ok((node, reply));
                }
                Err(e) => last = format!("{}: {e}", v.id),
            }
        }
        Err(format!("no voter of {cell} answered: {last}"))
    }
}

#[async_trait]
impl SecretStore for RemoteStore {
    async fn read(&self, path: &str) -> Result<Option<BTreeMap<String, String>>, String> {
        let (node, reply) = self
            .run(StoreRequest::Read {
                path: path.to_string(),
            })
            .await?;
        match reply.sealed {
            Some(s) => seal::open_json(
                &node.key(),
                &store_context("read", path, &node.server()),
                &s,
            ),
            None => Ok(None),
        }
    }

    async fn write(&self, path: &str, data: &BTreeMap<String, String>) -> Result<u64, String> {
        let node = self
            .node
            .get()
            .and_then(Weak::upgrade)
            .ok_or("this server cannot reach its voters yet")?;
        let state = node.state();
        let me = node.server();
        let voters = crate::names::voters(&state, &node.cell());
        let mut last = "the cell has no other voters".to_string();
        for v in voters.iter().filter(|v| v.id != me) {
            match remote_write(node.as_ref(), v, path, data).await {
                Ok(version) => return Ok(version),
                Err(e) => last = format!("{}: {e}", v.id),
            }
        }
        Err(last)
    }

    async fn delete(&self, path: &str) -> Result<(), String> {
        self.run(StoreRequest::Delete {
            path: path.to_string(),
        })
        .await
        .map(|_| ())
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .run(StoreRequest::List {
                prefix: prefix.to_string(),
            })
            .await?
            .1
            .paths)
    }
}

pub fn shared_memory(state: &CombState, cell: &CellId) -> Arc<MemorySecretStore> {
    static STORES: OnceLock<Mutex<HashMap<String, Arc<MemorySecretStore>>>> = OnceLock::new();
    let key = format!(
        "{}/{cell}",
        state
            .comb
            .as_ref()
            .map(|c| c.root_public.as_str())
            .unwrap_or("-")
    );
    STORES
        .get_or_init(Mutex::default)
        .lock()
        .entry(key)
        .or_insert_with(|| Arc::new(MemorySecretStore::new()))
        .clone()
}

pub fn may_use(
    state: &CombState,
    me: &ServerInfo,
    from: &ServerInfo,
    write: bool,
    path: &str,
) -> Result<(), String> {
    let deny = |why: &str| Err(format!("{} may not use {path}: {why}", from.id));
    if path.is_empty() || path.contains("..") || path.starts_with('/') {
        return deny("bad path");
    }
    if from.state != ServerState::Active {
        return deny("the server is not active");
    }
    let replication =
        path.starts_with(crate::names::APP_PREFIX) || path.starts_with(crate::names::SHARED_PREFIX);
    if from.cell != me.cell {
        return if from.has(Role::Voter) && replication {
            Ok(())
        } else {
            deny("other cells only replicate application and shared secrets between voters")
        };
    }
    if from.has(Role::Voter) {
        return Ok(());
    }
    if let Some((level, Some(app), _)) = crate::names::parse_app_path(path) {
        if write {
            return deny("only voters write application secrets");
        }
        let placement = crate::names::placement_of(state);
        return if placement
            .on_server(&from.id)
            .any(|a| a.level == level && a.app == app)
        {
            Ok(())
        } else {
            deny("the application is not placed on this server")
        };
    }
    if path.starts_with(crate::names::APP_PREFIX) {
        return if write {
            deny("only voters write application secrets")
        } else {
            let level = path.split('/').nth(1).unwrap_or_default();
            let placement = crate::names::placement_of(state);
            if placement
                .on_server(&from.id)
                .any(|a| a.level.as_str() == level)
            {
                Ok(())
            } else {
                deny("no application of this level is placed on this server")
            }
        };
    }
    if path.starts_with(crate::names::CERT_PREFIX) {
        return if !write && from.has(Role::Entry) {
            Ok(())
        } else {
            deny("only entry servers read certificates")
        };
    }
    if path.starts_with(crate::names::SHARED_PREFIX) {
        return deny("shared secrets stay on voters");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bao::SimBao;

    #[tokio::test]
    async fn switch_store_waits_for_a_backend() {
        let s = SwitchStore::new();
        assert!(s.read("x").await.is_err());
        let m = Arc::new(MemorySecretStore::new());
        s.set(m);
        let mut d = BTreeMap::new();
        d.insert("k".to_string(), "v".to_string());
        assert_eq!(s.write("a/b", &d).await.unwrap(), 1);
        assert_eq!(s.read("a/b").await.unwrap(), Some(d));
        s.unset("gone");
        assert_eq!(s.read("a/b").await.unwrap_err(), "gone");
    }

    #[tokio::test]
    async fn kv_store_lists_recursively_like_the_memory_store() {
        let bao = Arc::new(SimBao::new());
        let init = bao.init(3, 2).await.unwrap();
        bao.unseal(&init.keys[0]).await.unwrap();
        bao.unseal(&init.keys[1]).await.unwrap();
        let token = bao.create_token(&init.root_token).await.unwrap();
        let kv = KvStore::new(bao, Arc::new(RwLock::new(Some(token))));
        let mem = MemorySecretStore::new();
        let d = BTreeMap::from([("value".to_string(), "x".to_string())]);
        for p in [
            "app/prod/shop/a",
            "app/prod/shop/b",
            "app/prod/web/a",
            "app/stage/x/y",
            "shared/cert/a.org",
        ] {
            kv.write(p, &d).await.unwrap();
            mem.write(p, &d).await.unwrap();
        }
        for prefix in [
            "app/",
            "app/prod/",
            "app/prod/sh",
            "shared/",
            "",
            "nothing/",
        ] {
            assert_eq!(
                kv.list(prefix).await.unwrap(),
                mem.list(prefix).await.unwrap(),
                "{prefix}"
            );
        }
        assert_eq!(
            kv.read_versioned("app/prod/shop/a")
                .await
                .unwrap()
                .unwrap()
                .0,
            1
        );
        kv.delete("app/prod/shop/a").await.unwrap();
        assert_eq!(kv.read("app/prod/shop/a").await.unwrap(), None);
    }

    #[test]
    fn workers_read_only_what_runs_on_them() {
        use celliary_core::fixture::Fixture;
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.0, -3.0);
        let fra = f.standard_cell("frankfurt", "eu", "Frankfurt", 50.0, 8.0);
        let state = f.state();
        let s = |id: &ServerId| state.servers[id].clone();
        let voter = s(&mad[0]);
        let worker = s(&mad[1]);
        let other_voter = s(&fra[0]);
        let other_worker = s(&fra[1]);
        assert!(may_use(&state, &voter, &voter, true, "services/pg/x").is_ok());
        assert!(may_use(&state, &voter, &worker, true, "services/pg/x").is_ok());
        assert!(may_use(&state, &voter, &worker, false, "shared/dns/cloudflare").is_err());
        assert!(may_use(&state, &voter, &worker, false, "app/prod/shop/smtp").is_err());
        assert!(may_use(&state, &voter, &worker, true, "app/prod/shop/smtp").is_err());
        assert!(may_use(&state, &voter, &other_voter, true, "app/prod/shop/smtp").is_ok());
        assert!(may_use(&state, &voter, &other_voter, true, "services/x").is_err());
        assert!(may_use(&state, &voter, &other_worker, false, "shared/cert/a.org").is_err());
        assert!(may_use(&state, &voter, &s(&mad[2]), false, "shared/cert/a.org").is_ok());
        assert!(may_use(&state, &voter, &voter, false, "../x").is_err());
    }
}
