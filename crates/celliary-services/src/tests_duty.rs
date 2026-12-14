use crate::config::{Config, Images};
use crate::duty::ServicesDuty;
use crate::plan::tests::{PLAIN, SHOP, comb, deploy, guard};
use crate::reconcile::tests::TestRunner;
use async_trait::async_trait;
use celliary_cell::{Placement, demands_from_state, place};
use celliary_core::action::{Action, Draft};
use celliary_core::crypto::KeyPair;
use celliary_core::fixture::Fixture;
use celliary_core::*;
use celliary_duty::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

const HOUR: u64 = 3_600_000;
const START: u64 = 1_797_000_000_000;

type Peer = (Arc<TestNode>, Arc<ServicesDuty>);

struct Mesh {
    nodes: Mutex<BTreeMap<ServerId, Peer>>,
}

struct TestNode {
    id: ServerId,
    cell: CellId,
    state: Mutex<CombState>,
    now: Mutex<u64>,
    simulated: bool,
    runner: Arc<TestRunner>,
    secrets: Option<Arc<dyn SecretStore>>,
    controller: bool,
    mesh: Weak<Mesh>,
}

#[async_trait]
impl NodeHandle for TestNode {
    fn server(&self) -> ServerId {
        self.id.clone()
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
        self.controller
    }
    fn key(&self) -> KeyPair {
        KeyPair::generate()
    }
    fn data_dir(&self) -> Option<PathBuf> {
        None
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
        BTreeMap::new()
    }
    fn write(&self, _draft: Draft, _as_controller: bool) -> Result<Entry, String> {
        Err("not in tests".into())
    }
    async fn call(
        &self,
        server: &ServerId,
        duty: &str,
        call: &str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        let mesh = self.mesh.upgrade().ok_or("no mesh")?;
        let (node, d) = mesh
            .nodes
            .lock()
            .get(server)
            .cloned()
            .ok_or_else(|| format!("unknown server {server}"))?;
        assert_eq!(duty, "services");
        let from = node.state().servers[&self.id].clone();
        d.handle(node.as_ref(), &from, call, &body)
            .await
            .map_err(|e| e.to_string())
    }
}

struct World {
    mesh: Arc<Mesh>,
    placement: Placement,
    state: CombState,
}

impl World {
    fn new(f: &Fixture, cfg: &Config, simulated: bool) -> Self {
        let state = f.state();
        let placement = place(&state, &demands_from_state(&state));
        let mesh = Arc::new(Mesh {
            nodes: Mutex::new(BTreeMap::new()),
        });
        let controllers: BTreeMap<CellId, ServerId> = state
            .cells
            .keys()
            .filter_map(|c| {
                crate::plan::voters(&state, c)
                    .first()
                    .map(|v| (c.clone(), v.id.clone()))
            })
            .collect();
        let stores: BTreeMap<CellId, Arc<dyn SecretStore>> = state
            .cells
            .keys()
            .map(|c| {
                (
                    c.clone(),
                    Arc::new(MemorySecretStore::new()) as Arc<dyn SecretStore>,
                )
            })
            .collect();
        for s in state.servers.values() {
            let node = Arc::new(TestNode {
                id: s.id.clone(),
                cell: s.cell.clone(),
                state: Mutex::new(state.clone()),
                now: Mutex::new(START),
                simulated,
                runner: Arc::new(TestRunner::default()),
                secrets: if simulated {
                    None
                } else {
                    stores.get(&s.cell).cloned()
                },
                controller: controllers.get(&s.cell) == Some(&s.id),
                mesh: Arc::downgrade(&mesh),
            });
            let duty = Arc::new(ServicesDuty::new(cfg.clone()));
            mesh.nodes.lock().insert(s.id.clone(), (node, duty));
        }
        Self {
            mesh,
            placement,
            state,
        }
    }

    fn node(&self, id: &ServerId) -> Peer {
        self.mesh.nodes.lock()[id].clone()
    }

    fn ids(&self) -> Vec<ServerId> {
        self.mesh.nodes.lock().keys().cloned().collect()
    }

    fn set_state(&mut self, state: CombState) {
        for (n, _) in self.mesh.nodes.lock().values() {
            *n.state.lock() = state.clone();
        }
        self.placement = place(&state, &demands_from_state(&state));
        self.state = state;
    }

    fn at(&self, now: u64) {
        for (n, _) in self.mesh.nodes.lock().values() {
            *n.now.lock() = now;
        }
    }

    async fn tick(&self, id: &ServerId) -> DutyOutcome {
        let (node, duty) = self.node(id);
        let reports = BTreeMap::new();
        let state = node.state();
        let ctx = DutyCtx {
            node: node.as_ref(),
            state: &state,
            server: &node.id,
            cell: &node.cell,
            placement: &self.placement,
            demands: &[],
            reports: &reports,
            unreachable: &[],
            controller: node.controller,
            now_ms: node.now_ms(),
        };
        duty.tick(&ctx).await
    }

    async fn tick_all(&self) -> BTreeMap<ServerId, DutyOutcome> {
        let mut out = BTreeMap::new();
        let ids = self.ids();
        for id in ids.iter().filter(|i| self.node(i).0.controller) {
            out.insert(id.clone(), self.tick(id).await);
        }
        for id in ids.iter().filter(|i| !self.node(i).0.controller) {
            out.insert(id.clone(), self.tick(id).await);
        }
        out
    }

    fn controller(&self, cell: &str) -> ServerId {
        self.ids()
            .into_iter()
            .find(|i| {
                let n = self.node(i).0;
                n.controller && n.cell.as_str() == cell
            })
            .unwrap()
    }

    fn units(&self) -> Vec<(ServerId, String, String)> {
        let mut out = Vec::new();
        for (id, (n, _)) in self.mesh.nodes.lock().iter() {
            for (name, spec) in n.runner.units.lock().iter() {
                out.push((id.clone(), name.clone(), spec.unit.clone()));
            }
        }
        out
    }
}

fn cell(s: &str) -> CellId {
    CellId::new(s).unwrap()
}

#[tokio::test]
async fn a_comb_without_postgresql_starts_no_postgresql_in_either_mode() {
    for simulated in [true, false] {
        let mut f = comb(&["madrid"]);
        deploy(&mut f, "blog", PLAIN);
        let w = World::new(&f, &Config::default(), simulated);
        let out = w.tick_all().await;
        let units = w.units();
        assert!(!units.is_empty());
        assert!(
            units.iter().all(|(_, n, u)| !n.contains("-pg-")
                && !u.contains("patroni")
                && !u.contains("celliary-postgres")),
            "{units:?}"
        );
        assert!(
            units
                .iter()
                .all(|(_, n, _)| !n.contains("-s3") && !n.contains("iggy"))
        );
        let etcd = units
            .iter()
            .filter(|(_, n, _)| n == "celliary-services-etcd")
            .count();
        assert_eq!(etcd, 3);
        let greptime = units
            .iter()
            .filter(|(_, n, _)| n.starts_with("celliary-services-greptime"))
            .count();
        assert_eq!(greptime, 8);
        for part in ["meta", "data", "front", "flow"] {
            let name = crate::greptime::container(part);
            assert_eq!(
                units.iter().filter(|(_, n, _)| n == &name).count(),
                2,
                "{part}"
            );
        }
        for o in out.values() {
            assert!(o.services.iter().all(|s| s.kind != "postgresql"));
        }
        for (n, _) in w.mesh.nodes.lock().values() {
            assert!(
                n.runner
                    .files
                    .lock()
                    .keys()
                    .all(|p| !p.to_string_lossy().contains("pg"))
            );
            assert!(n.runner.commands.lock().iter().all(|c| !c.contains("psql")));
        }
    }
}

#[tokio::test]
async fn a_database_request_starts_patroni_on_the_three_voters_with_their_credentials() {
    let mut f = comb(&["madrid", "frankfurt"]);
    guard(&mut f, "madrid", "frankfurt", GuardianMode::Hot);
    deploy(&mut f, "shop", SHOP);
    let w = World::new(&f, &Config::default(), false);
    let voters: Vec<ServerId> = w
        .ids()
        .into_iter()
        .filter(|i| i.as_str().ends_with("-1"))
        .collect();
    let fra = w.controller("frankfurt");
    let mad = w.controller("madrid");
    w.tick(&fra).await;
    w.tick(&mad).await;
    for v in &voters {
        w.tick(v).await;
    }
    let units = w.units();
    let pg: Vec<_> = units
        .iter()
        .filter(|(_, n, _)| n == "celliary-services-pg-madrid-prod")
        .collect();
    assert_eq!(
        pg.len(),
        6,
        "three home voters and three hot standby voters"
    );
    let madrid: Vec<_> = pg
        .iter()
        .filter(|(s, _, _)| s.as_str().starts_with("madrid"))
        .collect();
    assert_eq!(madrid.len(), 3);
    let (node, _) = w.node(&madrid[0].0);
    let files = node.runner.files.lock().clone();
    let patroni = files
        .iter()
        .find(|(p, _)| p.to_string_lossy().ends_with("pg/madrid-prod/patroni.yml"))
        .map(|(_, c)| c.clone())
        .expect("patroni config");
    let v: Value = serde_json::from_str(&patroni).unwrap();
    assert_eq!(v["scope"], "madrid-prod");
    assert_eq!(v["bootstrap"]["dcs"]["synchronous_mode_strict"], true);
    let conf = files
        .iter()
        .find(|(p, _)| {
            p.to_string_lossy()
                .ends_with("pg/madrid-prod/pgbackrest.conf")
        })
        .map(|(_, c)| c.clone())
        .expect("pgbackrest config");
    assert!(conf.contains("repo1-s3-bucket=celliary-backup-madrid"));
    assert!(conf.contains("repo1-cipher-type=aes-256-cbc"));
    let commands = node.runner.commands.lock().clone();
    assert!(commands.iter().any(|c| c.starts_with("chown 999:999")));
    let (fnode, _) = w.node(&fra);
    let store = fnode.secrets.clone().unwrap();
    assert!(
        store
            .read("services/madrid/backup")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .read("services/madrid/db/prod/shop/main")
            .await
            .unwrap()
            .is_some()
    );
    let fra_units: Vec<_> = pg
        .iter()
        .filter(|(s, _, _)| s.as_str().starts_with("frankfurt"))
        .collect();
    let (fnode2, _) = w.node(&fra_units[0].0);
    let standby = fnode2
        .runner
        .files
        .lock()
        .iter()
        .find(|(p, _)| p.to_string_lossy().ends_with("pg/madrid-prod/patroni.yml"))
        .map(|(_, c)| c.clone())
        .unwrap();
    let sv: Value = serde_json::from_str(&standby).unwrap();
    assert_eq!(
        sv["bootstrap"]["dcs"]["standby_cluster"]["primary_slot_name"],
        "follow_frankfurt"
    );
}

#[tokio::test]
async fn simulated_ticks_record_backups_and_weekly_restore_checks() {
    let mut f = comb(&["madrid", "frankfurt"]);
    guard(&mut f, "madrid", "frankfurt", GuardianMode::Cold);
    deploy(&mut f, "shop", SHOP);
    let mut w = World::new(&f, &Config::default(), true);
    let ctl = w.controller("madrid");
    let o = w.tick(&ctl).await;
    let kinds: Vec<(String, BackupKind)> = o
        .controller_drafts
        .iter()
        .filter_map(|d| match &d.action {
            Action::BackupDone {
                service,
                kind,
                repo,
                ..
            } if service == "postgresql/prod" => Some((repo.clone(), *kind)),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, vec![("frankfurt".to_string(), BackupKind::Full)]);
    assert!(o.drafts.iter().any(|d| matches!(&d.action,
        Action::BackupDone { service, kind: BackupKind::Sync, .. } if service == "s3")));
    f.clock_ms = START;
    for d in o.controller_drafts.iter().chain(o.drafts.iter()) {
        f.write(&ctl, Author::Controller(cell("madrid")), d.action.clone());
    }
    w.set_state(f.state());
    w.at(START + HOUR);
    let o = w.tick(&ctl).await;
    let restore = o
        .controller_drafts
        .iter()
        .filter(|d| matches!(d.action, Action::RestoreChecked { .. }))
        .count();
    assert_eq!(restore, 1);
    assert!(o.controller_drafts.iter().any(|d| matches!(
        d.action,
        Action::BackupDone {
            kind: BackupKind::Incr,
            ..
        }
    )));
    f.clock_ms = START + HOUR;
    for d in &o.controller_drafts {
        f.write(&ctl, Author::Controller(cell("madrid")), d.action.clone());
    }
    w.set_state(f.state());
    w.at(START + 2 * HOUR);
    let o = w.tick(&ctl).await;
    assert!(
        !o.controller_drafts
            .iter()
            .any(|d| matches!(d.action, Action::RestoreChecked { .. }))
    );
    let state = f.state();
    assert!(state.restores.contains_key(&backup_key(
        &cell("madrid"),
        "postgresql/prod",
        "frankfurt"
    )));
    let other = w
        .ids()
        .into_iter()
        .find(|i| i.as_str().starts_with("madrid") && *i != ctl)
        .unwrap();
    let o = w.tick(&other).await;
    assert!(o.controller_drafts.is_empty());
}

#[tokio::test]
async fn simulated_reports_list_each_service_where_it_runs() {
    let mut f = comb(&["madrid", "lisbon", "frankfurt"]);
    guard(&mut f, "madrid", "frankfurt", GuardianMode::Hot);
    deploy(&mut f, "shop", SHOP);
    let w = World::new(&f, &Config::default(), true);
    let out = w.tick_all().await;
    let kinds = |prefix: &str| -> Vec<String> {
        out.iter()
            .filter(|(s, _)| s.as_str().starts_with(prefix))
            .flat_map(|(_, o)| o.services.iter().map(|s| format!("{}:{}", s.kind, s.role)))
            .collect()
    };
    let madrid = kinds("madrid");
    assert_eq!(
        madrid.iter().filter(|k| *k == "postgresql:primary").count(),
        3
    );
    assert_eq!(madrid.iter().filter(|k| *k == "etcd:member").count(), 3);
    assert_eq!(madrid.iter().filter(|k| *k == "iggy:replica").count(), 3);
    assert!(madrid.iter().any(|k| k == "seaweedfs:volume"));
    assert!(madrid.iter().any(|k| k == "rivet:instance"));
    let lisbon = kinds("lisbon");
    assert_eq!(
        lisbon
            .iter()
            .filter(|k| *k == "postgresql:nofailover")
            .count(),
        1
    );
    let fra = kinds("frankfurt");
    assert_eq!(
        fra.iter()
            .filter(|k| k.starts_with("postgresql:standby"))
            .count(),
        3
    );
    let rivet: Vec<_> = out
        .values()
        .flat_map(|o| o.services.iter())
        .filter(|s| s.kind == "rivet")
        .collect();
    assert!(
        rivet
            .iter()
            .all(|s| !s.healthy && s.detail.contains("not available"))
    );
}

#[tokio::test]
async fn app_containers_get_connection_lines_and_secret_names_only() {
    let mut f = comb(&["madrid"]);
    deploy(&mut f, "shop", SHOP);
    let cfg = Config {
        images: Images {
            rivet: Some("localhost/rivet:0.2.0".into()),
            ..Images::default()
        },
        ..Config::default()
    };
    let w = World::new(&f, &cfg, true);
    w.tick_all().await;
    let server = w.placement.assignments[0].server.clone();
    let (node, duty) = w.node(&server);
    let slot = AppSlot {
        level: LevelId::new("prod").unwrap(),
        app: AppId::new("shop").unwrap(),
        component: "web".into(),
        version: "1".into(),
    };
    let lines = duty.container(&w.state, &server, &slot);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("Environment=PGDATABASE=shop_main"))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("Environment=CELLIARY_CACHE_SESSIONS_ADDRESS="))
    );
    assert!(lines.iter().any(
        |l| l == "Secret=celliary-services-db-madrid-prod-shop-main,type=env,target=PGPASSWORD"
    ));
    let secret_values: Vec<String> = {
        let ctl = w.controller("madrid");
        let (cn, cd) = w.node(&ctl);
        let _ = cn;
        let v = cd
            .local(
                node.as_ref(),
                "connection",
                json!({ "level": "prod", "app": "shop" }),
            )
            .await
            .unwrap();
        assert_eq!(v["copies"][0]["cell"], "madrid");
        assert!(v["copies"][0]["secrets"].as_array().unwrap().len() >= 4);
        v["copies"][0]["env"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["value"].as_str().unwrap().to_string())
            .collect()
    };
    assert!(secret_values.iter().all(|v| !v.contains("password")));
    let none = duty.container(
        &w.state,
        &server,
        &AppSlot {
            app: AppId::new("ghost").unwrap(),
            ..slot
        },
    );
    assert!(none.is_empty());
}

#[tokio::test]
async fn guardians_receive_escrow_and_hand_out_repository_credentials_only_to_their_cells() {
    let mut f = comb(&["madrid", "frankfurt", "lisbon"]);
    guard(&mut f, "madrid", "frankfurt", GuardianMode::Hot);
    deploy(&mut f, "shop", SHOP);
    let w = World::new(&f, &Config::default(), false);
    let fra = w.controller("frankfurt");
    w.tick(&fra).await;
    let madrid = w.controller("madrid");
    let o = w.tick(&madrid).await;
    assert!(
        !o.errors
            .iter()
            .any(|e| e.contains("escrow failed") || e.contains("no repository")),
        "{:?}",
        o.errors
    );
    let (mnode, _) = w.node(&madrid);
    let rec = mnode
        .secrets
        .clone()
        .unwrap()
        .read("services/madrid/repo/frankfurt")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rec["bucket"], "celliary-backup-madrid");
    let (fnode, fduty) = w.node(&fra);
    assert!(
        fnode
            .secrets
            .clone()
            .unwrap()
            .read("services/madrid/s3/tls")
            .await
            .unwrap()
            .is_some()
    );
    let lisbon = w.controller("lisbon");
    let (lnode, _) = w.node(&lisbon);
    let from = lnode.state().servers[&lisbon].clone();
    let r = fduty
        .handle(
            fnode.as_ref(),
            &from,
            "repo-credentials",
            br#"{"source":"lisbon"}"#,
        )
        .await;
    assert!(matches!(r, Err(DutyError::Forbidden(_))));
    let r = fduty
        .handle(
            fnode.as_ref(),
            &from,
            "escrow-get",
            br#"{"source":"madrid"}"#,
        )
        .await;
    assert!(matches!(r, Err(DutyError::Forbidden(_))));
}

#[tokio::test]
async fn a_takeover_moves_the_primary_to_the_guardian_in_the_plan_and_reports() {
    let mut f = comb(&["madrid", "frankfurt"]);
    guard(&mut f, "madrid", "frankfurt", GuardianMode::Hot);
    deploy(&mut f, "shop", SHOP);
    crate::plan::tests::takeover(&mut f, "madrid", "frankfurt");
    let w = World::new(&f, &Config::default(), true);
    let out = w.tick_all().await;
    let fra: Vec<_> = out
        .iter()
        .filter(|(s, _)| s.as_str().starts_with("frankfurt"))
        .flat_map(|(_, o)| o.services.iter())
        .filter(|s| s.kind == "postgresql")
        .collect();
    assert_eq!(fra.len(), 3);
    assert!(fra.iter().all(|s| s.role == "primary"));
    let ctl = w.controller("frankfurt");
    let o = &out[&ctl];
    assert!(o.controller_drafts.iter().any(|d| matches!(&d.action,
        Action::BackupDone { cell: c, .. } if c.as_str() == "madrid")));
    let (node, duty) = w.node(&ctl);
    let v = duty
        .local(
            node.as_ref(),
            "run",
            json!({ "cell": "madrid", "what": "backup" }),
        )
        .await;
    assert!(
        v.is_err(),
        "the home cell serves no primary during a takeover"
    );
    let v = duty
        .local(
            node.as_ref(),
            "run",
            json!({ "cell": "frankfurt", "what": "vacuum" }),
        )
        .await;
    assert!(matches!(v, Err(DutyError::BadRequest(_))));
    let v = duty
        .local(
            node.as_ref(),
            "run",
            json!({ "cell": "frankfurt", "what": "backup" }),
        )
        .await
        .unwrap();
    assert_eq!(v["accepted"], json!(["madrid-prod"]));
    let o = w.tick(&ctl).await;
    assert!(o.drafts.iter().any(|d| matches!(&d.action,
        Action::BackupDone { detail, .. } if detail.contains("on request"))));
}

#[tokio::test]
async fn disabled_services_do_nothing() {
    let mut f = comb(&["madrid"]);
    deploy(&mut f, "shop", SHOP);
    let cfg = Config {
        enabled: false,
        ..Config::default()
    };
    assert!(crate::duties(&cfg).is_empty());
    let w = World::new(&f, &cfg, true);
    let out = w.tick_all().await;
    assert!(w.units().is_empty());
    assert!(
        out.values()
            .all(|o| o.services.is_empty() && o.drafts.is_empty())
    );
}
