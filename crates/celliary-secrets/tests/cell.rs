mod common;

use async_trait::async_trait;
use celliary_core::fixture::Fixture;
use celliary_core::*;
use celliary_duty::{Duty, NodeHandle};
use celliary_secrets::bao::{Bao, InitResult, KvEntry, Rekeyed, SealStatus};
use celliary_secrets::names::{app_path, cert_path, placement_of};
use celliary_secrets::{Config, SecretsDuty, certs, seal, vault};
use common::{Net, read, round, rounds};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Default)]
struct ClusterData {
    keys: Vec<String>,
    root: String,
    tokens: BTreeSet<String>,
    kv: BTreeMap<String, KvEntry>,
    pending: Option<(String, Vec<String>)>,
    peers: BTreeSet<String>,
    rekeys: u32,
}

#[derive(Default)]
struct Member {
    member: bool,
    sealed: bool,
    submitted: BTreeSet<String>,
    joins: u32,
}

struct ClusterBao {
    id: String,
    cluster: Arc<Mutex<Option<ClusterData>>>,
    me: Mutex<Member>,
}

impl ClusterBao {
    fn new(id: &ServerId, cluster: Arc<Mutex<Option<ClusterData>>>) -> Self {
        Self {
            id: id.to_string(),
            cluster,
            me: Mutex::new(Member {
                sealed: true,
                ..Member::default()
            }),
        }
    }

    fn restart(&self) {
        let mut m = self.me.lock();
        m.sealed = true;
        m.submitted.clear();
    }

    fn check(&self, token: &str) -> Result<(), String> {
        let m = self.me.lock();
        if !m.member || m.sealed {
            return Err("sealed".into());
        }
        let c = self.cluster.lock();
        let c = c.as_ref().ok_or("no cluster")?;
        if c.root == token || c.tokens.contains(token) {
            Ok(())
        } else {
            Err("permission denied".into())
        }
    }
}

fn random(prefix: &str) -> String {
    format!("{prefix}{}", celliary_secrets::names::random_secret())
}

#[async_trait]
impl Bao for ClusterBao {
    async fn status(&self) -> Result<SealStatus, String> {
        let m = self.me.lock();
        Ok(SealStatus {
            initialized: m.member,
            sealed: m.sealed,
            t: 2,
            n: 3,
            progress: m.submitted.len() as u32,
        })
    }

    async fn init(&self, shares: u8, threshold: u8) -> Result<InitResult, String> {
        let mut c = self.cluster.lock();
        if c.is_some() {
            return Err("already initialized".into());
        }
        assert_eq!((shares, threshold), (3, 2));
        let data = ClusterData {
            keys: (0..shares).map(|_| random("k")).collect(),
            root: random("s."),
            peers: BTreeSet::from([self.id.clone()]),
            ..ClusterData::default()
        };
        let out = InitResult {
            keys: data.keys.clone(),
            root_token: data.root.clone(),
        };
        *c = Some(data);
        let mut m = self.me.lock();
        m.member = true;
        m.sealed = true;
        Ok(out)
    }

    async fn unseal(&self, key: &str) -> Result<SealStatus, String> {
        let valid = self
            .cluster
            .lock()
            .as_ref()
            .is_some_and(|c| c.keys.iter().any(|k| k == key));
        if !valid {
            return Err("invalid key".into());
        }
        {
            let mut m = self.me.lock();
            if !m.member {
                return Err("not initialized".into());
            }
            m.submitted.insert(key.to_string());
            if m.submitted.len() >= 2 {
                m.sealed = false;
                m.submitted.clear();
            }
        }
        self.status().await
    }

    async fn unseal_reset(&self) -> Result<(), String> {
        self.me.lock().submitted.clear();
        Ok(())
    }

    async fn join(&self, _leader: &str, ca: &str) -> Result<bool, String> {
        if !ca.contains("BEGIN CERTIFICATE") {
            return Err("bad CA".into());
        }
        match self.cluster.lock().as_mut() {
            None => return Ok(false),
            Some(c) => {
                c.peers.insert(self.id.clone());
            }
        }
        let mut m = self.me.lock();
        m.member = true;
        m.sealed = true;
        m.joins += 1;
        Ok(true)
    }

    async fn setup(&self, root: &str) -> Result<(), String> {
        self.check(root)
    }

    async fn create_token(&self, root: &str) -> Result<String, String> {
        self.check(root)?;
        let t = random("s.");
        self.cluster
            .lock()
            .as_mut()
            .unwrap()
            .tokens
            .insert(t.clone());
        Ok(t)
    }

    async fn renew(&self, token: &str) -> Result<(), String> {
        self.check(token)
    }

    async fn revoke_self(&self, token: &str) -> Result<(), String> {
        self.cluster.lock().as_mut().unwrap().tokens.remove(token);
        Ok(())
    }

    async fn kv_read(&self, token: &str, path: &str) -> Result<Option<KvEntry>, String> {
        self.check(token)?;
        Ok(self.cluster.lock().as_ref().unwrap().kv.get(path).cloned())
    }

    async fn kv_write(
        &self,
        token: &str,
        path: &str,
        data: &BTreeMap<String, String>,
    ) -> Result<u64, String> {
        self.check(token)?;
        let mut c = self.cluster.lock();
        let kv = &mut c.as_mut().unwrap().kv;
        let version = kv.get(path).map(|e| e.version + 1).unwrap_or(1);
        kv.insert(
            path.to_string(),
            KvEntry {
                version,
                data: data.clone(),
            },
        );
        Ok(version)
    }

    async fn kv_delete(&self, token: &str, path: &str) -> Result<(), String> {
        self.check(token)?;
        self.cluster.lock().as_mut().unwrap().kv.remove(path);
        Ok(())
    }

    async fn kv_list(&self, token: &str, dir: &str) -> Result<Vec<String>, String> {
        self.check(token)?;
        let dir = dir.trim_matches('/');
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut out = BTreeSet::new();
        for k in self.cluster.lock().as_ref().unwrap().kv.keys() {
            if let Some(rest) = k.strip_prefix(&prefix) {
                match rest.split_once('/') {
                    Some((d, _)) => out.insert(format!("{d}/")),
                    None => out.insert(rest.to_string()),
                };
            }
        }
        Ok(out.into_iter().collect())
    }

    async fn rekey(&self, shares: u8, threshold: u8, keys: &[String]) -> Result<Rekeyed, String> {
        let mut c = self.cluster.lock();
        let c = c.as_mut().ok_or("no cluster")?;
        assert_eq!(threshold, 2);
        let good = keys.iter().filter(|k| c.keys.contains(k)).count();
        if good < 2 {
            return Err("invalid unseal shares".into());
        }
        let fresh: Vec<String> = (0..shares).map(|_| random("k")).collect();
        let nonce = random("n");
        c.pending = Some((nonce.clone(), fresh.clone()));
        Ok(Rekeyed {
            keys: fresh,
            verify_nonce: nonce,
        })
    }

    async fn rekey_verify(&self, nonce: &str, keys: &[String]) -> Result<(), String> {
        let mut c = self.cluster.lock();
        let c = c.as_mut().ok_or("no cluster")?;
        let Some((want, fresh)) = c.pending.clone() else {
            return Err("no rekey".into());
        };
        if want != nonce || keys.iter().filter(|k| fresh.contains(k)).count() < 2 {
            return Err("not confirmed".into());
        }
        c.keys = fresh;
        c.pending = None;
        c.rekeys += 1;
        Ok(())
    }

    async fn rekey_cancel(&self) -> Result<(), String> {
        if let Some(c) = self.cluster.lock().as_mut() {
            c.pending = None;
        }
        Ok(())
    }

    async fn raft_peers(&self, token: &str) -> Result<Vec<String>, String> {
        self.check(token)?;
        Ok(self
            .cluster
            .lock()
            .as_ref()
            .unwrap()
            .peers
            .iter()
            .cloned()
            .collect())
    }

    async fn raft_remove(&self, token: &str, peer: &str) -> Result<(), String> {
        self.check(token)?;
        self.cluster.lock().as_mut().unwrap().peers.remove(peer);
        Ok(())
    }
}

fn shop(cells: &str) -> String {
    format!(
        "[app]\nname = \"shop\"\ncells = [{cells}]\n\n[component.web]\nimage = \"r.example/shop@sha256:01\"\nports = {{ http = 8080 }}\npublic = {{ domain = \"shop.example.org\", port = \"http\" }}\n\n[component.worker]\nimage = \"r.example/w@sha256:01\"\nsecrets = [\"smtp\"]\n\n[secret.smtp]\n\n[secret.session]\nshared = true\n"
    )
}

type Built = (
    Arc<Net>,
    Vec<ServerId>,
    Vec<ServerId>,
    BTreeMap<ServerId, Arc<ClusterBao>>,
);

fn build() -> Built {
    let mut f = Fixture::new("acme");
    let mad = f.standard_cell("madrid", "eu", "Madrid", 40.0, -3.0);
    let fra = f.standard_cell("frankfurt", "eu", "Frankfurt", 50.0, 8.0);
    let owner = Author::Admin(AdminId::new("owner").unwrap());
    f.write(
        &mad[0],
        owner.clone(),
        Action::LevelCreate {
            level: LevelId::new("prod").unwrap(),
            name: "Production".into(),
            kind: LevelKind::Production,
            priority: 10,
            servers: None,
            domain_prefix: None,
            resource_share: 100,
        },
    );
    f.write(
        &mad[0],
        owner,
        Action::AppDeploy {
            level: LevelId::new("prod").unwrap(),
            app: AppId::new("shop").unwrap(),
            manifest: shop("\"madrid\""),
            version: "1".into(),
        },
    );
    let net = Net::new(f);
    let state = net.state();
    let clusters: BTreeMap<CellId, Arc<Mutex<Option<ClusterData>>>> = state
        .cells
        .keys()
        .map(|c| (c.clone(), Arc::new(Mutex::new(None))))
        .collect();
    let mut baos = BTreeMap::new();
    for (id, info) in &state.servers {
        let duty = if info.has(Role::Voter) {
            let b = Arc::new(ClusterBao::new(id, clusters[&info.cell].clone()));
            baos.insert(id.clone(), b.clone());
            SecretsDuty::with_bao(Config::default(), b)
        } else {
            SecretsDuty::new(Config::default())
        };
        net.add(id, duty.inline());
    }
    (net, mad, fra, baos)
}

#[tokio::test]
async fn voters_initialise_join_unseal_and_serve_the_store() {
    let (net, mad, fra, baos) = build();
    rounds(&net, 4).await;
    let state = net.state();
    for cell in ["madrid", "frankfurt"] {
        let record = &state.vaults[&CellId::new(cell).unwrap()];
        assert_eq!(record.sealed.len(), 3, "{cell}");
        assert_eq!(record.by.as_str(), format!("{cell}-a-1"));
    }
    let record = &state.vaults[&CellId::new("madrid").unwrap()];
    let held = vault::open_held(
        &state,
        &net.node(&mad[0]).key,
        &CellId::new("madrid").unwrap(),
        &mad[0],
    )
    .unwrap()
    .unwrap();
    assert_eq!(held.shares.len(), 1);
    let journal = serde_json::to_string(&state.vaults).unwrap();
    assert!(!journal.contains(&held.shares[0]) && !journal.contains(&held.root_token));
    assert!(
        seal::open_with(
            &net.node(&mad[2]).key,
            &vault::held_context(&CellId::new("madrid").unwrap(), &mad[0]),
            &record.sealed[&mad[0]]
        )
        .is_err()
    );
    for v in [&mad[2], &mad[4]] {
        assert_eq!(baos[v].me.lock().joins, 1, "{v} joined once");
    }
    for v in [&mad[0], &mad[2], &mad[4], &fra[0]] {
        let bao = baos[v].clone();
        assert!(!bao.status().await.unwrap().sealed, "{v} is unsealed");
        assert!(
            net.node(v)
                .runner
                .units
                .lock()
                .contains_key(vault::OPENBAO_UNIT)
        );
        let tls = net
            .node(v)
            .dir
            .path()
            .join("secrets/openbao/config/tls/cert.pem");
        let info = certs::inspect_chain(&std::fs::read_to_string(tls).unwrap()).unwrap();
        assert!(info.names.contains(&state.servers[v].address));
    }
    let store = net.node(&mad[1]).duty.secret_store().unwrap();
    store
        .write(
            "net/ziti/admin",
            &BTreeMap::from([("password".to_string(), "p".to_string())]),
        )
        .await
        .unwrap();
    assert_eq!(
        read(&net, &mad[4], "net/ziti/admin").await.unwrap()["password"],
        "p"
    );
    let other_cell = net.node(&fra[1]).duty.secret_store().unwrap();
    assert_eq!(other_cell.read("net/ziti/admin").await.unwrap(), None);

    baos[&mad[0]].restart();
    net.cut.lock().extend([mad[2].clone(), mad[4].clone()]);
    let errors = round(&net, Some(std::slice::from_ref(&mad[0]))).await;
    assert!(
        errors[&mad[0]].iter().any(|e| e.contains("unseal shares")),
        "{errors:?}"
    );
    assert!(baos[&mad[0]].status().await.unwrap().sealed);
    net.cut.lock().clear();
    round(&net, Some(std::slice::from_ref(&mad[0]))).await;
    assert!(!baos[&mad[0]].status().await.unwrap().sealed);
}

#[tokio::test]
async fn shares_follow_the_voters_and_removed_voters_leave_the_raft_cluster() {
    let (net, mad, _fra, baos) = build();
    rounds(&net, 4).await;
    let cell = CellId::new("madrid").unwrap();
    let cluster = baos[&mad[0]].cluster.clone();
    let before = net.state().vaults[&cell].sealed.clone();
    assert_eq!(cluster.lock().as_ref().unwrap().rekeys, 0);

    let new = net
        .f
        .lock()
        .add_server("madrid-a-3", "madrid", "madrid-a", &[Role::Voter]);
    let bao = Arc::new(ClusterBao::new(&new, cluster.clone()));
    net.add(
        &new,
        SecretsDuty::with_bao(Config::default(), bao.clone()).inline(),
    );
    rounds(&net, 4).await;
    let state = net.state();
    let holders: Vec<&ServerId> = state.vaults[&cell].sealed.keys().collect();
    assert_eq!(holders, [&mad[0], &new, &mad[2], &mad[4]]);
    assert_eq!(cluster.lock().as_ref().unwrap().rekeys, 1);
    assert!(!bao.status().await.unwrap().sealed);
    let held = vault::open_held(&state, &net.node(&new).key, &cell, &new)
        .unwrap()
        .unwrap();
    assert_eq!(held.shares.len(), 1);
    assert!(
        cluster
            .lock()
            .as_ref()
            .unwrap()
            .keys
            .contains(&held.shares[0])
    );
    assert_eq!(state.vaults[&cell].by, mad[0]);

    let gone = mad[4].clone();
    let old = vault::open_held(&state, &net.node(&gone).key, &cell, &gone)
        .unwrap()
        .unwrap();
    net.f.lock().root_write(Action::ServerRemove {
        server: gone.clone(),
    });
    rounds(&net, 4).await;
    let state = net.state();
    let holders: Vec<&ServerId> = state.vaults[&cell].sealed.keys().collect();
    assert_eq!(holders, [&mad[0], &new, &mad[2]]);
    {
        let guard = cluster.lock();
        let c = guard.as_ref().unwrap();
        assert_eq!(c.rekeys, 2);
        assert!(
            !c.keys.contains(&old.shares[0]),
            "the removed voter's share is void"
        );
        assert!(!c.peers.contains(gone.as_str()), "{:?}", c.peers);
        assert!(c.peers.contains(new.as_str()));
    }
    assert_ne!(before, state.vaults[&cell].sealed);
    assert!(
        !net.node(&mad[0])
            .dir
            .path()
            .join("secrets/vault-rekey.json")
            .exists(),
        "the dealer forgets the new shares once the journal has them"
    );

    for v in [&mad[0], &new, &mad[2]] {
        if *v == new {
            bao.restart();
        } else {
            baos[v].restart();
        }
    }
    rounds(&net, 2).await;
    assert!(!bao.status().await.unwrap().sealed);
    for v in [&mad[0], &mad[2]] {
        assert!(
            !baos[v].status().await.unwrap().sealed,
            "{v} unseals itself"
        );
    }
}

#[tokio::test]
async fn application_secrets_are_generated_replicated_and_handed_to_podman() {
    let (net, mad, fra, _baos) = build();
    rounds(&net, 5).await;
    let smtp = app_path(
        &LevelId::new("prod").unwrap(),
        Some(&AppId::new("shop").unwrap()),
        "smtp",
    );
    let session = app_path(
        &LevelId::new("prod").unwrap(),
        Some(&AppId::new("shop").unwrap()),
        "session",
    );
    let m_smtp = read(&net, &mad[0], &smtp)
        .await
        .expect("smtp generated in madrid");
    assert_eq!(m_smtp["source"], "generated");
    assert_eq!(m_smtp["value"].len(), 43);
    assert!(
        read(&net, &fra[0], &smtp).await.is_none(),
        "smtp is not shared"
    );
    let m_session = read(&net, &mad[0], &session).await.unwrap();
    let f_session = read(&net, &fra[0], &session).await.unwrap();
    assert_eq!(
        m_session["value"], f_session["value"],
        "shared secrets are the same in every cell"
    );

    let state = net.state();
    let placement = placement_of(&state);
    let worker = placement
        .assignments
        .iter()
        .find(|a| a.component == "worker")
        .unwrap()
        .server
        .clone();
    let podman = net.node(&worker).runner.podman.lock().clone();
    assert_eq!(
        podman.get("celliary-prod-shop-smtp"),
        Some(&m_smtp["value"])
    );
    for f in net.node(&worker).runner.staged_left.lock().iter() {
        assert!(!f.exists(), "{} was not removed", f.display());
    }

    let node = net.node(&mad[0]);
    let set = node
        .duty
        .local(
            node.as_ref(),
            "set",
            json!({ "level": "prod", "app": "shop", "name": "smtp", "value": "test-admin-value" }),
        )
        .await
        .unwrap();
    assert_eq!(set["version"], 2);
    assert_eq!(set["cells"]["written"], json!(["madrid"]));
    net.f.lock().write(
        &mad[0],
        Author::Admin(AdminId::new("owner").unwrap()),
        Action::SecretSet {
            level: LevelId::new("prod").unwrap(),
            app: Some(AppId::new("shop").unwrap()),
            name: "smtp".into(),
            version: 2,
        },
    );
    net.f.lock().clock_ms += 120_000;
    rounds(&net, 2).await;
    assert_eq!(
        read(&net, &mad[2], &smtp).await.unwrap()["value"],
        "test-admin-value"
    );
    assert_eq!(
        net.node(&worker).runner.podman.lock()["celliary-prod-shop-smtp"],
        "test-admin-value"
    );
    let listed = node
        .duty
        .local(node.as_ref(), "secrets", json!({}))
        .await
        .unwrap();
    assert!(!listed.to_string().contains("test-admin-value"));
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "smtp" && s["source"] == "admin")
    );

    let before = read(&net, &mad[0], &session).await.unwrap()["value"].clone();
    net.f.lock().write(
        &mad[0],
        Author::Controller(CellId::new("madrid").unwrap()),
        Action::SecretsRotate {
            scope: Scope::Comb,
            reason: "scheduled: passwords".into(),
        },
    );
    net.f.lock().clock_ms += 120_000;
    rounds(&net, 3).await;
    let after = read(&net, &mad[0], &session).await.unwrap()["value"].clone();
    assert_ne!(before, after, "generated secrets rotate");
    assert_eq!(read(&net, &fra[0], &session).await.unwrap()["value"], after);
    assert_eq!(
        read(&net, &mad[0], &smtp).await.unwrap()["value"],
        "test-admin-value",
        "admin values stay"
    );

    let removed = node
        .duty
        .local(
            node.as_ref(),
            "delete",
            json!({ "level": "prod", "app": "shop", "name": "smtp" }),
        )
        .await
        .unwrap();
    assert!(removed["written"].as_array().unwrap().len() == 2);
}

#[tokio::test]
async fn uploaded_certificates_reach_the_edge_and_challenges_are_answered() {
    let (net, mad, _fra, _baos) = build();
    rounds(&net, 4).await;
    let tls = certs::issue_tls("shop", &["shop.example.org".into()], 90).unwrap();
    let node = net.node(&mad[0]);
    let up = node
        .duty
        .local(
            node.as_ref(),
            "cert_upload",
            json!({ "domain": "shop.example.org", "chain_pem": tls.cert_pem, "key_pem": tls.key_pem }),
        )
        .await
        .unwrap();
    assert_eq!(up["secret_ref"], cert_path("shop.example.org"));
    assert!(!up.to_string().contains("PRIVATE KEY"));
    let other = certs::issue_tls("x", &["other.org".into()], 90).unwrap();
    assert!(node
        .duty
        .local(node.as_ref(), "cert_upload", json!({ "domain": "shop.example.org", "chain_pem": other.cert_pem, "key_pem": other.key_pem }))
        .await
        .is_err());
    net.f.lock().write(
        &mad[0],
        Author::Admin(AdminId::new("owner").unwrap()),
        Action::CertSet {
            domain: "shop.example.org".into(),
            mode: CertMode::Uploaded {
                secret_ref: cert_path("shop.example.org"),
            },
        },
    );
    rounds(&net, 2).await;
    let state = net.state();
    let status = &state.cert_status["shop.example.org"];
    assert_eq!(
        status.fingerprint,
        certs::inspect_chain(&tls.cert_pem).unwrap().fingerprint
    );
    let edge_dir = net.node(&mad[2]).dir.path().join("secrets/edge");
    let sds = std::fs::read_to_string(edge_dir.join("site-shop.example.org.sds.json")).unwrap();
    assert!(sds.contains("BEGIN CERTIFICATE"));
    assert!(
        std::fs::read_to_string(edge_dir.join("lds.json"))
            .unwrap()
            .contains("celliary-edge-https")
    );
    assert!(
        net.node(&mad[2])
            .runner
            .units
            .lock()
            .contains_key("celliary-secrets-edge")
    );

    let challenge = json!({ "op": "put", "domain": "shop.example.org", "challenge": { "kind": "http", "token": "tok-1", "key_auth": "tok-1.thumb" } });
    let entry = net.node(&mad[2]);
    let from = state.servers[&mad[0]].clone();
    entry
        .duty
        .handle(
            entry.as_ref(),
            &from,
            "challenge",
            challenge.to_string().as_bytes(),
        )
        .await
        .unwrap();
    let worker = state.servers[&mad[1]].clone();
    assert!(
        entry
            .duty
            .handle(
                entry.as_ref(),
                &worker,
                "challenge",
                challenge.to_string().as_bytes()
            )
            .await
            .is_err()
    );
    let router = entry
        .duty
        .routes(entry.clone() as Arc<dyn NodeHandle>)
        .unwrap();
    use tower::ServiceExt;
    let resp = router
        .clone()
        .oneshot(
            axum::http::Request::get("/.well-known/acme-challenge/tok-1")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    assert_eq!(&body[..], b"tok-1.thumb");
    let resp = router
        .oneshot(
            axum::http::Request::get("/.well-known/acme-challenge/nope")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn workers_cannot_read_what_does_not_run_on_them_and_other_cells_only_replicate() {
    let (net, mad, fra, _baos) = build();
    rounds(&net, 5).await;
    let state = net.state();
    let placement = placement_of(&state);
    let placed: BTreeSet<ServerId> = placement
        .assignments
        .iter()
        .filter(|a| a.app.as_str() == "shop")
        .map(|a| a.server.clone())
        .collect();
    let idle = state
        .servers
        .values()
        .find(|s| s.cell.as_str() == "madrid" && !s.has(Role::Voter) && !placed.contains(&s.id))
        .map(|s| s.id.clone());
    let smtp = app_path(
        &LevelId::new("prod").unwrap(),
        Some(&AppId::new("shop").unwrap()),
        "smtp",
    );
    if let Some(idle) = idle {
        let err = net
            .node(&idle)
            .duty
            .secret_store()
            .unwrap()
            .read(&smtp)
            .await
            .unwrap_err();
        assert!(err.contains("not placed"), "{err}");
    }
    let foreign = net.node(&fra[0]);
    let req = json!({ "op": "read", "path": "net/ziti/admin" });
    let target = net.node(&mad[0]);
    let from = state.servers[&fra[0]].clone();
    assert!(
        target
            .duty
            .handle(target.as_ref(), &from, "store", req.to_string().as_bytes())
            .await
            .is_err()
    );
    let _ = foreign;
    let req = json!({ "op": "read", "path": smtp });
    let reply = target
        .duty
        .handle(target.as_ref(), &from, "store", req.to_string().as_bytes())
        .await
        .unwrap();
    let body = seal::verify_reply(&state, &mad[0], "store", &reply).unwrap();
    let text = String::from_utf8(body).unwrap();
    let generated = read(&net, &mad[0], &smtp).await.unwrap()["value"].clone();
    assert!(!text.contains(&generated), "replies are sealed");
    let _: Value = serde_json::from_str(&text).unwrap();
}
