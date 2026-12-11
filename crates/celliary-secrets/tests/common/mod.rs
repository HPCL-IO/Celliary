#![allow(dead_code)]

use async_trait::async_trait;
use celliary_cell::demands_from_state;
use celliary_core::action::Draft;
use celliary_core::crypto::KeyPair;
use celliary_core::fixture::Fixture;
use celliary_core::*;
use celliary_duty::{Duty, DutyCtx, NodeHandle, RunError, Runner, Running, SecretStore, UnitSpec};
use celliary_secrets::SecretsDuty;
use celliary_secrets::names::placement_of;
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

#[derive(Default)]
pub struct FakeRunner {
    pub units: Mutex<BTreeMap<String, UnitSpec>>,
    pub podman: Mutex<BTreeMap<String, String>>,
    pub staged_left: Mutex<Vec<PathBuf>>,
}

#[async_trait]
impl Runner for FakeRunner {
    async fn running(&self) -> Result<Vec<Running>, RunError> {
        Ok(self
            .units
            .lock()
            .values()
            .map(|u| Running {
                name: u.name.clone(),
                labels: u.labels.clone(),
                up: true,
                healthy: Some(true),
            })
            .collect())
    }

    async fn start(&self, spec: &UnitSpec) -> Result<(), RunError> {
        self.units.lock().insert(spec.name.clone(), spec.clone());
        Ok(())
    }

    async fn stop(&self, name: &str) -> Result<(), RunError> {
        self.units.lock().remove(name);
        Ok(())
    }

    async fn exec(&self, program: &str, args: &[&str]) -> Result<String, RunError> {
        assert_eq!(program, "podman");
        match args {
            ["secret", "create", .., name, file] => {
                let value = std::fs::read_to_string(file)?;
                self.staged_left.lock().push(PathBuf::from(file));
                self.podman.lock().insert(name.to_string(), value);
                Ok(String::new())
            }
            ["secret", "ls", ..] => Ok(self
                .podman
                .lock()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")),
            ["secret", "rm", name] => {
                self.podman.lock().remove(*name);
                Ok(String::new())
            }
            _ => Ok(String::new()),
        }
    }

    async fn write(&self, path: &Path, content: &str) -> Result<(), RunError> {
        std::fs::write(path, content)?;
        Ok(())
    }
}

pub struct Net {
    pub f: Mutex<Fixture>,
    pub nodes: Mutex<BTreeMap<ServerId, Arc<Node>>>,
    pub cut: Mutex<BTreeSet<ServerId>>,
}

pub struct Node {
    pub id: ServerId,
    pub cell: CellId,
    pub key: KeyPair,
    pub duty: Arc<SecretsDuty>,
    pub runner: Arc<FakeRunner>,
    pub dir: tempfile::TempDir,
    pub net: Weak<Net>,
}

impl Net {
    pub fn new(f: Fixture) -> Arc<Self> {
        Arc::new(Self {
            f: Mutex::new(f),
            nodes: Mutex::new(BTreeMap::new()),
            cut: Mutex::new(BTreeSet::new()),
        })
    }

    pub fn add(self: &Arc<Self>, id: &ServerId, duty: SecretsDuty) -> Arc<Node> {
        let state = self.state();
        let node = Arc::new(Node {
            id: id.clone(),
            cell: state.servers[id].cell.clone(),
            key: self.f.lock().keys[id].clone(),
            duty: Arc::new(duty),
            runner: Arc::new(FakeRunner::default()),
            dir: tempfile::tempdir().unwrap(),
            net: Arc::downgrade(self),
        });
        let _ = node.duty.routes(node.clone() as Arc<dyn NodeHandle>);
        self.nodes.lock().insert(id.clone(), node.clone());
        node
    }

    pub fn state(&self) -> CombState {
        self.f.lock().state()
    }

    pub fn now(&self) -> u64 {
        self.f.lock().clock_ms
    }

    pub fn node(&self, id: &ServerId) -> Arc<Node> {
        self.nodes.lock()[id].clone()
    }

    pub fn controller(&self, id: &ServerId) -> bool {
        let state = self.state();
        let cell = &state.servers[id].cell;
        celliary_secrets::names::voters(&state, cell)
            .first()
            .is_some_and(|v| &v.id == id)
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
        self.net.upgrade().unwrap().now()
    }
    fn state(&self) -> CombState {
        self.net.upgrade().unwrap().state()
    }
    fn is_controller(&self) -> bool {
        self.net.upgrade().unwrap().controller(&self.id)
    }
    fn key(&self) -> KeyPair {
        self.key.clone()
    }
    fn data_dir(&self) -> Option<PathBuf> {
        Some(self.dir.path().to_path_buf())
    }
    fn simulated(&self) -> bool {
        false
    }
    fn runner(&self) -> Arc<dyn Runner> {
        self.runner.clone()
    }
    fn secrets(&self) -> Option<Arc<dyn SecretStore>> {
        self.duty.secret_store()
    }
    fn reports(&self) -> BTreeMap<ServerId, ServerReport> {
        BTreeMap::new()
    }
    fn write(&self, draft: Draft, as_controller: bool) -> Result<Entry, String> {
        let net = self.net.upgrade().unwrap();
        let author = if as_controller {
            Author::Controller(self.cell.clone())
        } else {
            Author::Node(self.id.clone())
        };
        Ok(net.f.lock().write(&self.id, author, draft.action))
    }
    async fn call(
        &self,
        server: &ServerId,
        duty: &str,
        call: &str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        assert_eq!(duty, "secrets");
        let net = self.net.upgrade().unwrap();
        {
            let cut = net.cut.lock();
            if cut.contains(server) || cut.contains(&self.id) {
                return Err(format!("{server} does not answer"));
            }
        }
        let target = net.node(server);
        let from = net.state().servers[&self.id].clone();
        target
            .duty
            .handle(target.as_ref(), &from, call, &body)
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn round(net: &Arc<Net>, only: Option<&[ServerId]>) -> BTreeMap<ServerId, Vec<String>> {
    let ids: Vec<ServerId> = net.nodes.lock().keys().cloned().collect();
    net.f.lock().clock_ms += 15_000;
    let mut errors = BTreeMap::new();
    for id in ids {
        if only.is_some_and(|o| !o.contains(&id)) {
            continue;
        }
        let node = net.node(&id);
        let state = net.state();
        let placement = placement_of(&state);
        let demands = demands_from_state(&state);
        let reports = BTreeMap::new();
        let now = net.now() + 1;
        let controller = net.controller(&id);
        let unreachable: Vec<(CellId, Option<u64>)> = Vec::new();
        let ctx = DutyCtx {
            node: node.as_ref(),
            state: &state,
            server: &id,
            cell: &node.cell,
            placement: &placement,
            demands: &demands,
            reports: &reports,
            unreachable: &unreachable,
            controller,
            now_ms: now,
        };
        let out = node.duty.tick(&ctx).await;
        for d in out.drafts {
            node.write(d, false).unwrap();
        }
        if controller {
            for d in out.controller_drafts {
                node.write(d, true).unwrap();
            }
        }
        errors.insert(id, out.errors);
    }
    errors
}

pub async fn rounds(net: &Arc<Net>, n: usize) -> BTreeMap<ServerId, Vec<String>> {
    let mut last = BTreeMap::new();
    for _ in 0..n {
        last = round(net, None).await;
    }
    last
}

pub async fn read(
    net: &Arc<Net>,
    voter: &ServerId,
    path: &str,
) -> Option<BTreeMap<String, String>> {
    net.node(voter)
        .duty
        .secret_store()
        .unwrap()
        .read(path)
        .await
        .unwrap()
}
