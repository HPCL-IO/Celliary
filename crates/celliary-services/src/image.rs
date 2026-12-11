use crate::naming::DUTY;
use celliary_core::*;
use celliary_duty::{DutyError, NodeHandle, Runner};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const INFO_CALL: &str = "image-info";
pub const CHUNK_CALL: &str = "image-chunk";
pub const CHUNK_BYTES: u64 = 2 * 1024 * 1024;
pub const TICK_BYTES: u64 = 64 * 1024 * 1024;
pub const ASK_PER_TICK: usize = 8;
pub const WAIT_MS: u64 = 30 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archive {
    pub image: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub archive: Option<Archive>,
    pub building: bool,
    pub wants: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRequest {
    pub image: String,
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct InfoRequest {
    image: String,
}

#[derive(Clone, Debug)]
pub struct Fetch {
    pub from: ServerId,
    pub archive: Archive,
    pub got: u64,
}

#[derive(Default)]
pub struct Sharing {
    pub fetch: Option<Fetch>,
    pub bad: BTreeSet<ServerId>,
    pub busy: bool,
    pub building: bool,
    pub wants: bool,
    pub waiting_since: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Fetching { from: ServerId, got: u64, size: u64 },
    Loading,
    Waiting { on: ServerId },
    Build,
    Failed(String),
}

fn slug(image: &str) -> String {
    image
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

pub fn dir(data_root: &str) -> PathBuf {
    Path::new(data_root).join("images")
}

pub fn archive_path(data_root: &str, image: &str) -> PathBuf {
    dir(data_root).join(format!("{}.tar.gz", slug(image)))
}

fn meta_path(data_root: &str, image: &str) -> PathBuf {
    dir(data_root).join(format!("{}.json", slug(image)))
}

fn part_path(data_root: &str, image: &str) -> PathBuf {
    dir(data_root).join(format!("{}.part", slug(image)))
}

pub fn read_meta(data_root: &str, image: &str) -> Option<Archive> {
    let text = std::fs::read_to_string(meta_path(data_root, image)).ok()?;
    let a: Archive = serde_json::from_str(&text).ok()?;
    let size = std::fs::metadata(archive_path(data_root, image))
        .ok()?
        .len();
    (a.image == image && a.size == size).then_some(a)
}

pub fn sha256_file(path: &Path) -> std::io::Result<(String, u64)> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex::encode(h.finalize()), total))
}

fn write_meta(data_root: &str, a: &Archive) -> std::io::Result<()> {
    let tmp = meta_path(data_root, &a.image).with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(a)?)?;
    std::fs::rename(tmp, meta_path(data_root, &a.image))
}

pub fn serve(
    data_root: &str,
    sharing: &Mutex<Sharing>,
    call: &str,
    body: &[u8],
) -> Result<Vec<u8>, DutyError> {
    match call {
        INFO_CALL => {
            let req: InfoRequest =
                serde_json::from_slice(body).map_err(|e| DutyError::BadRequest(e.to_string()))?;
            let (building, wants) = {
                let s = sharing.lock();
                (s.building, s.wants)
            };
            let offer = Offer {
                archive: read_meta(data_root, &req.image),
                building,
                wants,
            };
            serde_json::to_vec(&offer).map_err(|e| DutyError::Failed(e.to_string()))
        }
        CHUNK_CALL => {
            let req: ChunkRequest =
                serde_json::from_slice(body).map_err(|e| DutyError::BadRequest(e.to_string()))?;
            let a = read_meta(data_root, &req.image).ok_or_else(|| {
                DutyError::NotFound(format!("this server has no archive of {}", req.image))
            })?;
            if req.offset >= a.size || req.len == 0 {
                return Err(DutyError::BadRequest(
                    "the chunk is outside the archive".into(),
                ));
            }
            let len = req.len.min(CHUNK_BYTES).min(a.size - req.offset);
            let mut f = std::fs::File::open(archive_path(data_root, &req.image))
                .map_err(|e| DutyError::Failed(e.to_string()))?;
            f.seek(SeekFrom::Start(req.offset))
                .map_err(|e| DutyError::Failed(e.to_string()))?;
            let mut buf = vec![0u8; len as usize];
            f.read_exact(&mut buf)
                .map_err(|e| DutyError::Failed(e.to_string()))?;
            Ok(buf)
        }
        other => Err(DutyError::NotFound(format!("{DUTY}/{other}"))),
    }
}

pub fn sources(state: &CombState, cell: &CellId, me: &ServerId) -> Vec<ServerId> {
    let mut list: Vec<&ServerInfo> = state
        .servers
        .values()
        .filter(|s| &s.id != me && s.state == ServerState::Active)
        .collect();
    list.sort_by_key(|s| (&s.cell != cell, !s.has(Role::Voter), s.id.clone()));
    list.into_iter().map(|s| s.id.clone()).collect()
}

pub fn keep_archive(
    runner: Arc<dyn Runner>,
    data_root: &str,
    image: &str,
    sharing: &Arc<Mutex<Sharing>>,
) {
    if read_meta(data_root, image).is_some() {
        return;
    }
    {
        let mut s = sharing.lock();
        if s.busy || s.building {
            return;
        }
        s.busy = true;
    }
    let sharing = sharing.clone();
    let data_root = data_root.to_string();
    let image = image.to_string();
    tokio::spawn(async move {
        let path = archive_path(&data_root, &image);
        let tmp = path.with_extension("gz.tmp");
        let script = format!(
            "mkdir -p '{}' && podman save '{image}' | gzip -1 > '{}' && mv '{}' '{}'",
            dir(&data_root).display(),
            tmp.display(),
            tmp.display(),
            path.display()
        );
        let saved = runner
            .exec("sh", &["-c", &script])
            .await
            .map_err(|e| e.to_string());
        let done = match saved {
            Ok(_) => {
                let p = path.clone();
                tokio::task::spawn_blocking(move || sha256_file(&p))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()))
                    .and_then(|(sha256, size)| {
                        write_meta(
                            &data_root,
                            &Archive {
                                image: image.clone(),
                                sha256,
                                size,
                            },
                        )
                        .map_err(|e| e.to_string())
                    })
            }
            Err(e) => Err(e),
        };
        let mut s = sharing.lock();
        s.busy = false;
        s.error = done
            .err()
            .map(|e| format!("cannot archive {image} for other servers: {e}"));
    });
}

async fn search(
    node: &dyn NodeHandle,
    data_root: &str,
    image: &str,
    sharing: &Arc<Mutex<Sharing>>,
) -> Step {
    let state = node.state();
    let me = node.server();
    let bad = sharing.lock().bad.clone();
    let body = serde_json::to_vec(&InfoRequest {
        image: image.to_string(),
    })
    .unwrap_or_default();
    let mut wait_on: Option<ServerId> = None;
    for c in sources(&state, &node.cell(), &me)
        .into_iter()
        .filter(|s| !bad.contains(s))
        .take(ASK_PER_TICK)
    {
        let Ok(bytes) = node.call(&c, DUTY, INFO_CALL, body.clone()).await else {
            continue;
        };
        let Ok(offer) = serde_json::from_slice::<Offer>(&bytes) else {
            continue;
        };
        if let Some(archive) = offer.archive.filter(|a| a.image == image && a.size > 0) {
            let ready = std::fs::create_dir_all(dir(data_root))
                .and_then(|_| std::fs::write(part_path(data_root, image), b""));
            if let Err(e) = ready {
                return Step::Failed(format!("cannot keep the download: {e}"));
            }
            let size = archive.size;
            let mut s = sharing.lock();
            s.waiting_since = None;
            s.fetch = Some(Fetch {
                from: c.clone(),
                archive,
                got: 0,
            });
            return Step::Fetching {
                from: c,
                got: 0,
                size,
            };
        }
        if wait_on.is_none() && (offer.building || (offer.wants && c < me)) {
            wait_on = Some(c);
        }
    }
    let Some(on) = wait_on else {
        sharing.lock().waiting_since = None;
        return Step::Build;
    };
    let now = node.now_ms();
    let mut s = sharing.lock();
    let since = *s.waiting_since.get_or_insert(now);
    if now.saturating_sub(since) > WAIT_MS {
        Step::Build
    } else {
        Step::Waiting { on }
    }
}

fn drop_fetch(sharing: &Mutex<Sharing>, part: &Path, from: &ServerId, why: String) -> Step {
    let mut s = sharing.lock();
    s.fetch = None;
    s.bad.insert(from.clone());
    let _ = std::fs::remove_file(part);
    Step::Failed(why)
}

pub async fn fetch_step(
    node: &dyn NodeHandle,
    runner: Arc<dyn Runner>,
    data_root: &str,
    image: &str,
    sharing: &Arc<Mutex<Sharing>>,
) -> Step {
    if sharing.lock().busy {
        return Step::Loading;
    }
    let current = sharing.lock().fetch.clone();
    let Some(f) = current else {
        return search(node, data_root, image, sharing).await;
    };
    let part = part_path(data_root, image);
    let size = f.archive.size;
    let mut got = f.got;
    let mut file = match std::fs::OpenOptions::new().append(true).open(&part) {
        Ok(file) => file,
        Err(e) => {
            sharing.lock().fetch = None;
            return Step::Failed(format!("cannot open the download: {e}"));
        }
    };
    let mut budget = TICK_BYTES;
    while got < size && budget > 0 {
        let len = CHUNK_BYTES.min(size - got);
        let body = serde_json::to_vec(&ChunkRequest {
            image: image.to_string(),
            offset: got,
            len,
        })
        .unwrap_or_default();
        match node.call(&f.from, DUTY, CHUNK_CALL, body).await {
            Ok(bytes) if bytes.len() as u64 == len => {
                if let Err(e) = file.write_all(&bytes) {
                    return drop_fetch(
                        sharing,
                        &part,
                        &f.from,
                        format!("cannot write the download: {e}"),
                    );
                }
                got += len;
                budget = budget.saturating_sub(len);
            }
            Ok(bytes) => {
                return drop_fetch(
                    sharing,
                    &part,
                    &f.from,
                    format!("{} sent {} bytes instead of {len}", f.from, bytes.len()),
                );
            }
            Err(e) => {
                return drop_fetch(
                    sharing,
                    &part,
                    &f.from,
                    format!("{} stopped sending {image}: {e}", f.from),
                );
            }
        }
    }
    drop(file);
    if got < size {
        if let Some(cur) = sharing.lock().fetch.as_mut() {
            cur.got = got;
        }
        return Step::Fetching {
            from: f.from.clone(),
            got,
            size,
        };
    }
    {
        let mut s = sharing.lock();
        s.fetch = None;
        s.busy = true;
    }
    let sharing = sharing.clone();
    let data_root = data_root.to_string();
    let image = image.to_string();
    tokio::spawn(async move {
        let part = part_path(&data_root, &image);
        let p = part.clone();
        let sum = tokio::task::spawn_blocking(move || sha256_file(&p))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
        let loaded = match sum {
            Ok((sha, n)) if sha == f.archive.sha256 && n == f.archive.size => runner
                .exec("podman", &["load", "-i", &part.to_string_lossy()])
                .await
                .map_err(|e| e.to_string())
                .and_then(|_| {
                    std::fs::rename(&part, archive_path(&data_root, &image))
                        .and_then(|_| write_meta(&data_root, &f.archive))
                        .map_err(|e| e.to_string())
                }),
            Ok(_) => Err(format!(
                "the archive from {} does not match its checksum",
                f.from
            )),
            Err(e) => Err(e),
        };
        let mut s = sharing.lock();
        s.busy = false;
        match loaded {
            Ok(()) => s.error = None,
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                s.bad.insert(f.from.clone());
                s.error = Some(format!("cannot load {image}: {e}"));
            }
        }
    });
    Step::Loading
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use celliary_core::action::Draft;
    use celliary_core::crypto::KeyPair;
    use celliary_core::fixture::Fixture;
    use celliary_duty::{RunError, Running, SecretStore, UnitSpec};
    use std::collections::BTreeMap;

    const IMAGE: &str = "localhost/celliary-postgres-patroni:19";

    struct Loads(Mutex<Vec<String>>);

    #[async_trait]
    impl Runner for Loads {
        async fn running(&self) -> Result<Vec<Running>, RunError> {
            Ok(Vec::new())
        }
        async fn start(&self, _: &UnitSpec) -> Result<(), RunError> {
            Ok(())
        }
        async fn stop(&self, _: &str) -> Result<(), RunError> {
            Ok(())
        }
        async fn exec(&self, program: &str, args: &[&str]) -> Result<String, RunError> {
            self.0.lock().push(format!("{program} {}", args.join(" ")));
            Ok(String::new())
        }
        async fn write(&self, _: &Path, _: &str) -> Result<(), RunError> {
            Ok(())
        }
    }

    struct Peer {
        root: String,
        sharing: Mutex<Sharing>,
    }

    struct Node {
        me: ServerId,
        state: CombState,
        now: Mutex<u64>,
        peers: BTreeMap<ServerId, Peer>,
        calls: Mutex<Vec<(ServerId, String)>>,
    }

    #[async_trait]
    impl NodeHandle for Node {
        fn server(&self) -> ServerId {
            self.me.clone()
        }
        fn cell(&self) -> CellId {
            self.state.servers[&self.me].cell.clone()
        }
        fn now_ms(&self) -> u64 {
            *self.now.lock()
        }
        fn state(&self) -> CombState {
            self.state.clone()
        }
        fn is_controller(&self) -> bool {
            false
        }
        fn key(&self) -> KeyPair {
            KeyPair::generate()
        }
        fn data_dir(&self) -> Option<PathBuf> {
            None
        }
        fn simulated(&self) -> bool {
            false
        }
        fn runner(&self) -> Arc<dyn Runner> {
            Arc::new(Loads(Mutex::new(Vec::new())))
        }
        fn secrets(&self) -> Option<Arc<dyn SecretStore>> {
            None
        }
        fn reports(&self) -> BTreeMap<ServerId, ServerReport> {
            BTreeMap::new()
        }
        fn write(&self, _: Draft, _: bool) -> Result<Entry, String> {
            Err("not here".into())
        }
        async fn call(
            &self,
            server: &ServerId,
            duty: &str,
            call: &str,
            body: Vec<u8>,
        ) -> Result<Vec<u8>, String> {
            assert_eq!(duty, DUTY);
            self.calls.lock().push((server.clone(), call.to_string()));
            let p = self.peers.get(server).ok_or("unreachable")?;
            serve(&p.root, &p.sharing, call, &body).map_err(|e| e.to_string())
        }
    }

    fn temp(name: &str) -> String {
        let mut b = [0u8; 6];
        getrandom::fill(&mut b).unwrap();
        let p = std::env::temp_dir().join(format!("celliary-image-{name}-{}", hex::encode(b)));
        std::fs::create_dir_all(&p).unwrap();
        p.to_string_lossy().to_string()
    }

    fn archive_in(root: &str, bytes: &[u8]) -> Archive {
        std::fs::create_dir_all(dir(root)).unwrap();
        std::fs::write(archive_path(root, IMAGE), bytes).unwrap();
        let (sha256, size) = sha256_file(&archive_path(root, IMAGE)).unwrap();
        let a = Archive {
            image: IMAGE.into(),
            sha256,
            size,
        };
        write_meta(root, &a).unwrap();
        a
    }

    fn peer(name: &str) -> Peer {
        Peer {
            root: temp(name),
            sharing: Mutex::new(Sharing::default()),
        }
    }

    fn ids() -> (CombState, Vec<ServerId>) {
        let mut f = Fixture::new("acme");
        let ids = f.standard_cell("madrid", "eu", "Madrid", 40.0, -3.0);
        (f.state(), ids)
    }

    fn node(me: &ServerId, peers: BTreeMap<ServerId, Peer>) -> Node {
        Node {
            me: me.clone(),
            state: ids().0,
            now: Mutex::new(1_000),
            peers,
            calls: Mutex::new(Vec::new()),
        }
    }

    async fn settle(sharing: &Mutex<Sharing>) {
        for _ in 0..300 {
            if !sharing.lock().busy {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("still busy");
    }

    fn clean(n: &Node, me: &str) {
        if !me.is_empty() {
            let _ = std::fs::remove_dir_all(me);
        }
        for p in n.peers.values() {
            let _ = std::fs::remove_dir_all(&p.root);
        }
    }

    #[tokio::test]
    async fn a_server_copies_the_archive_from_a_peer_checks_it_and_loads_it() {
        let ids = ids().1;
        let (me, empty, holder) = (ids[1].clone(), ids[0].clone(), ids[3].clone());
        let peers: BTreeMap<ServerId, Peer> = [
            (empty.clone(), peer("empty")),
            (holder.clone(), peer("holder")),
        ]
        .into();
        let bytes: Vec<u8> = (0..(32 * CHUNK_BYTES + 123))
            .map(|i| (i % 251) as u8)
            .collect();
        let want = archive_in(&peers[&holder].root, &bytes);
        let n = node(&me, peers);
        let root = temp("me");
        let runner = Arc::new(Loads(Mutex::new(Vec::new())));
        let sharing = Arc::new(Mutex::new(Sharing::default()));
        let mut steps = Vec::new();
        for _ in 0..10 {
            let s = fetch_step(&n, runner.clone(), &root, IMAGE, &sharing).await;
            let loading = s == Step::Loading;
            steps.push(s);
            if loading {
                break;
            }
        }
        assert_eq!(
            steps,
            [
                Step::Fetching {
                    from: holder.clone(),
                    got: 0,
                    size: want.size
                },
                Step::Fetching {
                    from: holder.clone(),
                    got: TICK_BYTES,
                    size: want.size
                },
                Step::Loading
            ]
        );
        settle(&sharing).await;
        assert_eq!(sharing.lock().error, None);
        assert_eq!(read_meta(&root, IMAGE), Some(want.clone()));
        assert_eq!(std::fs::read(archive_path(&root, IMAGE)).unwrap(), bytes);
        assert_eq!(runner.0.lock().len(), 1);
        assert!(runner.0.lock()[0].starts_with("podman load -i "));
        let calls = n.calls.lock().clone();
        assert_eq!(calls[0], (empty.clone(), INFO_CALL.to_string()));
        assert_eq!(calls.iter().filter(|(_, c)| c == CHUNK_CALL).count(), 33);
        let me_too = Mutex::new(Sharing::default());
        let served = serve(
            &root,
            &me_too,
            CHUNK_CALL,
            &serde_json::to_vec(&ChunkRequest {
                image: IMAGE.into(),
                offset: want.size - 3,
                len: CHUNK_BYTES,
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(served, bytes[bytes.len() - 3..]);
        clean(&n, &root);
    }

    #[tokio::test]
    async fn a_bad_archive_is_dropped_and_its_server_is_not_asked_again() {
        let ids = ids().1;
        let (me, holder) = (ids[1].clone(), ids[0].clone());
        let peers: BTreeMap<ServerId, Peer> = [(holder.clone(), peer("holder2"))].into();
        let mut a = archive_in(&peers[&holder].root, b"not the image you are looking for");
        a.sha256 = "0".repeat(64);
        write_meta(&peers[&holder].root, &a).unwrap();
        let n = node(&me, peers);
        let root = temp("me2");
        let runner = Arc::new(Loads(Mutex::new(Vec::new())));
        let sharing = Arc::new(Mutex::new(Sharing::default()));
        assert!(matches!(
            fetch_step(&n, runner.clone(), &root, IMAGE, &sharing).await,
            Step::Fetching { .. }
        ));
        assert_eq!(
            fetch_step(&n, runner.clone(), &root, IMAGE, &sharing).await,
            Step::Loading
        );
        settle(&sharing).await;
        let err = sharing.lock().error.clone().unwrap_or_default();
        assert!(err.contains("checksum"), "{err}");
        assert!(!part_path(&root, IMAGE).exists());
        assert!(runner.0.lock().is_empty());
        assert_eq!(
            fetch_step(&n, runner.clone(), &root, IMAGE, &sharing).await,
            Step::Build
        );
        clean(&n, &root);
    }

    #[tokio::test]
    async fn only_the_first_server_that_needs_the_image_builds_it_and_the_rest_wait() {
        let ids = ids().1;
        let peers = |wants: &[usize], building: &[usize]| -> BTreeMap<ServerId, Peer> {
            ids.iter()
                .enumerate()
                .map(|(i, id)| {
                    let p = peer(&format!("p{i}"));
                    {
                        let mut s = p.sharing.lock();
                        s.wants = wants.contains(&i);
                        s.building = building.contains(&i);
                    }
                    (id.clone(), p)
                })
                .collect()
        };
        let runner = Arc::new(Loads(Mutex::new(Vec::new())));
        let root = temp("me3");

        let first = node(&ids[0], peers(&[0, 1, 2], &[]));
        let sharing = Arc::new(Mutex::new(Sharing::default()));
        assert_eq!(
            fetch_step(&first, runner.clone(), &root, IMAGE, &sharing).await,
            Step::Build
        );
        clean(&first, "");

        let second = node(&ids[1], peers(&[0, 1, 2], &[]));
        let sharing = Arc::new(Mutex::new(Sharing::default()));
        assert_eq!(
            fetch_step(&second, runner.clone(), &root, IMAGE, &sharing).await,
            Step::Waiting { on: ids[0].clone() }
        );
        *second.now.lock() += WAIT_MS + 1;
        assert_eq!(
            fetch_step(&second, runner.clone(), &root, IMAGE, &sharing).await,
            Step::Build
        );
        clean(&second, "");

        let late = node(&ids[0], peers(&[0], &[2]));
        let sharing = Arc::new(Mutex::new(Sharing::default()));
        assert_eq!(
            fetch_step(&late, runner.clone(), &root, IMAGE, &sharing).await,
            Step::Waiting { on: ids[2].clone() }
        );
        clean(&late, &root);
        assert!(runner.0.lock().is_empty());
    }
}
