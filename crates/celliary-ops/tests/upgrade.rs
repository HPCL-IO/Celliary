mod support;

use celliary_core::*;
use celliary_duty::Duty;
use celliary_ops::UpgradeConfig;
use celliary_ops::upgrade::{BUILT, UpgradeDuty};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use support::*;

const TARGET: &str = "x86_64-unknown-linux-gnu";
const NEXT: &str = "9.9.0";

type Duties = Arc<Mutex<BTreeMap<ServerId, Arc<UpgradeDuty>>>>;

fn cfg() -> UpgradeConfig {
    UpgradeConfig {
        target: Some(TARGET.into()),
        canary_ms: 30_000,
        wave_ms: 20_000,
        step_timeout_ms: 120_000,
        ..UpgradeConfig::default()
    }
}

fn mesh(cells: &[&str], odd: Option<&str>) -> (Arc<Mesh>, Duties) {
    let duties: Duties = Arc::new(Mutex::new(BTreeMap::new()));
    let d2 = duties.clone();
    let odd = odd.map(|s| ServerId::new(s).unwrap());
    let mesh = Mesh::new(Mesh::fixture(cells), true, move |server| {
        let mut c = cfg();
        if odd.as_ref() == Some(server) {
            c.target = Some("riscv64gc-unknown-linux-gnu".into());
        }
        let d = Arc::new(UpgradeDuty::new(c));
        d2.lock().insert(server.clone(), d.clone());
        vec![d as Arc<dyn Duty>]
    });
    (mesh, duties)
}

fn artifacts() -> Vec<Artifact> {
    vec![
        Artifact {
            target: TARGET.into(),
            url: "https://releases.example.net/celliary-9.9.0-x86_64".into(),
            sha256: "a".repeat(64),
        },
        Artifact {
            target: "aarch64-unknown-linux-gnu".into(),
            url: "https://releases.example.net/celliary-9.9.0-aarch64".into(),
            sha256: "b".repeat(64),
        },
    ]
}

fn start(mesh: &Mesh, sign: bool) -> ObjectId {
    let root = mesh.fixture.lock().root.clone();
    let arts = artifacts();
    let signature = if sign {
        root.sign_b64(&upgrade_message(NEXT, &arts))
    } else {
        celliary_core::crypto::KeyPair::generate().sign_b64(&upgrade_message(NEXT, &arts))
    };
    let id = ObjectId::new("upg-1").unwrap();
    mesh.write_admin(Action::UpgradeStart {
        upgrade: id.clone(),
        version: NEXT.into(),
        artifacts: arts,
        signature,
    });
    id
}

fn upgrade(mesh: &Mesh, id: &ObjectId) -> Upgrade {
    mesh.state().upgrades[id].clone()
}

fn finished(u: &Upgrade) -> bool {
    u.history.iter().any(|s| {
        matches!(
            s.state,
            ReleaseState::Done | ReleaseState::RolledBack { .. }
        )
    })
}

fn versions(duties: &Duties) -> BTreeMap<String, String> {
    duties
        .lock()
        .iter()
        .map(|(s, d)| (s.to_string(), d.running(true)))
        .collect()
}

fn busy_per_cell(duties: &Duties) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for (s, d) in duties.lock().iter() {
        if d.job().is_some() {
            *out.entry(s.as_str()[..3].to_string()).or_insert(0) += 1;
        }
    }
    out
}

async fn run_until(
    mesh: &Mesh,
    duties: &Duties,
    id: &ObjectId,
    max: usize,
    mut each: impl FnMut(&Mesh, &Duties),
) -> Upgrade {
    for _ in 0..max {
        mesh.round().await;
        each(mesh, duties);
        mesh.time.advance(5_000);
        let u = upgrade(mesh, id);
        if finished(&u) {
            return u;
        }
    }
    panic!(
        "the upgrade did not finish: {:?}",
        upgrade(mesh, id).history
    );
}

#[tokio::test]
async fn a_signed_upgrade_rolls_through_the_cells_in_waves() {
    let (mesh, duties) = mesh(&["ams", "fra", "par"], None);
    let id = start(&mesh, true);
    let mut max_busy = 0;
    let u = run_until(&mesh, &duties, &id, 400, |_, d| {
        max_busy = max_busy.max(busy_per_cell(d).values().copied().max().unwrap_or(0));
    })
    .await;
    assert_eq!(u.state, ReleaseState::Done, "{:?}", u.history);
    assert_eq!(max_busy, 1, "one server of a cell at a time");
    assert!(versions(&duties).values().all(|v| v == NEXT));

    let steps: Vec<&ReleaseState> = u.history.iter().map(|s| &s.state).collect();
    assert_eq!(steps[0], &ReleaseState::Planned);
    assert_eq!(
        steps[1],
        &ReleaseState::Canary {
            server: ServerId::new("ams-a-2").unwrap()
        }
    );
    let at = |pred: &dyn Fn(&ReleaseState) -> bool| {
        u.history
            .iter()
            .filter(|s| pred(&s.state))
            .map(|s| s.at.wall_ms)
            .collect::<Vec<_>>()
    };
    let wave1 = at(&|s| matches!(s, ReleaseState::Wave { wave: 1, of: 1 }));
    assert_eq!(wave1.len(), 1);
    let ams_done = at(
        &|s| matches!(s, ReleaseState::Cell { cell, done: 6, total: 6 } if cell.as_str() == "ams"),
    );
    assert_eq!(ams_done.len(), 1);
    assert!(wave1[0] >= ams_done[0] + cfg().wave_ms);
    for c in ["fra", "par"] {
        let first = at(&|s| matches!(s, ReleaseState::Cell { cell, .. } if cell.as_str() == c));
        assert!(!first.is_empty(), "{c}");
        assert!(first[0] >= wave1[0], "{c} started before its wave");
    }
    let ams_steps = at(&|s| matches!(s, ReleaseState::Cell { cell, .. } if cell.as_str() == "ams"));
    let canary_done = ams_steps[0];
    let second = mesh
        .calls
        .lock()
        .iter()
        .filter(|(_, to, c)| c == "ops-upgrade/install" && to.as_str().starts_with("ams"))
        .map(|(_, to, _)| to.clone())
        .collect::<Vec<_>>();
    assert_eq!(second[0].as_str(), "ams-a-2");
    assert!(ams_steps.len() >= 6);
    assert!(ams_steps[1] >= canary_done + cfg().canary_ms);
    let last = &u.history[u.history.len() - 1];
    assert_eq!(last.state, ReleaseState::Done);
    let status = duties.lock()[&ServerId::new("par-c-2").unwrap()].running(true);
    assert_eq!(status, NEXT);
}

#[tokio::test]
async fn every_server_drains_before_its_restart_and_the_cell_keeps_a_controller() {
    let (mesh, duties) = mesh(&["ams"], None);
    let first = mesh.controllers()[&CellId::new("ams").unwrap()].clone();
    let id = start(&mesh, true);
    let mut seen_draining = std::collections::BTreeSet::new();
    let mut handed_over = false;
    let u = run_until(&mesh, &duties, &id, 400, |m, d| {
        for (s, duty) in d.lock().iter() {
            let phase = duty.job().map(|j| j.phase);
            if matches!(
                phase,
                Some(
                    celliary_ops::upgrade::Phase::Draining
                        | celliary_ops::upgrade::Phase::Restarting
                )
            ) {
                seen_draining.insert(s.clone());
                assert!(
                    m.node(s.as_str()).drain.draining(),
                    "{s} restarts undrained"
                );
                let now = m.controllers();
                assert_ne!(now.get(&CellId::new("ams").unwrap()), Some(s));
                if *s == first {
                    handed_over = now.contains_key(&CellId::new("ams").unwrap());
                }
            }
        }
    })
    .await;
    assert_eq!(u.state, ReleaseState::Done, "{:?}", u.history);
    assert_eq!(seen_draining.len(), 6);
    assert!(
        handed_over,
        "another voter drives the cell while {first} drains"
    );
    for s in &seen_draining {
        let n = mesh.node(s.as_str());
        assert!(!n.drain.draining(), "{s} stays drained after its restart");
        assert_eq!(n.drain.drained.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
    assert_eq!(mesh.controllers()[&CellId::new("ams").unwrap()], first);
}

#[tokio::test]
async fn an_upgrade_without_a_valid_root_signature_is_refused() {
    let (mesh, duties) = mesh(&["ams", "fra"], None);
    let id = start(&mesh, false);
    let u = run_until(&mesh, &duties, &id, 5, |_, _| {}).await;
    match &u.state {
        ReleaseState::RolledBack { reason } => {
            assert!(reason.contains("root signature"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    mesh.run(5, 5_000).await;
    assert!(versions(&duties).values().all(|v| v == BUILT));
    assert!(
        !mesh
            .calls
            .lock()
            .iter()
            .any(|(_, _, c)| c == "ops-upgrade/install")
    );
}

#[tokio::test]
async fn a_server_that_cannot_install_stops_the_wave() {
    let (mesh, duties) = mesh(&["ams", "fra"], Some("ams-b-2"));
    let id = start(&mesh, true);
    let u = run_until(&mesh, &duties, &id, 200, |_, _| {}).await;
    match &u.state {
        ReleaseState::RolledBack { reason } => {
            assert!(
                reason.starts_with("ams-b-2: install of 9.9.0 failed"),
                "{reason}"
            );
            assert!(reason.contains("riscv64gc"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    mesh.run(30, 5_000).await;
    let v = versions(&duties);
    assert_eq!(v["ams-a-2"], NEXT);
    assert_eq!(v["ams-b-2"], BUILT);
    assert!(
        v.iter()
            .filter(|(s, _)| s.starts_with("fra"))
            .all(|(_, v)| v == BUILT)
    );
    assert!(
        !mesh
            .calls
            .lock()
            .iter()
            .any(|(_, to, c)| c == "ops-upgrade/install" && to.as_str().starts_with("fra"))
    );
}

#[tokio::test]
async fn a_server_that_does_not_come_back_is_rolled_back_and_the_wave_stops() {
    let (mesh, duties) = mesh(&["ams", "fra"], None);
    let id = start(&mesh, true);
    let canary = ServerId::new("ams-a-2").unwrap();
    let mut downed = false;
    let u = run_until(&mesh, &duties, &id, 200, |m, d| {
        if !downed && d.lock()[&canary].job().is_some() {
            m.set_down("ams-a-2", true);
            downed = true;
        }
    })
    .await;
    assert!(downed);
    match &u.state {
        ReleaseState::RolledBack { reason } => {
            assert!(
                reason.starts_with("ams-a-2: did not come back healthy with 9.9.0"),
                "{reason}"
            )
        }
        other => panic!("{other:?}"),
    }
    mesh.set_down("ams-a-2", false);
    mesh.sync();
    mesh.run(10, 5_000).await;
    let v = versions(&duties);
    assert!(v.values().all(|x| x == BUILT), "{v:?}");
    let svc = mesh.service("ams-a-2", "celliary").unwrap();
    assert!(svc.detail.contains("rolled back"), "{}", svc.detail);
}

#[tokio::test]
async fn servers_refuse_upgrade_calls_from_outside_their_cell() {
    let (mesh, duties) = mesh(&["ams", "fra"], None);
    let id = start(&mesh, true);
    let fra = mesh.state().servers[&ServerId::new("fra-a-1").unwrap()].clone();
    let ams_worker = mesh.state().servers[&ServerId::new("ams-a-2").unwrap()].clone();
    let target = mesh.node("ams-b-2");
    let duty = duties.lock()[&ServerId::new("ams-b-2").unwrap()].clone();
    let body = serde_json::to_vec(&serde_json::json!({ "upgrade": id })).unwrap();
    for from in [&fra, &ams_worker] {
        let r = duty.handle(target.as_ref(), from, "install", &body).await;
        assert!(r.is_err(), "{}", from.id);
    }
    let ams_voter = mesh.state().servers[&ServerId::new("ams-a-1").unwrap()].clone();
    let r = duty
        .handle(target.as_ref(), &ams_voter, "install", &body)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&r).unwrap();
    assert_eq!(v["state"], "started");
}
