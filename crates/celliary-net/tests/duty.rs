use async_trait::async_trait;
use celliary_cell::Placement;
use celliary_core::action::Draft;
use celliary_core::crypto::KeyPair;
use celliary_core::fixture::Fixture;
use celliary_core::*;
use celliary_duty::{
    Duty, DutyCtx, DutyError, DutyOutcome, MemorySecretStore, NodeHandle, RunError, Runner,
    Running, SecretStore, UnitSpec,
};
use celliary_net::WgKeyPair;
use celliary_net::cluster::controller_seats;
use celliary_net::duty::{ADMIN_SECRET, Config, NetDuty};
use celliary_net::units::ZitiDirs;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Default)]
struct FakeRunner {
    commands: Mutex<Vec<String>>,
    units: Mutex<BTreeMap<String, UnitSpec>>,
    links: Mutex<BTreeSet<String>>,
    now_s: Mutex<u64>,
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
        let line = std::iter::once(program)
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        self.commands.lock().push(line);
        match (program, args) {
            ("ip", ["-o", "link", "show", "type", "wireguard"]) => Ok(self
                .links
                .lock()
                .iter()
                .enumerate()
                .map(|(i, l)| format!("{}: {l}: <POINTOPOINT,NOARP,UP> mtu 1420\n", i + 3))
                .collect()),
            ("ip", ["link", "add", "dev", dev, ..]) => {
                self.links.lock().insert(dev.to_string());
                Ok(String::new())
            }
            ("ip", ["link", "del", "dev", dev]) => {
                self.links.lock().remove(*dev);
                Ok(String::new())
            }
            ("wg", ["show", _, "latest-handshakes"]) => Ok(String::new()),
            ("wg", ["show", _, "peers"]) => Ok(String::new()),
            ("podman", _) => Err(RunError::Command {
                program: program.into(),
                message: "no podman in this test".into(),
            }),
            _ => {
                let _ = *self.now_s.lock();
                Ok(String::new())
            }
        }
    }

    async fn write(&self, path: &Path, content: &str) -> Result<(), RunError> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, content)?;
        Ok(())
    }
}

type Registry = Mutex<BTreeMap<ServerId, (Arc<NetDuty>, Arc<TestNode>)>>;

struct TestNode {
    server: ServerId,
    cell: CellId,
    key: KeyPair,
    data: Option<PathBuf>,
    simulated: bool,
    runner: Arc<FakeRunner>,
    secrets: Arc<MemorySecretStore>,
    state: Arc<Mutex<CombState>>,
    now: Arc<Mutex<u64>>,
    registry: Arc<Registry>,
}

#[async_trait]
impl NodeHandle for TestNode {
    fn server(&self) -> ServerId {
        self.server.clone()
    }
    fn cell(&self) -> CellId {
        self.cell.clone()
    }
    fn now_ms(&self) -> u64 {
        *self.now.lock()
    }
    fn state(&self) -> CombState {
        self.state.lock().clone()
    }
    fn is_controller(&self) -> bool {
        false
    }
    fn key(&self) -> KeyPair {
        self.key.clone()
    }
    fn data_dir(&self) -> Option<PathBuf> {
        self.data.clone()
    }
    fn simulated(&self) -> bool {
        self.simulated
    }
    fn runner(&self) -> Arc<dyn Runner> {
        self.runner.clone()
    }
    fn secrets(&self) -> Option<Arc<dyn SecretStore>> {
        Some(self.secrets.clone())
    }
    fn reports(&self) -> BTreeMap<ServerId, ServerReport> {
        BTreeMap::new()
    }
    fn write(&self, _draft: Draft, _as_controller: bool) -> Result<Entry, String> {
        Err("tests write through the fixture".into())
    }
    async fn call(
        &self,
        server: &ServerId,
        duty: &str,
        call: &str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        assert_eq!(duty, "net");
        let (target, node) = self
            .registry
            .lock()
            .get(server)
            .cloned()
            .ok_or_else(|| format!("{server} is unreachable"))?;
        let from = self.state.lock().servers[&self.server].clone();
        target
            .handle(&*node, &from, call, &body)
            .await
            .map_err(|e| e.to_string())
    }
}

struct Comb {
    f: Fixture,
    state: Arc<Mutex<CombState>>,
    now: Arc<Mutex<u64>>,
    registry: Arc<Registry>,
    _dirs: Vec<tempfile::TempDir>,
}

impl Comb {
    fn new(cells: &[&str], simulated: bool) -> Self {
        let mut f = Fixture::new("acme");
        for (i, c) in cells.iter().enumerate() {
            f.standard_cell(c, "eu", c, 40.0 + i as f64, -3.0 - i as f64);
        }
        let state = Arc::new(Mutex::new(f.state()));
        let now = Arc::new(Mutex::new(f.clock_ms + 1_000));
        let registry: Arc<Registry> = Arc::default();
        let mut dirs = Vec::new();
        for (server, key) in f.keys.clone() {
            let dir = tempfile::tempdir().unwrap();
            let node = Arc::new(TestNode {
                cell: state.lock().servers[&server].cell.clone(),
                server: server.clone(),
                key,
                data: Some(dir.path().to_path_buf()),
                simulated,
                runner: Arc::default(),
                secrets: Arc::default(),
                state: state.clone(),
                now: now.clone(),
                registry: registry.clone(),
            });
            dirs.push(dir);
            registry
                .lock()
                .insert(server, (Arc::new(NetDuty::new(Config::default())), node));
        }
        Self {
            f,
            state,
            now,
            registry,
            _dirs: dirs,
        }
    }

    fn node(&self, server: &ServerId) -> (Arc<NetDuty>, Arc<TestNode>) {
        self.registry.lock()[server].clone()
    }

    async fn tick(&self, server: &ServerId, controller: bool) -> DutyOutcome {
        let (duty, node) = self.node(server);
        let state = self.state.lock().clone();
        let placement = Placement::default();
        let reports = BTreeMap::new();
        let now = *self.now.lock();
        let ctx = DutyCtx {
            node: &*node,
            state: &state,
            server: &node.server,
            cell: &node.cell,
            placement: &placement,
            demands: &[],
            reports: &reports,
            unreachable: &[],
            controller,
            now_ms: now,
        };
        duty.tick(&ctx).await
    }

    fn commit(&mut self, server: &ServerId, out: &DutyOutcome) {
        for d in &out.drafts {
            self.f
                .write(server, Author::Node(server.clone()), d.action.clone());
        }
        let cell = self.state.lock().servers[server].cell.clone();
        for d in &out.controller_drafts {
            self.f
                .write(server, Author::Controller(cell.clone()), d.action.clone());
        }
        *self.state.lock() = self.f.state();
    }

    fn advance(&self, ms: u64) {
        *self.now.lock() += ms;
    }
}

fn kinds(out: &DutyOutcome) -> Vec<&'static str> {
    out.drafts.iter().map(|d| d.action.kind()).collect()
}

#[tokio::test]
async fn simulated_servers_write_keys_and_enrolment_and_run_no_tools() {
    let mut comb = Comb::new(&["mad", "lis"], true);
    let servers: Vec<ServerId> = comb.f.keys.keys().cloned().collect();
    for s in &servers {
        let out = comb.tick(s, false).await;
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(kinds(&out), ["wg_key_set", "ziti_enrolled"]);
        comb.commit(s, &out);
    }
    let state = comb.state.lock().clone();
    for s in &servers {
        let info = &state.servers[s];
        assert_eq!(info.ziti.as_deref(), Some(format!("server.{s}").as_str()));
        assert_eq!(
            celliary_net::decode_key(info.wg_public.as_deref().unwrap())
                .unwrap()
                .len(),
            32
        );
        let out = comb.tick(s, false).await;
        assert!(out.drafts.is_empty(), "{:?}", kinds(&out));
        let (_, node) = comb.node(s);
        assert!(node.runner.commands.lock().is_empty());
        assert!(node.runner.units.lock().is_empty());
        assert!(!node.data.as_ref().unwrap().join("net").exists());
    }
    let (duty, node) = comb.node(&servers[0]);
    let status = duty.local(&*node, "status", json!({})).await.unwrap();
    assert_eq!(status["simulated"], true);
    assert_eq!(status["seats"].as_array().unwrap().len(), 1);
    assert_eq!(
        status["enrolled_servers"].as_array().unwrap().len(),
        servers.len()
    );
    assert!(
        status["services"]
            .as_array()
            .unwrap()
            .contains(&json!("celliary.panel"))
    );
    let err = duty
        .local(
            &*node,
            "device_token",
            json!({ "admin": "owner", "device": "laptop" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DutyError::BadRequest(_)), "{err:?}");
}

#[tokio::test]
async fn the_first_seat_bootstraps_and_the_others_join_with_a_sealed_ca() {
    let mut comb = Comb::new(&["mad", "lis", "par"], false);
    let seats = controller_seats(&comb.state.lock());
    assert_eq!(seats.len(), 3);
    let first = seats[0].server.clone();
    let out = comb.tick(&first, false).await;
    assert!(kinds(&out).contains(&"wg_key_set"));
    let (_, node) = comb.node(&first);
    let dirs = ZitiDirs::new(node.data.as_ref().unwrap());
    assert_eq!(
        std::fs::read_to_string(dirs.mode_file()).unwrap(),
        "bootstrap"
    );
    let password = node.secrets.read(ADMIN_SECRET).await.unwrap().unwrap()["password"].clone();
    assert!(password.len() >= 32);
    assert_eq!(
        std::fs::read_to_string(dirs.controller_env()).unwrap(),
        format!("ZITI_PWD={password}\n")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dirs.controller_env())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let unit = node.runner.units.lock()["celliary-net-ziti-controller"].clone();
    assert!(
        unit.unit
            .contains("Environment=ZITI_BOOTSTRAP_CLUSTER=true\n")
    );
    assert!(!unit.unit.contains(&password));
    assert!(!format!("{:?}", out.drafts).contains(&password));
    comb.commit(&first, &out);

    let second = seats[1].server.clone();
    let out = comb.tick(&second, false).await;
    let (_, node2) = comb.node(&second);
    let dirs2 = ZitiDirs::new(node2.data.as_ref().unwrap());
    assert!(!dirs2.mode_file().exists());
    assert!(
        !node2
            .runner
            .units
            .lock()
            .contains_key("celliary-net-ziti-controller")
    );
    comb.commit(&second, &out);

    std::fs::create_dir_all(dirs.controller_ca().parent().unwrap()).unwrap();
    std::fs::create_dir_all(dirs.controller_ca_key().parent().unwrap()).unwrap();
    std::fs::write(dirs.controller_ca(), "TEST ROOT CERT").unwrap();
    std::fs::write(dirs.controller_ca_key(), "TEST ROOT KEY").unwrap();
    comb.advance(31_000);
    let out = comb.tick(&second, false).await;
    assert_eq!(std::fs::read_to_string(dirs2.mode_file()).unwrap(), "join");
    assert_eq!(
        std::fs::read_to_string(dirs2.join_pki().join("root/certs/root.cert")).unwrap(),
        "TEST ROOT CERT"
    );
    assert_eq!(
        std::fs::read_to_string(dirs2.join_pki().join("root/keys/root.key")).unwrap(),
        "TEST ROOT KEY"
    );
    assert_eq!(
        node2.secrets.read(ADMIN_SECRET).await.unwrap().unwrap()["password"],
        password
    );
    let unit = node2.runner.units.lock()["celliary-net-ziti-controller"].clone();
    assert!(
        unit.unit
            .contains("Environment=ZITI_BOOTSTRAP_CLUSTER=false\n")
    );
    assert!(!dirs2.controller_env().exists());
    let text = format!("{:?}{:?}", out.drafts, out.errors);
    assert!(!text.contains("TEST ROOT KEY") && !text.contains(&password));

    let outsider = comb
        .f
        .keys
        .keys()
        .find(|s| !seats.iter().any(|x| &x.server == *s))
        .cloned()
        .unwrap();
    let (_, outsider_node) = comb.node(&outsider);
    let err = outsider_node
        .call(&first, "net", "ca", br#"{"key":"AAAA"}"#.to_vec())
        .await
        .unwrap_err();
    assert!(err.contains("forbidden"), "{err}");
    let out = comb.tick(&outsider, false).await;
    assert!(
        out.errors.iter().any(|e| e.starts_with("enrolment")),
        "{:?}",
        out.errors
    );
    assert!(
        !outsider_node
            .runner
            .units
            .lock()
            .contains_key("celliary-net-ziti-router")
    );
}

#[tokio::test]
async fn tunnels_in_the_journal_become_wireguard_interfaces() {
    let mut comb = Comb::new(&["mad"], false);
    let voters: Vec<ServerId> = comb
        .state
        .lock()
        .servers
        .values()
        .filter(|s| s.has(Role::Voter))
        .map(|s| s.id.clone())
        .collect();
    for s in &voters {
        let out = comb.tick(s, false).await;
        comb.commit(s, &out);
    }
    let owner = Author::Admin(AdminId::new("owner").unwrap());
    let (a, b) = (voters[0].clone(), voters[1].clone());
    comb.f.write(
        &a,
        owner.clone(),
        Action::TunnelSet {
            a: a.clone(),
            b: b.clone(),
            classes: BTreeSet::from(["etcd".to_string(), "pinned".to_string()]),
        },
    );
    *comb.state.lock() = comb.f.state();
    let (_, node) = comb.node(&a);
    node.runner.commands.lock().clear();
    let out = comb.tick(&a, true).await;
    let commands = node.runner.commands.lock().clone();
    let wg: Vec<&String> = commands
        .iter()
        .filter(|c| {
            c.starts_with("ip link") || c.starts_with("wg set") || c.starts_with("ip address")
        })
        .collect();
    assert_eq!(wg.len(), 4, "{commands:#?}");
    let dev = wg[0].split_whitespace().nth(4).unwrap().to_string();
    assert!(dev.starts_with("cwg"));
    assert_eq!(wg[0], &format!("ip link add dev {dev} type wireguard"));
    let peer_key = comb.state.lock().servers[&b].wg_public.clone().unwrap();
    let key_file = node.data.as_ref().unwrap().join("net").join("wg.key");
    assert!(wg[1].starts_with(&format!("wg set {dev} listen-port ")));
    assert!(wg[1].contains(&format!(
        "private-key {} peer {peer_key} endpoint {}:",
        key_file.display(),
        comb.state.lock().servers[&b].address
    )));
    assert!(wg[1].ends_with("persistent-keepalive 25"));
    assert!(wg[3].ends_with(&format!("link set up dev {dev}")));
    let private = std::fs::read_to_string(&key_file).unwrap();
    assert_eq!(
        WgKeyPair::from_private(private.trim()).unwrap().public_key,
        comb.state.lock().servers[&a].wg_public.clone().unwrap()
    );
    assert!(!commands.iter().any(|c| c.contains(private.trim())));
    let health = out.services.iter().find(|s| s.kind == "wireguard").unwrap();
    assert_eq!(health.name, format!("wg-{b}"));
    assert!(!health.healthy);
    assert_eq!(health.role, "etcd,pinned");
    assert!(out.controller_drafts.is_empty());

    node.runner.commands.lock().clear();
    comb.tick(&a, true).await;
    assert!(
        !node
            .runner
            .commands
            .lock()
            .iter()
            .any(|c| c.starts_with("wg set") || c.starts_with("ip link add"))
    );

    comb.f.write(
        &a,
        owner,
        Action::TunnelSet {
            a: a.clone(),
            b: b.clone(),
            classes: BTreeSet::new(),
        },
    );
    *comb.state.lock() = comb.f.state();
    node.runner.commands.lock().clear();
    comb.tick(&a, true).await;
    assert!(
        node.runner
            .commands
            .lock()
            .contains(&format!("ip link del dev {dev}"))
    );
    assert!(node.runner.links.lock().is_empty());
}

#[tokio::test]
async fn device_tokens_need_a_comb_wide_admin() {
    let mut comb = Comb::new(&["mad"], false);
    let server = comb.f.keys.keys().next().unwrap().clone();
    comb.f.write(
        &server,
        Author::Admin(AdminId::new("owner").unwrap()),
        Action::AdminGrant {
            admin: AdminId::new("zoned").unwrap(),
            name: "Zoned".into(),
            role: AdminRole::Admin,
            scope: Scope::Zone(ZoneId::new("eu").unwrap()),
            public_key: None,
            adapters: BTreeSet::new(),
        },
    );
    *comb.state.lock() = comb.f.state();
    let (duty, node) = comb.node(&server);
    for (admin, device) in [("zoned", "laptop"), ("nobody", "laptop")] {
        let err = duty
            .local(
                &*node,
                "device_token",
                json!({ "admin": admin, "device": device }),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, DutyError::Forbidden(_)), "{admin}: {err:?}");
    }
    let err = duty
        .local(
            &*node,
            "device_token",
            json!({ "admin": "owner", "device": "My Laptop" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DutyError::BadRequest(_)), "{err:?}");
    let err = duty
        .local(&*node, "nothing", Value::Null)
        .await
        .unwrap_err();
    assert!(matches!(err, DutyError::NotFound(_)));
}
