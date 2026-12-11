mod common;

use async_trait::async_trait;
use axum::Json;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get};
use celliary_core::crypto::KeyPair;
use celliary_core::fixture::{Fixture, SiteSpec};
use celliary_core::writer::EntryWriter;
use celliary_core::*;
use celliary_duty::{Duty, MemorySecretStore, NodeHandle, Runner, SecretStore};
use celliary_net::{Edge, EdgeSite};
use celliary_secrets::acme::{Acme, AcmeSettings, Challenge, Method, Progress, Publisher};
use celliary_secrets::bao::{Bao, HttpBao};
use celliary_secrets::certs::{self, CertRecord};
use celliary_secrets::dns::{self, Cloudflare, Record};
use celliary_secrets::issue::{ChallengePublisher, Challenges, DnsWay};
use celliary_secrets::{Config, SecretsDuty, vault};
use common::{Net, round};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

const NETWORK: &str = "celliary-secrets-net";

fn podman(args: &[&str]) -> Result<String, String> {
    let out = Command::new("podman")
        .args(args)
        .output()
        .map_err(|e| format!("podman: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "podman {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn podman_stdin(args: &[&str], input: &str) -> Result<(), String> {
    let mut child = Command::new("podman")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).to_string())
    }
}

#[derive(Default)]
struct Cleanup {
    containers: Vec<String>,
    volumes: Vec<String>,
    network: bool,
}

impl Cleanup {
    fn container(&mut self, name: &str) {
        let _ = podman(&["rm", "-f", "-t", "0", name]);
        self.containers.push(name.to_string());
    }

    fn volume(&mut self, name: &str) {
        let _ = podman(&["volume", "rm", "-f", name]);
        self.volumes.push(name.to_string());
    }

    fn network(&mut self) {
        let _ = podman(&["network", "create", NETWORK]);
        self.network = true;
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for c in &self.containers {
            let _ = podman(&["rm", "-f", "-t", "0", c]);
        }
        for v in &self.volumes {
            let _ = podman(&["volume", "rm", "-f", v]);
        }
        if self.network {
            let _ = podman(&["network", "rm", "-f", NETWORK]);
        }
    }
}

fn container_ip(name: &str) -> String {
    podman(&[
        "inspect",
        name,
        "--format",
        "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
    ])
    .unwrap()
}

async fn eventually<F, Fut, T>(what: &str, tries: usize, mut f: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let mut last = String::new();
    for _ in 0..tries {
        match f().await {
            Ok(v) => return v,
            Err(e) => last = e,
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
    }
    panic!("{what}: {last}");
}

fn join_voter(f: &mut Fixture, id: &str, site: &str, address: &str) -> ServerId {
    let id = ServerId::new(id).unwrap();
    let key = KeyPair::generate();
    f.root_write(Action::ServerJoin {
        server: id.clone(),
        cell: CellId::new("madrid").unwrap(),
        site: SiteId::new(site).unwrap(),
        address: address.into(),
        roles: [Role::Voter].into_iter().collect(),
        public_key: key.public_b64(),
        os: "debian-13".into(),
        cpu: 4,
        memory_mb: 8192,
        disk_gb: 100,
    });
    f.writers.insert(
        id.clone(),
        EntryWriter::node(id.clone(), CellId::new("madrid").unwrap(), key.clone(), 1),
    );
    f.keys.insert(id.clone(), key);
    id
}

async fn raft_nodes(port: u16, root: &str) -> Result<Vec<String>, String> {
    let raft: Value = reqwest::Client::new()
        .get(format!(
            "http://127.0.0.1:{port}/v1/sys/storage/raft/configuration"
        ))
        .header("X-Vault-Token", root)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let mut nodes: Vec<String> = raft["data"]["config"]["servers"]
        .as_array()
        .ok_or_else(|| raft.to_string())?
        .iter()
        .filter_map(|s| s["node_id"].as_str().map(str::to_string))
        .collect();
    nodes.sort();
    Ok(nodes)
}

fn voter_fixture(n: usize) -> (Fixture, Vec<ServerId>) {
    let mut f = Fixture::new("acme");
    let sites: Vec<String> = (0..n)
        .map(|i| format!("madrid-{}", ["a", "b", "c"][i]))
        .collect();
    let specs: Vec<SiteSpec> = sites
        .iter()
        .map(|s| SiteSpec {
            id: s,
            city: "Madrid",
            lat: 40.0,
            lon: -3.0,
        })
        .collect();
    f.add_cell("madrid", "eu", "Madrid", 40.0, -3.0, &specs);
    let mut ids = Vec::new();
    for (i, site) in sites.iter().enumerate() {
        ids.push(join_voter(
            &mut f,
            &format!("{site}-1"),
            site,
            &format!("celliary-secrets-bao-{}", i + 1),
        ));
    }
    let worker = ServerId::new("madrid-a-2").unwrap();
    f.add_server("madrid-a-2", "madrid", "madrid-a", &[Role::Worker]);
    ids.push(worker);
    (f, ids)
}

fn bao_config(dir: &Path) -> PathBuf {
    dir.join("secrets").join("openbao").join("config")
}

fn expose_local_listener(config: &Path) {
    let file = config.join("celliary.hcl");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        text.replace("address = \"127.0.0.1:8210\"", "address = \"0.0.0.0:8210\""),
    )
    .unwrap();
}

fn start_bao(i: usize, config: &Path) {
    expose_local_listener(config);
    let name = format!("celliary-secrets-bao-{i}");
    let port = format!("{}:8210", 19200 + i);
    let conf = format!("{}:/openbao/config", config.display());
    let data = format!("{name}-data:/openbao/file");
    podman(&[
        "run",
        "-d",
        "--name",
        &name,
        "--network",
        NETWORK,
        "--cap-add",
        "IPC_LOCK",
        "-p",
        &port,
        "-v",
        &conf,
        "-v",
        &data,
        "docker.io/openbao/openbao:2.4.4",
        "server",
    ])
    .unwrap();
}

async fn sealed(bao: &HttpBao) -> Result<bool, String> {
    bao.status().await.map(|s| s.sealed)
}

/// Needs Podman with docker.io/openbao/openbao:2.4.4. Run with
/// `cargo test -p celliary-secrets --test real -- --ignored --test-threads 1`.
#[tokio::test]
#[ignore]
async fn openbao_cell_initialises_joins_unseals_and_keeps_kv() {
    let mut clean = Cleanup::default();
    clean.network();
    for i in 1..=4 {
        clean.container(&format!("celliary-secrets-bao-{i}"));
        clean.volume(&format!("celliary-secrets-bao-{i}-data"));
    }
    let (f, ids) = voter_fixture(3);
    let net = Net::new(f);
    let mut baos = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let duty = if i < 3 {
            let bao = Arc::new(HttpBao::new(format!("http://127.0.0.1:{}", 19201 + i)));
            baos.push(bao.clone());
            SecretsDuty::with_bao(Config::default(), bao)
        } else {
            SecretsDuty::new(Config::default())
        };
        net.add(id, duty.inline());
    }
    round(&net, None).await;
    for (i, id) in ids[..3].iter().enumerate() {
        let node = net.node(id);
        assert!(node.runner.units.lock().contains_key(vault::OPENBAO_UNIT));
        start_bao(i + 1, &bao_config(node.dir.path()));
    }
    eventually("OpenBao answers", 30, || {
        let b = baos.clone();
        async move {
            for x in &b {
                x.status().await?;
            }
            Ok(())
        }
    })
    .await;
    eventually("every voter is unsealed", 40, || {
        let net = net.clone();
        let b = baos.clone();
        async move {
            let errors = round(&net, None).await;
            for x in &b {
                if sealed(x).await? {
                    return Err(format!("still sealed: {errors:?}"));
                }
            }
            Ok(())
        }
    })
    .await;
    let state = net.state();
    let record = &state.vaults[&CellId::new("madrid").unwrap()];
    assert_eq!(record.by, ids[0]);
    assert_eq!(record.sealed.len(), 3);
    let held = vault::open_held(
        &state,
        &net.node(&ids[0]).key,
        &CellId::new("madrid").unwrap(),
        &ids[0],
    )
    .unwrap()
    .unwrap();
    let root = held.root_token.clone();
    let raft = eventually("Autopilot makes every joined node a Raft voter", 60, || {
        let root = root.clone();
        async move {
            let raft: Value = reqwest::Client::new()
                .get("http://127.0.0.1:19201/v1/sys/storage/raft/configuration")
                .header("X-Vault-Token", &root)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .json()
                .await
                .map_err(|e| e.to_string())?;
            let servers = raft["data"]["config"]["servers"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if servers.len() == 3 && servers.iter().all(|s| s["voter"] == true) {
                Ok(servers)
            } else {
                Err(raft.to_string())
            }
        }
    })
    .await;
    let mut nodes: Vec<&str> = raft
        .iter()
        .map(|s| s["node_id"].as_str().unwrap())
        .collect();
    nodes.sort();
    assert_eq!(
        nodes,
        ids[..3].iter().map(ServerId::as_str).collect::<Vec<_>>()
    );

    round(&net, None).await;
    let a = net.node(&ids[1]).duty.secret_store().unwrap();
    let b = net.node(&ids[2]).duty.secret_store().unwrap();
    let w = net.node(&ids[3]).duty.secret_store().unwrap();
    let data = BTreeMap::from([("password".to_string(), "generated-test-value".to_string())]);
    a.write("net/ziti/admin", &data).await.unwrap();
    assert_eq!(
        b.read("net/ziti/admin").await.unwrap(),
        Some(data.clone()),
        "Raft carries KV to the other voters"
    );
    assert_eq!(
        w.read("net/ziti/admin").await.unwrap(),
        Some(data.clone()),
        "workers reach the store over duty calls"
    );
    assert_eq!(a.list("net/").await.unwrap(), ["net/ziti/admin"]);

    let node = net.node(&ids[1]);
    expose_local_listener(&bao_config(node.dir.path()));
    podman(&["restart", "-t", "2", "celliary-secrets-bao-2"]).unwrap();
    eventually("restarted voter answers sealed", 30, || {
        let x = baos[1].clone();
        async move {
            if sealed(&x).await? {
                Ok(())
            } else {
                Err("not sealed yet".into())
            }
        }
    })
    .await;
    net.cut.lock().extend([ids[0].clone(), ids[2].clone()]);
    let errors = round(&net, Some(std::slice::from_ref(&ids[1]))).await;
    assert!(
        errors[&ids[1]].iter().any(|e| e.contains("unseal shares")),
        "{errors:?}"
    );
    assert!(sealed(&baos[1]).await.unwrap(), "one share is not enough");
    net.cut.lock().clear();
    round(&net, Some(std::slice::from_ref(&ids[1]))).await;
    assert!(
        !sealed(&baos[1]).await.unwrap(),
        "own share plus a share from another voter unseal it"
    );
    round(&net, None).await;
    assert_eq!(
        net.node(&ids[1])
            .duty
            .secret_store()
            .unwrap()
            .read("net/ziti/admin")
            .await
            .unwrap(),
        Some(data.clone())
    );

    let cell = CellId::new("madrid").unwrap();
    let fourth = join_voter(
        &mut net.f.lock(),
        "madrid-a-3",
        "madrid-a",
        "celliary-secrets-bao-4",
    );
    let bao4 = Arc::new(HttpBao::new("http://127.0.0.1:19204"));
    net.add(
        &fourth,
        SecretsDuty::with_bao(Config::default(), bao4.clone()).inline(),
    );
    round(&net, None).await;
    start_bao(4, &bao_config(net.node(&fourth).dir.path()));
    eventually("the new voter answers", 30, || {
        let b = bao4.clone();
        async move { b.status().await.map(|_| ()) }
    })
    .await;
    eventually("a new voter joins, unseals and holds a share", 60, || {
        let net = net.clone();
        let b = bao4.clone();
        let cell = cell.clone();
        let fourth = fourth.clone();
        async move {
            let errors = round(&net, None).await;
            if b.status().await.map(|s| s.sealed).unwrap_or(true) {
                return Err(format!("still sealed: {errors:?}"));
            }
            let holders: Vec<ServerId> = net.state().vaults[&cell].sealed.keys().cloned().collect();
            if holders.len() == 4 && holders.contains(&fourth) {
                Ok(())
            } else {
                Err(format!("holders {holders:?}: {errors:?}"))
            }
        }
    })
    .await;
    net.f.lock().root_write(Action::ServerRemove {
        server: ids[2].clone(),
    });
    let mut want: Vec<String> = [&ids[0], &ids[1], &fourth]
        .iter()
        .map(|s| s.to_string())
        .collect();
    want.sort();
    eventually(
        "a removed voter leaves the shares and OpenBao's Raft",
        60,
        || {
            let net = net.clone();
            let cell = cell.clone();
            let root = root.clone();
            let want = want.clone();
            async move {
                let errors = round(&net, None).await;
                let holders: Vec<String> = net.state().vaults[&cell]
                    .sealed
                    .keys()
                    .map(|s| s.to_string())
                    .collect();
                let nodes = raft_nodes(19201, &root).await?;
                if holders == want && nodes == want {
                    Ok(())
                } else {
                    Err(format!("holders {holders:?}, raft {nodes:?}: {errors:?}"))
                }
            }
        },
    )
    .await;
    round(&net, None).await;
    assert!(
        !net.node(&ids[0])
            .dir
            .path()
            .join("secrets/vault-rekey.json")
            .exists()
    );
    podman(&["stop", "-t", "2", "celliary-secrets-bao-3"]).unwrap();
    for (i, id) in [(1, &ids[0]), (2, &ids[1]), (4, &fourth)] {
        expose_local_listener(&bao_config(net.node(id).dir.path()));
        podman(&["restart", "-t", "2", &format!("celliary-secrets-bao-{i}")]).unwrap();
    }
    let left = [baos[0].clone(), baos[1].clone(), bao4.clone()];
    eventually("the voters left answer after their restart", 30, || {
        let left = left.clone();
        async move {
            for x in &left {
                x.status().await?;
            }
            Ok(())
        }
    })
    .await;
    eventually(
        "every voter left unseals itself with the new shares",
        60,
        || {
            let net = net.clone();
            let left = left.clone();
            async move {
                let errors = round(&net, None).await;
                for x in &left {
                    if sealed(x).await? {
                        return Err(format!("still sealed: {errors:?}"));
                    }
                }
                Ok(())
            }
        },
    )
    .await;
    round(&net, None).await;
    let store = net.node(&fourth).duty.secret_store().unwrap();
    let read = eventually(
        "the new voter reads the store once a leader serves it",
        30,
        || {
            let store = store.clone();
            async move { store.read("net/ziti/admin").await }
        },
    )
    .await;
    assert_eq!(read, Some(data));
    let audit = podman(&["logs", "celliary-secrets-bao-1"]).unwrap();
    assert!(
        audit.contains("\"type\":\"request\"") && audit.contains("\"type\":\"response\""),
        "the audit device writes to the unit's journal"
    );
}

struct NoNode;

#[async_trait]
impl NodeHandle for NoNode {
    fn server(&self) -> ServerId {
        ServerId::new("madrid-a-1").unwrap()
    }
    fn cell(&self) -> CellId {
        CellId::new("madrid").unwrap()
    }
    fn now_ms(&self) -> u64 {
        0
    }
    fn state(&self) -> CombState {
        CombState::default()
    }
    fn is_controller(&self) -> bool {
        true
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
        unimplemented!()
    }
    fn secrets(&self) -> Option<Arc<dyn SecretStore>> {
        None
    }
    fn reports(&self) -> BTreeMap<ServerId, ServerReport> {
        BTreeMap::new()
    }
    fn write(&self, _: celliary_core::action::Draft, _: bool) -> Result<Entry, String> {
        Err("no journal".into())
    }
    async fn call(&self, _: &ServerId, _: &str, _: &str, _: Vec<u8>) -> Result<Vec<u8>, String> {
        Err("no peers".into())
    }
}

struct Challtest {
    base: String,
    http: reqwest::Client,
}

impl Challtest {
    async fn post(&self, path: &str, body: Value) -> Result<(), String> {
        let r = self
            .http
            .post(format!("{}/{path}", self.base))
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(format!("{path}: {}", r.status()))
        }
    }
}

#[async_trait]
impl Publisher for Challtest {
    async fn publish(&self, _domain: &str, c: &Challenge) -> Result<(), String> {
        match c {
            Challenge::Http { token, key_auth } => {
                self.post("add-http01", json!({ "token": token, "content": key_auth }))
                    .await
            }
            Challenge::Dns { .. } => Err("use the Cloudflare mock".into()),
        }
    }

    async fn withdraw(&self, _domain: &str, c: &Challenge) {
        if let Challenge::Http { token, .. } = c {
            let _ = self.post("del-http01", json!({ "token": token })).await;
        }
    }
}

#[derive(Default)]
struct CfState {
    records: BTreeMap<String, Value>,
    seq: u64,
    txt_seen: Vec<String>,
}

#[derive(Clone)]
struct Cf {
    state: Arc<Mutex<CfState>>,
    relay: String,
}

fn cf_ok(result: Value) -> Json<Value> {
    Json(json!({ "success": true, "errors": [], "messages": [], "result": result }))
}

fn cf_auth(h: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
    if h.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer test-cf-token") {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(
                json!({ "success": false, "errors": [{ "code": 9109, "message": "Invalid access token" }] }),
            ),
        ))
    }
}

type CfResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

async fn cf_zones(h: HeaderMap, Query(q): Query<BTreeMap<String, String>>) -> CfResult {
    cf_auth(&h)?;
    let zones = if q.get("name").map(String::as_str) == Some("example.test") {
        json!([{ "id": "zone-1", "name": "example.test" }])
    } else {
        json!([])
    };
    Ok(cf_ok(zones))
}

async fn cf_list(
    State(cf): State<Cf>,
    h: HeaderMap,
    UrlPath(zone): UrlPath<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> CfResult {
    cf_auth(&h)?;
    assert_eq!(zone, "zone-1");
    let s = cf.state.lock();
    let list: Vec<Value> = s
        .records
        .values()
        .filter(|r| q.get("name").is_none_or(|n| r["name"] == n.as_str()))
        .cloned()
        .collect();
    Ok(cf_ok(Value::Array(list)))
}

async fn cf_create(
    State(cf): State<Cf>,
    h: HeaderMap,
    UrlPath(_zone): UrlPath<String>,
    Json(body): Json<Value>,
) -> CfResult {
    cf_auth(&h)?;
    let record = {
        let mut s = cf.state.lock();
        s.seq += 1;
        let id = format!("rec-{}", s.seq);
        let mut r = body.clone();
        r["id"] = json!(id);
        s.records.insert(id, r.clone());
        if body["type"] == "TXT" {
            s.txt_seen
                .push(body["content"].as_str().unwrap_or_default().to_string());
        }
        r
    };
    if body["type"] == "TXT" {
        let host = format!("{}.", body["name"].as_str().unwrap());
        reqwest::Client::new()
            .post(format!("{}/set-txt", cf.relay))
            .json(&json!({ "host": host, "value": body["content"] }))
            .send()
            .await
            .unwrap();
    }
    Ok(cf_ok(record))
}

async fn cf_delete(
    State(cf): State<Cf>,
    h: HeaderMap,
    UrlPath((_zone, id)): UrlPath<(String, String)>,
) -> CfResult {
    cf_auth(&h)?;
    let removed = cf.state.lock().records.remove(&id);
    if let Some(r) = &removed
        && r["type"] == "TXT"
    {
        let host = format!("{}.", r["name"].as_str().unwrap());
        reqwest::Client::new()
            .post(format!("{}/clear-txt", cf.relay))
            .json(&json!({ "host": host }))
            .send()
            .await
            .unwrap();
    }
    Ok(cf_ok(json!({ "id": id })))
}

async fn cloudflare_mock(relay: &str) -> Arc<Mutex<CfState>> {
    let cf = Cf {
        state: Arc::new(Mutex::new(CfState::default())),
        relay: relay.to_string(),
    };
    let app = axum::Router::new()
        .route("/client/v4/zones", get(cf_zones))
        .route(
            "/client/v4/zones/{zone}/dns_records",
            get(cf_list).post(cf_create),
        )
        .route(
            "/client/v4/zones/{zone}/dns_records/{id}",
            delete(cf_delete),
        )
        .with_state(cf.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:19081")
        .await
        .unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    cf.state
}

async fn issue(
    acme: &Acme,
    domain: &str,
    method: Method,
    store: &dyn SecretStore,
    publisher: &dyn Publisher,
) -> CertRecord {
    for _ in 0..60 {
        match acme.step(domain, method, store, publisher, 1).await {
            Ok((Progress::Issued, Some(r))) => return r,
            Ok(_) => tokio::time::sleep(Duration::from_millis(1000)).await,
            Err(e) => panic!("{domain}: {e}"),
        }
    }
    panic!("{domain} was not issued in time");
}

/// Needs Podman with ghcr.io/letsencrypt/pebble and pebble-challtestsrv. Run with
/// `cargo test -p celliary-secrets --test real -- --ignored --test-threads 1`.
#[tokio::test]
#[ignore]
async fn acme_http01_and_dns01_against_pebble_and_a_cloudflare_mock() {
    let mut clean = Cleanup::default();
    clean.network();
    clean.container("celliary-secrets-challtest");
    clean.container("celliary-secrets-pebble");
    podman(&[
        "run",
        "-d",
        "--name",
        "celliary-secrets-challtest",
        "--network",
        NETWORK,
        "-p",
        "19055:8055",
        "ghcr.io/letsencrypt/pebble-challtestsrv:latest",
        "-defaultIPv6",
        "",
        "-defaultIPv4",
        "127.0.0.1",
    ])
    .unwrap();
    podman(&[
        "run",
        "-d",
        "--name",
        "celliary-secrets-pebble",
        "--network",
        NETWORK,
        "-p",
        "19140:14000",
        "-e",
        "PEBBLE_VA_NOSLEEP=1",
        "-e",
        "PEBBLE_WFE_NONCEREJECT=0",
        "ghcr.io/letsencrypt/pebble:latest",
        "-config",
        "/test/config/pebble-config.json",
        "-dnsserver",
        "celliary-secrets-challtest:8053",
    ])
    .unwrap();
    let challtest_ip = container_ip("celliary-secrets-challtest");
    let dir = tempfile::tempdir().unwrap();
    podman(&[
        "cp",
        "celliary-secrets-pebble:/test/certs/pebble.minica.pem",
        &dir.path().display().to_string(),
    ])
    .unwrap();
    let root = dir.path().join("pebble.minica.pem");
    let ct = Challtest {
        base: "http://127.0.0.1:19055".into(),
        http: reqwest::Client::new(),
    };
    eventually("challtestsrv answers", 30, || async {
        ct.post(
            "add-a",
            json!({ "host": "shop.example.test.", "addresses": [challtest_ip] }),
        )
        .await
    })
    .await;
    let acme = Acme::new(AcmeSettings {
        directory: "https://127.0.0.1:19140/dir".into(),
        root: Some(root),
        contact: Some("admin@example.test".into()),
    });
    let store = MemorySecretStore::new();
    let http = eventually("Pebble issues over HTTP-01", 20, || async {
        match acme
            .step("shop.example.test", Method::Http, &store, &ct, 1)
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if e.contains("connect") || e.contains("error sending") => Err(e),
            Err(e) => panic!("{e}"),
        }
    });
    http.await;
    let record = issue(&acme, "shop.example.test", Method::Http, &store, &ct).await;
    let info =
        certs::check_pair(&record.chain_pem, &record.key_pem, "shop.example.test", 1).unwrap();
    assert!(info.issuer.contains("Pebble"), "{}", info.issuer);
    assert_eq!(record.source, "acme");
    assert!(
        store
            .read(celliary_secrets::names::ACME_ACCOUNT)
            .await
            .unwrap()
            .is_some()
    );

    let cf = cloudflare_mock("http://127.0.0.1:19055").await;
    let local = Challenges::default();
    let state = CombState::default();
    let publisher = ChallengePublisher {
        node: &NoNode,
        state: &state,
        cells: Default::default(),
        local: &local,
        dns: DnsWay::Provider(Cloudflare::new(
            "http://127.0.0.1:19081/client/v4",
            "test-cf-token",
        )),
    };
    let wild = issue(
        &acme,
        "*.wild.example.test",
        Method::Dns,
        &store,
        &publisher,
    )
    .await;
    let info = certs::check_pair(&wild.chain_pem, &wild.key_pem, "a.wild.example.test", 1).unwrap();
    assert!(info.names.contains(&"*.wild.example.test".to_string()));
    {
        let s = cf.lock();
        assert_eq!(s.txt_seen.len(), 1, "one TXT record was published");
        assert!(
            s.records.values().all(|r| r["type"] != "TXT"),
            "the TXT record was withdrawn"
        );
    }

    let api = Cloudflare::new("http://127.0.0.1:19081/client/v4", "test-cf-token");
    cf.lock().records.insert(
        "keep".into(),
        json!({ "id": "keep", "type": "MX", "name": "shop.example.test", "content": "mail.example.test" }),
    );
    let first = vec![
        Record::new("shop.example.test", "A", "10.0.0.1"),
        Record::new("shop.example.test", "A", "10.0.0.2"),
        Record::new("api.example.test", "AAAA", "fd00::1"),
    ];
    let s = api.sync(&first).await;
    assert!(s.errors.is_empty(), "{:?}", s.errors);
    assert_eq!(s.created.len(), 3);
    let s = api.sync(&first[1..]).await;
    assert_eq!((s.created.len(), s.deleted.len()), (0, 1));
    assert_eq!(s.deleted[0].content, "10.0.0.1");
    assert!(
        cf.lock().records.contains_key("keep"),
        "records of other types stay"
    );
    let bad = Cloudflare::new("http://127.0.0.1:19081/client/v4", "wrong")
        .sync(&first)
        .await;
    assert!(
        bad.errors
            .iter()
            .any(|e| e.contains("Invalid access token")),
        "{:?}",
        bad.errors
    );
}

fn dns_query(server: SocketAddr, name: &str, qtype: u16) -> Vec<(u16, Vec<u8>)> {
    let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.trim_end_matches('.').split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, (qtype >> 8) as u8, qtype as u8, 0, 1]);
    let mut s = std::net::TcpStream::connect_timeout(&server, Duration::from_secs(3)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(&(q.len() as u16).to_be_bytes()).unwrap();
    s.write_all(&q).unwrap();
    let mut len = [0u8; 2];
    s.read_exact(&mut len).unwrap();
    let mut r = vec![0u8; u16::from_be_bytes(len) as usize];
    s.read_exact(&mut r).unwrap();
    assert_eq!(r[3] & 0x0f, 0, "rcode");
    let answers = u16::from_be_bytes([r[6], r[7]]);
    let mut i = 12;
    let skip_name = |r: &[u8], mut i: usize| -> usize {
        loop {
            let l = r[i] as usize;
            if l == 0 {
                return i + 1;
            }
            if l & 0xc0 == 0xc0 {
                return i + 2;
            }
            i += l + 1;
        }
    };
    i = skip_name(&r, i) + 4;
    let mut out = Vec::new();
    for _ in 0..answers {
        i = skip_name(&r, i);
        let t = u16::from_be_bytes([r[i], r[i + 1]]);
        let len = u16::from_be_bytes([r[i + 8], r[i + 9]]) as usize;
        out.push((t, r[i + 10..i + 10 + len].to_vec()));
        i += 10 + len;
    }
    out
}

/// Needs Podman with docker.io/hickorydns/hickory-dns:0.26.4. Run with
/// `cargo test -p celliary-secrets --test real -- --ignored --test-threads 1`.
#[tokio::test]
#[ignore]
async fn hickory_answers_the_generated_zone() {
    let mut clean = Cleanup::default();
    clean.container("celliary-secrets-dns");
    let dir = tempfile::tempdir().unwrap();
    let records = vec![
        Record::new("shop.example.test", "A", "10.0.0.11"),
        Record::new("shop.example.test", "A", "10.0.0.12"),
        Record::new(
            "_acme-challenge.shop.example.test",
            "TXT",
            "dns-01-test-value",
        ),
        Record::new("api.example.test", "AAAA", "fd00::11"),
    ];
    let ns: Vec<IpAddr> = vec!["10.0.0.11".parse().unwrap(), "10.0.0.12".parse().unwrap()];
    let zones = dns::zones(&records, &ns, &[], 42);
    for z in &zones {
        std::fs::write(dir.path().join(dns::zone_file(&z.name)), &z.text).unwrap();
    }
    std::fs::write(
        dir.path().join("named.toml"),
        dns::hickory_toml(&zones, 5353, "/etc/celliary-dns"),
    )
    .unwrap();
    let mount = format!("{}:/etc/celliary-dns:ro", dir.path().display());
    podman(&[
        "run",
        "-d",
        "--name",
        "celliary-secrets-dns",
        "-p",
        "19053:5353",
        "-v",
        &mount,
        "docker.io/hickorydns/hickory-dns:0.26.4",
        "-c",
        "/etc/celliary-dns/named.toml",
    ])
    .unwrap();
    let server: SocketAddr = "127.0.0.1:19053".parse().unwrap();
    let a = eventually("Hickory answers", 30, || async move {
        std::panic::catch_unwind(|| dns_query(server, "shop.example.test", 1))
            .map_err(|_| "no answer yet".to_string())
    })
    .await;
    let mut ips: Vec<String> = a
        .iter()
        .filter(|(t, _)| *t == 1)
        .map(|(_, d)| format!("{}.{}.{}.{}", d[0], d[1], d[2], d[3]))
        .collect();
    ips.sort();
    assert_eq!(ips, ["10.0.0.11", "10.0.0.12"]);
    let txt = dns_query(server, "_acme-challenge.shop.example.test", 16);
    assert_eq!(&txt[0].1[1..], b"dns-01-test-value");
    let aaaa = dns_query(server, "api.example.test", 28);
    assert_eq!(
        aaaa[0].1,
        "fd00::11".parse::<std::net::Ipv6Addr>().unwrap().octets()
    );
    let soa = dns_query(server, "example.test", 6);
    let rdata = &soa[0].1;
    let serial_at = rdata.len() - 20;
    assert_eq!(
        u32::from_be_bytes(rdata[serial_at..serial_at + 4].try_into().unwrap()),
        42
    );
    let ns = dns_query(server, "example.test", 2);
    assert_eq!(ns.len(), 2);
}

fn put_file(volume: &str, name: &str, content: &str) {
    let mount = format!("{volume}:/d");
    let script = format!("cat > /d/.tmp-{name} && mv /d/.tmp-{name} /d/{name}");
    podman_stdin(
        &[
            "run",
            "--rm",
            "-i",
            "-v",
            &mount,
            "docker.io/library/debian:trixie",
            "sh",
            "-c",
            &script,
        ],
        content,
    )
    .unwrap();
}

async fn served_fingerprint(path: &str) -> Result<(u16, String, String), String> {
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .tls_info(true)
        .resolve("shop.example.test", "127.0.0.1:19443".parse().unwrap())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let r = client
        .get(format!("https://shop.example.test:19443{path}"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let der = r
        .extensions()
        .get::<reqwest::tls::TlsInfo>()
        .and_then(|t| t.peer_certificate())
        .ok_or("no peer certificate")?
        .to_vec();
    let status = r.status().as_u16();
    let body = r.text().await.unwrap_or_default();
    Ok((status, certs::fingerprint(&der), body))
}

/// Needs Podman with docker.io/envoyproxy/envoy:distroless-v1.39.6 and docker.io/library/debian:trixie. Run with
/// `cargo test -p celliary-secrets --test real -- --ignored --test-threads 1`.
#[tokio::test]
#[ignore]
async fn envoy_edge_serves_tls_from_our_files_and_swaps_certificates() {
    let mut clean = Cleanup::default();
    clean.container("celliary-secrets-edge");
    clean.volume("celliary-secrets-edge-files");
    podman(&["volume", "create", "celliary-secrets-edge-files"]).unwrap();
    let admin: SocketAddr = "127.0.0.1:9902".parse().unwrap();
    let site = "site-shop.example.test";
    let edge = Edge {
        http: "0.0.0.0:8080".parse().unwrap(),
        https: "0.0.0.0:8443".parse().unwrap(),
        acme: admin,
        dir: "/etc/celliary-edge".into(),
        sites: vec![EdgeSite {
            name: site.into(),
            domains: vec!["shop.example.test".into()],
            upstreams: vec![admin],
            tls: true,
        }],
    };
    let first = certs::issue_tls("shop", &["shop.example.test".into()], 30).unwrap();
    let vol = "celliary-secrets-edge-files";
    put_file(
        vol,
        &celliary_net::sds_file(site),
        &celliary_net::sds_json(site, &first.cert_pem, &first.key_pem),
    );
    put_file(
        vol,
        celliary_net::CDS_FILE,
        &celliary_net::edge_cds_json(&edge).unwrap(),
    );
    put_file(
        vol,
        celliary_net::LDS_FILE,
        &celliary_net::edge_lds_json(&edge).unwrap(),
    );
    put_file(
        vol,
        celliary_net::BOOTSTRAP_FILE,
        &celliary_net::bootstrap_json("edge-test", "celliary-edge", "/etc/celliary-edge", admin),
    );
    podman(&[
        "run",
        "-d",
        "--name",
        "celliary-secrets-edge",
        "-p",
        "19080:8080",
        "-p",
        "19443:8443",
        "-v",
        "celliary-secrets-edge-files:/etc/celliary-edge:ro",
        "docker.io/envoyproxy/envoy:distroless-v1.39.6",
        "-c",
        "/etc/celliary-edge/envoy.json",
        "--log-level",
        "warn",
    ])
    .unwrap();
    let want = certs::inspect_chain(&first.cert_pem).unwrap().fingerprint;
    let (status, fp, body) =
        eventually("Envoy serves HTTPS", 30, || served_fingerprint("/ready")).await;
    assert_eq!((status, fp.clone()), (200, want), "{body}");
    assert_eq!(body.trim(), "LIVE");

    let plain = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .resolve("shop.example.test", "127.0.0.1:19080".parse().unwrap())
        .build()
        .unwrap();
    let r = plain
        .get("http://shop.example.test:19080/ready")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 301);
    assert!(
        r.headers()["location"]
            .to_str()
            .unwrap()
            .starts_with("https://shop.example.test")
    );
    let r = plain
        .get("http://shop.example.test:19080/.well-known/acme-challenge/token-1")
        .send()
        .await
        .unwrap();
    assert_ne!(r.status(), 301, "challenges are not redirected");
    assert!(
        r.text().await.unwrap().contains("invalid path"),
        "the challenge reached the acme cluster"
    );
    let other = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .resolve("other.example.test", "127.0.0.1:19080".parse().unwrap())
        .build()
        .unwrap();
    let r = other
        .get("http://other.example.test:19080/")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);

    let second = certs::issue_tls("shop", &["shop.example.test".into()], 30).unwrap();
    let want2 = certs::inspect_chain(&second.cert_pem).unwrap().fingerprint;
    put_file(
        vol,
        &celliary_net::sds_file(site),
        &celliary_net::sds_json(site, &second.cert_pem, &second.key_pem),
    );
    let (_, fp2, _) = eventually("Envoy swaps the certificate", 30, || async {
        let got = served_fingerprint("/ready").await?;
        if got.1 == want2 {
            Ok(got)
        } else {
            Err("old certificate still served".into())
        }
    })
    .await;
    assert_ne!(fp, fp2);
}
