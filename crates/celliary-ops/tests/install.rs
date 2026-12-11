mod support;

use axum::Router;
use axum::routing::get;
use celliary_core::*;
use celliary_duty::Duty;
use celliary_ops::UpgradeConfig;
use celliary_ops::upgrade::{
    BUILT, Marker, UpgradeDuty, download, previous_path, read_marker, restore, swap,
};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use support::*;

const TARGET: &str = "x86_64-unknown-linux-gnu";

fn sample_binary() -> (PathBuf, String) {
    let cargo = PathBuf::from(std::env::var("CARGO").expect("run under cargo"));
    let out = std::process::Command::new(&cargo)
        .arg("--version")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let version = text.split_whitespace().nth(1).unwrap().to_string();
    (cargo, version)
}

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "celliary.exe"
    } else {
        "celliary"
    }
}

async fn serve(bytes: Vec<u8>) -> String {
    let big = vec![7u8; 3 * 1024 * 1024];
    let app = Router::new()
        .route("/celliary-next", get(move || async move { bytes.clone() }))
        .route("/big", get(move || async move { big.clone() }));
    let mut found = None;
    for port in 22200..22300 {
        if let Ok(l) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            found = Some(l);
            break;
        }
    }
    let listener = found.expect("no free port in 22200-22299");
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[tokio::test]
async fn downloads_are_hashed_and_bounded() {
    let base = serve(b"new binary".to_vec()).await;
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("part");
    let got = download(&format!("{base}/celliary-next"), &to, 1 << 20, 10_000)
        .await
        .unwrap();
    assert_eq!(got, sha(b"new binary"));
    assert_eq!(std::fs::read(&to).unwrap(), b"new binary");
    let e = download(&format!("{base}/big"), &to, 1 << 20, 10_000)
        .await
        .unwrap_err();
    assert!(e.contains("larger than"), "{e}");
    assert!(!to.exists());
    let e = download(&format!("{base}/missing"), &to, 1 << 20, 10_000)
        .await
        .unwrap_err();
    assert_eq!(e, "download: HTTP 404");
    assert!(
        download("ftp://example.net/x", &to, 1, 1_000)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn swaps_keep_the_previous_binary_and_restore_it() {
    let (sample, version) = sample_binary();
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join(binary_name());
    std::fs::write(&binary, b"old binary").unwrap();
    let part = dir.path().join("part");
    std::fs::copy(&sample, &part).unwrap();

    let e = swap(&binary, &part, "0.0.1").await.unwrap_err();
    assert!(e.contains("not 0.0.1"), "{e}");
    assert_eq!(std::fs::read(&binary).unwrap(), b"old binary");

    swap(&binary, &part, &version).await.unwrap();
    assert_eq!(
        std::fs::read(&binary).unwrap(),
        std::fs::read(&sample).unwrap()
    );
    assert_eq!(
        std::fs::read(previous_path(&binary)).unwrap(),
        b"old binary"
    );
    assert!(!part.exists());
    let mut restored = restore(&binary).await;
    for _ in 0..40 {
        match &restored {
            Err(e) if cfg!(windows) && e.contains("os error 5") => {
                tokio::time::sleep(Duration::from_millis(250)).await;
                restored = restore(&binary).await;
            }
            _ => break,
        }
    }
    restored.unwrap();
    assert_eq!(std::fs::read(&binary).unwrap(), b"old binary");
    let leftovers: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

struct Rig {
    mesh: Arc<Mesh>,
    duty: Arc<UpgradeDuty>,
    binary: PathBuf,
    data: PathBuf,
    _dir: tempfile::TempDir,
}

const SERVER: &str = "ams-b-2";

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("bin").join(binary_name());
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, b"old binary").unwrap();
    let data = dir.path().join("data");
    let cfg = UpgradeConfig {
        enabled: false,
        binary: binary.clone(),
        target: Some(TARGET.into()),
        require_systemd: false,
        confirm_ms: 600_000,
        ..UpgradeConfig::default()
    };
    let slot: Arc<parking_lot::Mutex<Option<Arc<UpgradeDuty>>>> = Default::default();
    let s2 = slot.clone();
    let mesh = Mesh::new(Mesh::fixture(&["ams"]), false, move |server| {
        let d = Arc::new(UpgradeDuty::new(cfg.clone()));
        if server.as_str() == SERVER {
            *s2.lock() = Some(d.clone());
        }
        vec![d as Arc<dyn Duty>]
    });
    *mesh.node(SERVER).data_dir.write() = Some(data.clone());
    let duty = slot.lock().clone().unwrap();
    Rig {
        mesh,
        duty,
        binary,
        data,
        _dir: dir,
    }
}

fn start(mesh: &Mesh, version: &str, url: &str, sha256: &str) -> ObjectId {
    let arts = vec![Artifact {
        target: TARGET.into(),
        url: url.into(),
        sha256: sha256.into(),
    }];
    let signature = mesh
        .fixture
        .lock()
        .root
        .sign_b64(&upgrade_message(version, &arts));
    let id = ObjectId::generate("upg");
    mesh.write_admin(Action::UpgradeStart {
        upgrade: id.clone(),
        version: version.into(),
        artifacts: arts,
        signature,
    });
    id
}

fn commands(mesh: &Mesh) -> Vec<String> {
    mesh.node(SERVER).runner.commands.lock().clone()
}

async fn install(r: &Rig, id: &ObjectId) -> serde_json::Value {
    let voter = r.mesh.state().servers[&ServerId::new("ams-a-1").unwrap()].clone();
    let body = serde_json::to_vec(&serde_json::json!({ "upgrade": id })).unwrap();
    let out = r
        .duty
        .handle(r.mesh.node(SERVER).as_ref(), &voter, "install", &body)
        .await
        .unwrap();
    serde_json::from_slice(&out).unwrap()
}

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..300 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn a_real_install_downloads_checks_swaps_and_restarts() {
    let (sample, version) = sample_binary();
    let bytes = std::fs::read(&sample).unwrap();
    let base = serve(bytes.clone()).await;
    let r = rig();

    let bad = start(
        &r.mesh,
        &version,
        &format!("{base}/celliary-next"),
        &"0".repeat(64),
    );
    assert_eq!(install(&r, &bad).await["state"], "started");
    wait_for("the SHA-256 check", || {
        r.duty.job().is_some_and(|j| {
            matches!(j.phase, celliary_ops::upgrade::Phase::Failed(ref e) if e.contains("SHA-256 mismatch"))
        })
    })
    .await;
    assert_eq!(std::fs::read(&r.binary).unwrap(), b"old binary");
    r.mesh.run(1, 5_000).await;
    let svc = r.mesh.service(SERVER, "celliary").unwrap();
    assert!(!svc.healthy);
    assert!(
        svc.detail
            .starts_with(&format!("install of {version} failed: SHA-256 mismatch")),
        "{}",
        svc.detail
    );

    let good = start(
        &r.mesh,
        &version,
        &format!("{base}/celliary-next"),
        &sha(&bytes),
    );
    assert_eq!(install(&r, &good).await["state"], "started");
    assert_ne!(install(&r, &good).await["state"], "started");
    wait_for("the restart", || {
        commands(&r.mesh)
            .iter()
            .any(|c| c == "systemctl restart --no-block celliary-agent.service")
    })
    .await;
    assert_eq!(std::fs::read(&r.binary).unwrap(), bytes);
    assert_eq!(
        std::fs::read(previous_path(&r.binary)).unwrap(),
        b"old binary"
    );
    let m = read_marker(&r.data).unwrap();
    assert_eq!(m.upgrade, good);
    assert_eq!(m.version, version);
    assert_eq!(m.from, BUILT);

    let after = Arc::new(UpgradeDuty::new(UpgradeConfig {
        enabled: false,
        binary: r.binary.clone(),
        require_systemd: false,
        ..UpgradeConfig::default()
    }));
    r.mesh
        .nodes
        .write()
        .get_mut(&ServerId::new(SERVER).unwrap())
        .unwrap()
        .1 = vec![after.clone() as Arc<dyn Duty>];
    r.mesh.run(1, 5_000).await;
    assert!(read_marker(&r.data).is_none());
    let svc = r.mesh.service(SERVER, "celliary").unwrap();
    assert!(!svc.healthy);
    assert!(svc.detail.contains("did not start"), "{}", svc.detail);
}

fn marker(r: &Rig, upgrade: &ObjectId, installed_ms: u64) {
    std::fs::create_dir_all(r.data.join("upgrade")).unwrap();
    std::fs::write(
        r.data.join("upgrade").join("pending.json"),
        serde_json::to_vec(&Marker {
            upgrade: upgrade.clone(),
            version: BUILT.into(),
            from: "0.0.9".into(),
            installed_ms,
        })
        .unwrap(),
    )
    .unwrap();
    std::fs::write(previous_path(&r.binary), b"previous binary").unwrap();
    std::fs::write(&r.binary, b"new binary").unwrap();
}

fn progress(r: &Rig, upgrade: &ObjectId, state: ReleaseState) {
    r.mesh.controller_write(
        "ams-a-1",
        Action::UpgradeProgress {
            upgrade: upgrade.clone(),
            state,
        },
    );
}

#[tokio::test]
async fn a_new_binary_stays_once_its_cell_confirms_it() {
    let r = rig();
    let id = start(
        &r.mesh,
        BUILT,
        "https://releases.example.net/x",
        &"a".repeat(64),
    );
    marker(&r, &id, r.mesh.now() - 1_000);
    r.mesh.run(1, 5_000).await;
    assert!(read_marker(&r.data).is_some());
    progress(
        &r,
        &id,
        ReleaseState::Cell {
            cell: CellId::new("ams").unwrap(),
            done: 3,
            total: 6,
        },
    );
    r.mesh.run(1, 5_000).await;
    assert!(read_marker(&r.data).is_none());
    assert_eq!(std::fs::read(&r.binary).unwrap(), b"new binary");
    assert!(commands(&r.mesh).is_empty());
    let svc = r.mesh.service(SERVER, "celliary").unwrap();
    assert!(svc.healthy);
    assert!(svc.detail.contains("confirmed"), "{}", svc.detail);
}

#[tokio::test]
async fn a_new_binary_the_cell_rejects_is_rolled_back() {
    let r = rig();
    let id = start(
        &r.mesh,
        BUILT,
        "https://releases.example.net/x",
        &"a".repeat(64),
    );
    marker(&r, &id, r.mesh.now() - 1_000);
    progress(
        &r,
        &id,
        ReleaseState::RolledBack {
            reason: format!("{SERVER}: did not come back healthy with {BUILT} within 15 min"),
        },
    );
    r.mesh.run(1, 5_000).await;
    assert_eq!(std::fs::read(&r.binary).unwrap(), b"previous binary");
    assert!(read_marker(&r.data).is_none());
    wait_for("the restart", || {
        commands(&r.mesh)
            .iter()
            .any(|c| c == "systemctl restart --no-block celliary-agent.service")
    })
    .await;
}

#[tokio::test]
async fn a_new_binary_nobody_confirms_is_rolled_back_in_time() {
    let r = rig();
    let id = start(
        &r.mesh,
        BUILT,
        "https://releases.example.net/x",
        &"a".repeat(64),
    );
    marker(&r, &id, r.mesh.now() - 1_000);
    progress(
        &r,
        &id,
        ReleaseState::RolledBack {
            reason: "ams-c-2: install of x failed".into(),
        },
    );
    r.mesh.run(1, 5_000).await;
    assert_eq!(std::fs::read(&r.binary).unwrap(), b"new binary");
    r.mesh.time.advance(600_000);
    r.mesh.run(1, 5_000).await;
    assert_eq!(std::fs::read(&r.binary).unwrap(), b"previous binary");
    let svc = r.mesh.service(SERVER, "celliary").unwrap();
    assert!(svc.detail.contains("did not confirm"), "{}", svc.detail);
}
