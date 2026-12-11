#![allow(dead_code)]

use async_trait::async_trait;
use celliary_cell::Placement;
use celliary_core::action::Draft;
use celliary_core::crypto::KeyPair;
use celliary_core::fixture::Fixture;
use celliary_core::hlc::{HlcClock, ManualTime, TimeSource};
use celliary_core::*;
use celliary_duty::*;
use celliary_journal::{Identity, Journal, JournalConfig, Store};
use parking_lot::{Mutex, RwLock};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

#[derive(Default)]
pub struct RecRunner {
    pub commands: Mutex<Vec<String>>,
    pub files: Mutex<BTreeMap<PathBuf, String>>,
}

#[async_trait]
impl Runner for RecRunner {
    async fn running(&self) -> Result<Vec<Running>, RunError> {
        Ok(Vec::new())
    }
    async fn start(&self, _spec: &UnitSpec) -> Result<(), RunError> {
        Ok(())
    }
    async fn stop(&self, _name: &str) -> Result<(), RunError> {
        Ok(())
    }
    async fn exec(&self, program: &str, args: &[&str]) -> Result<String, RunError> {
        self.commands.lock().push(
            std::iter::once(program)
                .chain(args.iter().copied())
                .collect::<Vec<_>>()
                .join(" "),
        );
        Ok(String::new())
    }
    async fn write(&self, path: &Path, content: &str) -> Result<(), RunError> {
        self.files
            .lock()
            .insert(path.to_path_buf(), content.to_string());
        Ok(())
    }
}

pub struct Node {
    pub id: ServerId,
    pub cell: CellId,
    pub key: KeyPair,
    pub journal: Arc<Journal>,
    pub time: ManualTime,
    pub simulated: bool,
    pub secrets: Option<Arc<dyn SecretStore>>,
    pub reports: RwLock<BTreeMap<ServerId, ServerReport>>,
    pub data_dir: RwLock<Option<PathBuf>>,
    pub runner: Arc<RecRunner>,
    pub mesh: Weak<Mesh>,
    pub controller: Mutex<bool>,
    pub drain: Arc<TestDrain>,
}

#[derive(Default)]
pub struct TestDrain {
    pub draining: std::sync::atomic::AtomicBool,
    pub drained: std::sync::atomic::AtomicU32,
}

impl TestDrain {
    pub fn draining(&self) -> bool {
        self.draining.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl celliary_duty::Drain for TestDrain {
    fn start(&self) {
        if !self.draining() {
            self.drained
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.draining
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    fn done(&self) -> bool {
        self.draining()
    }
    fn stop(&self) {
        self.draining
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait]
impl NodeHandle for Node {
    fn server(&self) -> ServerId {
        self.id.clone()
    }
    fn cell(&self) -> CellId {
        self.cell.clone()
    }
    fn now_ms(&self) -> u64 {
        self.time.now_ms()
    }
    fn state(&self) -> CombState {
        self.journal.state()
    }
    fn is_controller(&self) -> bool {
        *self.controller.lock()
    }
    fn key(&self) -> KeyPair {
        self.key.clone()
    }
    fn data_dir(&self) -> Option<PathBuf> {
        self.data_dir.read().clone()
    }
    fn simulated(&self) -> bool {
        self.simulated
    }
    fn runner(&self) -> Arc<dyn Runner> {
        self.runner.clone()
    }
    fn secrets(&self) -> Option<Arc<dyn SecretStore>> {
        self.secrets.clone()
    }
    fn reports(&self) -> BTreeMap<ServerId, ServerReport> {
        self.reports.read().clone()
    }
    fn drain(&self) -> Option<Arc<dyn celliary_duty::Drain>> {
        Some(self.drain.clone())
    }
    fn write(&self, draft: Draft, as_controller: bool) -> Result<Entry, String> {
        let author = if as_controller {
            Author::Controller(self.cell.clone())
        } else {
            Author::Node(self.id.clone())
        };
        self.journal
            .write(draft, author, self.now_ms())
            .map_err(|e| e.to_string())
    }
    async fn call(
        &self,
        server: &ServerId,
        duty: &str,
        call: &str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        let mesh = self.mesh.upgrade().ok_or("no mesh")?;
        if mesh.down.read().contains(server) || mesh.down.read().contains(&self.id) {
            return Err(format!("{server} is unreachable"));
        }
        let (target, duties) = mesh
            .nodes
            .read()
            .get(server)
            .cloned()
            .ok_or_else(|| format!("unknown server {server}"))?;
        let d = duties
            .iter()
            .find(|d| d.name() == duty)
            .cloned()
            .ok_or_else(|| format!("no duty {duty}"))?;
        let from = target
            .journal
            .state()
            .servers
            .get(&self.id)
            .cloned()
            .ok_or("caller unknown")?;
        mesh.calls
            .lock()
            .push((self.id.clone(), server.clone(), format!("{duty}/{call}")));
        d.handle(target.as_ref(), &from, call, &body)
            .await
            .map_err(|e| e.to_string())
    }
}

pub type Member = (Arc<Node>, Vec<Arc<dyn Duty>>);

pub struct Mesh {
    pub fixture: Mutex<Fixture>,
    pub time: ManualTime,
    pub nodes: RwLock<BTreeMap<ServerId, Member>>,
    pub down: RwLock<BTreeSet<ServerId>>,
    pub calls: Mutex<Vec<(ServerId, ServerId, String)>>,
    pub outcomes: Mutex<BTreeMap<ServerId, Vec<DutyOutcome>>>,
    pub unreachable: RwLock<Vec<(CellId, Option<u64>)>>,
}

pub fn owner() -> AdminId {
    AdminId::new("owner").unwrap()
}

impl Mesh {
    pub fn fixture(cells: &[&str]) -> Fixture {
        let mut f = Fixture::new("acme");
        for (i, c) in cells.iter().enumerate() {
            f.standard_cell(c, "eu", c, 40.0 + i as f64, 3.0 + i as f64);
        }
        f
    }

    pub fn new(
        f: Fixture,
        simulated: bool,
        duties: impl Fn(&ServerId) -> Vec<Arc<dyn Duty>>,
    ) -> Arc<Self> {
        let time = ManualTime::new(f.clock_ms + 1_000);
        let state = f.state();
        let ids: Vec<ServerId> = state.servers.keys().cloned().collect();
        let mesh = Arc::new(Mesh {
            time: time.clone(),
            nodes: RwLock::new(BTreeMap::new()),
            down: RwLock::new(BTreeSet::new()),
            calls: Mutex::new(Vec::new()),
            outcomes: Mutex::new(BTreeMap::new()),
            unreachable: RwLock::new(Vec::new()),
            fixture: Mutex::new(Fixture::new("unused")),
        });
        for id in ids {
            let info = &state.servers[&id];
            let journal = Arc::new(
                Journal::open(
                    Store::memory(),
                    Arc::new(HlcClock::new(Arc::new(time.clone()))),
                    JournalConfig::new(f.root.public_b64()),
                    Some(Identity {
                        server: id.clone(),
                        cell: info.cell.clone(),
                        key: f.keys[&id].clone(),
                    }),
                )
                .unwrap(),
            );
            journal.ingest(f.entries.clone(), time.now_ms()).unwrap();
            let node = Arc::new(Node {
                id: id.clone(),
                cell: info.cell.clone(),
                key: f.keys[&id].clone(),
                journal,
                time: time.clone(),
                simulated,
                secrets: Some(Arc::new(MemorySecretStore::new())),
                reports: RwLock::new(BTreeMap::new()),
                data_dir: RwLock::new(None),
                runner: Arc::new(RecRunner::default()),
                mesh: Arc::downgrade(&mesh),
                controller: Mutex::new(false),
                drain: Arc::new(TestDrain::default()),
            });
            mesh.nodes.write().insert(id.clone(), (node, duties(&id)));
        }
        *mesh.fixture.lock() = f;
        mesh
    }

    pub fn node(&self, id: &str) -> Arc<Node> {
        self.nodes.read()[&ServerId::new(id).unwrap()].0.clone()
    }

    pub fn duty(&self, id: &str, name: &str) -> Arc<dyn Duty> {
        self.nodes.read()[&ServerId::new(id).unwrap()]
            .1
            .iter()
            .find(|d| d.name() == name)
            .unwrap()
            .clone()
    }

    pub fn now(&self) -> u64 {
        self.time.now_ms()
    }

    pub fn set_down(&self, id: &str, down: bool) {
        let id = ServerId::new(id).unwrap();
        if down {
            self.down.write().insert(id);
        } else {
            self.down.write().remove(&id);
        }
    }

    pub fn write_admin(&self, action: Action) -> Entry {
        let first = self.nodes.read().values().next().unwrap().0.clone();
        let e = first
            .journal
            .write(Draft::new(action), Author::Admin(owner()), self.now())
            .expect("admin write");
        self.sync();
        e
    }

    pub fn write_as(&self, server: &str, author: Author, action: Action) -> Entry {
        let n = self.node(server);
        let e = n
            .journal
            .write(Draft::new(action), author, self.now())
            .expect("write");
        self.sync();
        e
    }

    pub fn controller_write(&self, server: &str, action: Action) -> Entry {
        let cell = self.node(server).cell.clone();
        self.write_as(server, Author::Controller(cell), action)
    }

    pub fn sync(&self) {
        let nodes: Vec<Arc<Node>> = self
            .nodes
            .read()
            .values()
            .filter(|(n, _)| !self.down.read().contains(&n.id))
            .map(|(n, _)| n.clone())
            .collect();
        let mut all = Vec::new();
        for n in &nodes {
            all.extend(n.journal.store().load_entries().unwrap());
        }
        for n in &nodes {
            n.journal.ingest(all.clone(), self.now()).unwrap();
        }
    }

    pub fn controllers(&self) -> BTreeMap<CellId, ServerId> {
        let mut out: BTreeMap<CellId, ServerId> = BTreeMap::new();
        for (n, _) in self.nodes.read().values() {
            if self.down.read().contains(&n.id) || n.drain.draining() {
                continue;
            }
            let state = n.journal.state();
            let Some(info) = state.servers.get(&n.id) else {
                continue;
            };
            if !info.has(Role::Voter) || info.state != ServerState::Active {
                continue;
            }
            let e = out.entry(n.cell.clone()).or_insert_with(|| n.id.clone());
            if n.id < *e {
                *e = n.id.clone();
            }
        }
        out
    }

    pub async fn round(&self) {
        let controllers = self.controllers();
        let list: Vec<Member> = self
            .nodes
            .read()
            .values()
            .filter(|(n, _)| !self.down.read().contains(&n.id))
            .cloned()
            .collect();
        let mut fresh: Vec<ServerReport> = Vec::new();
        for (node, duties) in &list {
            let controller = controllers.get(&node.cell) == Some(&node.id);
            *node.controller.lock() = controller;
            let state = node.journal.state();
            let reports: BTreeMap<ServerId, ServerReport> = node
                .reports
                .read()
                .iter()
                .filter(|(_, r)| r.cell == node.cell)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let placement = Placement::default();
            let unreachable: Vec<(CellId, Option<u64>)> = self
                .unreachable
                .read()
                .iter()
                .filter(|(c, _)| c != &node.cell)
                .cloned()
                .collect();
            let now = self.now();
            let ctx = DutyCtx {
                node: node.as_ref(),
                state: &state,
                server: &node.id,
                cell: &node.cell,
                placement: &placement,
                demands: &[],
                reports: &reports,
                unreachable: &unreachable,
                controller,
                now_ms: now,
            };
            let mut services = Vec::new();
            let mut outs = Vec::new();
            for d in duties {
                let out = d.tick(&ctx).await;
                for draft in &out.drafts {
                    let _ = node
                        .journal
                        .write(draft.clone(), Author::Node(node.id.clone()), now);
                }
                if controller {
                    for draft in &out.controller_drafts {
                        if let Err(e) = node.journal.write(
                            draft.clone(),
                            Author::Controller(node.cell.clone()),
                            now,
                        ) {
                            panic!("controller draft rejected: {e}");
                        }
                    }
                }
                services.extend(out.services.clone());
                outs.push(out);
            }
            self.outcomes.lock().insert(node.id.clone(), outs);
            let mut r = ServerReport::empty(node.id.clone(), node.cell.clone(), now);
            r.services = services;
            fresh.push(r);
        }
        for r in fresh {
            for (node, _) in &list {
                if node.cell == r.cell {
                    node.reports.write().insert(r.server.clone(), r.clone());
                }
            }
        }
        self.sync();
    }

    pub async fn run(&self, rounds: usize, step_ms: u64) {
        for _ in 0..rounds {
            self.round().await;
            self.time.advance(step_ms);
        }
    }

    pub fn state(&self) -> CombState {
        let n = self
            .nodes
            .read()
            .values()
            .find(|(n, _)| !self.down.read().contains(&n.id))
            .unwrap()
            .0
            .clone();
        n.journal.state()
    }

    pub fn service(&self, id: &str, name: &str) -> Option<ServiceReport> {
        let id = ServerId::new(id).unwrap();
        self.nodes.read().values().find_map(|(n, _)| {
            n.reports
                .read()
                .get(&id)
                .and_then(|r| r.services.iter().find(|s| s.name == name).cloned())
        })
    }

    pub fn errors(&self, id: &str) -> Vec<String> {
        self.outcomes
            .lock()
            .get(&ServerId::new(id).unwrap())
            .map(|o| o.iter().flat_map(|x| x.errors.clone()).collect())
            .unwrap_or_default()
    }
}
