use crate::Config;
use crate::acme::{Acme, AcmeSettings, Progress};
use crate::apps::{self, SecretRef};
use crate::bao::{Bao, HttpBao, SimBao};
use crate::certs::{self, CertRecord};
use crate::dns::{self, Cloudflare, Record};
use crate::edge;
use crate::issue::{self, ChallengeCall, ChallengePublisher, Challenges, DnsWay};
use crate::names::*;
use crate::rotate::{self, Kind};
use crate::seal;
use crate::store::{
    DUTY, KvStore, RemoteStore, STORE_CALL, SharedHandle, StoreReply, StoreRequest, SwitchStore,
    may_use, shared_memory, store_context,
};
use crate::vault::{self, CA_CALL, OPENBAO_UNIT, SHARE_CALL, STATUS_CALL, TOKEN_CALL, Vault};
use async_trait::async_trait;
use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::get;
use celliary_cell::Placement;
use celliary_core::action::Draft;
use celliary_core::*;
use celliary_duty::{
    AppSlot, Duty, DutyCtx, DutyError, DutyOutcome, NodeHandle, SecretStore, UnitSpec,
    reconcile_units, system_labels,
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

const HEAL_EVERY_MS: u64 = 60_000;
const HEAL_RETRY_MS: u64 = 10_000;
const PODMAN_EVERY_MS: u64 = 30_000;
const REPLICATE_EVERY_MS: u64 = 600_000;
const DNS_EVERY_MS: u64 = 300_000;
const EDGE_CERTS_EVERY_MS: u64 = 600_000;
const TLS_STAGGER_MS: u64 = 120_000;

#[derive(Clone)]
pub struct Snapshot {
    pub state: CombState,
    pub server: ServerId,
    pub cell: CellId,
    pub placement: Placement,
    pub reports: BTreeMap<ServerId, ServerReport>,
    pub unreachable: Vec<(CellId, Option<u64>)>,
    pub controller: bool,
    pub now_ms: u64,
}

impl Snapshot {
    pub fn of(ctx: &DutyCtx<'_>) -> Self {
        Self {
            state: ctx.state.clone(),
            server: ctx.server.clone(),
            cell: ctx.cell.clone(),
            placement: ctx.placement.clone(),
            reports: ctx.reports.clone(),
            unreachable: ctx.unreachable.to_vec(),
            controller: ctx.controller,
            now_ms: ctx.now_ms,
        }
    }

    fn comb_issuer(&self) -> bool {
        self.controller
            && first_reachable(self.state.cells.keys().cloned(), &self.unreachable).as_ref()
                == Some(&self.cell)
    }
}

#[derive(Default)]
struct Mem {
    init_loaded: bool,
    heal_at: u64,
    heal_rotation: u64,
    heal_failed: bool,
    podman: BTreeMap<String, String>,
    podman_at: u64,
    replicate_at: u64,
    dns_at: u64,
    dns_plan: Vec<Record>,
    dns_detail: String,
    dns_healthy: bool,
    own_hash: String,
    own_serial: u32,
    edge_certs: BTreeMap<String, CertRecord>,
    edge_certs_at: u64,
    units: BTreeMap<String, UnitSpec>,
    unreachable: Vec<(CellId, Option<u64>)>,
    vault_detail: String,
    vault_healthy: bool,
    last_errors: Vec<String>,
    last_services: Vec<ServiceReport>,
}

pub struct Inner {
    cfg: Config,
    switch: Arc<SwitchStore>,
    handle: SharedHandle,
    remote: Arc<RemoteStore>,
    vault: OnceLock<Arc<Vault>>,
    kv: OnceLock<Arc<KvStore>>,
    acme: Acme,
    challenges: Arc<Challenges>,
    applied: Mutex<BTreeMap<String, String>>,
    mem: Mutex<Mem>,
    running: AtomicBool,
    inline: AtomicBool,
}

pub struct SecretsDuty {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Cycle {
    errors: Vec<String>,
    drafts: Vec<Draft>,
    controller_drafts: Vec<Draft>,
    services: Vec<ServiceReport>,
}

fn service(name: &str, healthy: bool, role: &str, detail: impl Into<String>) -> ServiceReport {
    ServiceReport {
        name: name.into(),
        kind: DUTY.into(),
        healthy,
        role: role.into(),
        detail: detail.into(),
    }
}

fn active_alert(state: &CombState, key: &str) -> Option<ObjectId> {
    state
        .alerts
        .values()
        .find(|a| a.key == key && a.resolved.is_none())
        .map(|a| a.id.clone())
}

fn raise(
    state: &CombState,
    cell: &CellId,
    key: &str,
    severity: Severity,
    text: &str,
) -> Option<Draft> {
    active_alert(state, key).is_none().then(|| {
        Draft::new(Action::AlertRaise {
            alert: ObjectId::generate("alert"),
            cell: Some(cell.clone()),
            severity,
            key: key.to_string(),
            text: text.to_string(),
            server: None,
        })
    })
}

fn resolve(state: &CombState, key: &str) -> Option<Draft> {
    active_alert(state, key).map(|alert| Draft::new(Action::AlertResolve { alert }))
}

fn stamp(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex()[..16].to_string()
}

fn write_if_changed(dir: &Path, name: &str, content: &str) -> Result<bool, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if std::fs::read_to_string(dir.join(name)).ok().as_deref() == Some(content) {
        return Ok(false);
    }
    celliary_net::write_atomic(dir, name, content).map_err(|e| format!("{name}: {e}"))?;
    Ok(true)
}

fn bad(e: impl std::fmt::Display) -> DutyError {
    DutyError::BadRequest(e.to_string())
}

fn map_stamp(m: &BTreeMap<String, String>) -> u64 {
    ["issued_ms", "set_ms", "rotated_ms"]
        .iter()
        .find_map(|k| m.get(*k).and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

impl Inner {
    fn new(cfg: Config) -> Self {
        let handle: SharedHandle = Arc::new(OnceLock::new());
        let acme = Acme::new(AcmeSettings {
            directory: cfg.acme_directory.clone(),
            root: cfg.acme_root.clone(),
            contact: cfg.acme_contact.clone(),
        });
        Self {
            switch: Arc::new(SwitchStore::new()),
            remote: Arc::new(RemoteStore::new(handle.clone())),
            handle,
            vault: OnceLock::new(),
            kv: OnceLock::new(),
            acme,
            challenges: Arc::new(Challenges::default()),
            applied: Mutex::new(BTreeMap::new()),
            mem: Mutex::new(Mem::default()),
            running: AtomicBool::new(false),
            inline: AtomicBool::new(false),
            cfg,
        }
    }

    fn vault(&self, simulated: bool) -> Arc<Vault> {
        self.vault
            .get_or_init(|| {
                let bao: Arc<dyn Bao> = if simulated {
                    Arc::new(SimBao::new())
                } else {
                    Arc::new(HttpBao::new(format!(
                        "http://127.0.0.1:{}",
                        self.cfg.openbao.local
                    )))
                };
                Arc::new(Vault::new(bao, self.cfg.openbao.clone()))
            })
            .clone()
    }

    fn kv(&self, vault: &Vault) -> Arc<KvStore> {
        self.kv
            .get_or_init(|| Arc::new(KvStore::new(vault.bao.clone(), vault.token.clone())))
            .clone()
    }

    fn local_backend(&self, node: &dyn NodeHandle) -> Result<Arc<dyn SecretStore>, String> {
        if node.simulated() {
            return Ok(shared_memory(&node.state(), &node.cell()));
        }
        let vault = self.vault(false);
        if self.mem.lock().vault_healthy {
            Ok(self.kv(&vault))
        } else {
            Err("OpenBao is not ready on this voter".into())
        }
    }

    fn store(&self) -> Arc<dyn SecretStore> {
        self.switch.clone()
    }

    fn openbao_dir(data: &Path) -> PathBuf {
        data.join("secrets").join("openbao")
    }

    fn init_file(data: &Path) -> PathBuf {
        data.join("secrets").join("vault-init.json")
    }

    async fn cycle(&self, node: &dyn NodeHandle, s: &Snapshot) -> Cycle {
        let mut out = Cycle::default();
        self.mem.lock().unreachable = s.unreachable.clone();
        let Some(me) = s.state.servers.get(&s.server).cloned() else {
            return out;
        };
        if me.state != ServerState::Active {
            return out;
        }
        let simulated = node.simulated();
        let voter = me.has(Role::Voter);
        let entry = me.has(Role::Entry);
        if simulated {
            self.switch.set(shared_memory(&s.state, &s.cell));
        } else if !voter {
            self.switch.set(self.remote.clone());
        }
        if voter {
            self.keep_vault(node, s, &me, &mut out).await;
        } else {
            self.mem.lock().units.remove(OPENBAO_UNIT);
        }
        let ready = self.switch.ready();
        if ready {
            self.keep_apps(node, s, &me, voter, &mut out).await;
        }
        if s.comb_issuer() {
            out.controller_drafts
                .extend(rotate::due(&s.state, s.now_ms));
        }
        if s.controller && voter && ready {
            self.keep_certs(node, s, &mut out).await;
            if s.comb_issuer() {
                self.replicate_shared(node, s, &mut out).await;
            }
        }
        self.keep_dns(node, s, &me, ready, &mut out).await;
        if entry && !simulated && ready {
            self.keep_edge(node, s, &me, &mut out).await;
        } else if !entry {
            self.mem.lock().units.remove(edge::EDGE_UNIT);
        }
        if !simulated {
            let wanted: Vec<UnitSpec> = self.mem.lock().units.values().cloned().collect();
            out.errors.extend(
                reconcile_units(node.runner().as_ref(), DUTY, &wanted, &self.applied).await,
            );
        }
        out
    }

    async fn keep_vault(
        &self,
        node: &dyn NodeHandle,
        s: &Snapshot,
        me: &ServerInfo,
        out: &mut Cycle,
    ) {
        let simulated = node.simulated();
        let vault = self.vault(simulated);
        let data = node.data_dir();
        if !simulated {
            let Some(data) = data.as_deref() else {
                out.errors
                    .push("this voter has no data directory for OpenBao".into());
                return;
            };
            if let Err(e) = self.vault_files(data, s, me, &vault) {
                out.errors.push(e);
            }
            vault.keep_pending_in(data.join("secrets").join("vault-rekey.json"));
        }
        let rotate_after = rotate::latest(&s.state, Kind::Passwords, |scope| {
            rotate::scope_covers(&s.state, scope, None, &BTreeSet::from([s.cell.clone()]))
        })
        .unwrap_or(0);
        let step = vault.step(node, &s.state, rotate_after, s.now_ms).await;
        if let (Some(sealed), Some(data)) = (&step.local_init, data.as_deref()) {
            let text = serde_json::to_string_pretty(sealed).unwrap_or_default();
            let dir = data.join("secrets");
            if let Err(e) = write_if_changed(&dir, "vault-init.json", &text) {
                out.errors
                    .push(format!("cannot keep the sealed init record: {e}"));
            }
        }
        out.drafts.extend(step.drafts);
        out.errors.extend(step.errors);
        for peer in &step.pruned {
            tracing::info!(peer = %peer, "removed a former voter from OpenBao's Raft cluster");
        }
        if step.wipe {
            out.errors.push(step.detail.clone());
            if let Some(data) = data.as_deref() {
                let _ = node.runner().stop(OPENBAO_UNIT).await;
                self.applied.lock().remove(OPENBAO_UNIT);
                let dir = Self::openbao_dir(data).join("data");
                let _ = std::fs::remove_dir_all(&dir);
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::remove_file(Self::init_file(data));
            }
            vault.forget();
            self.mem.lock().init_loaded = false;
        }
        {
            let mut m = self.mem.lock();
            m.vault_healthy = step.healthy;
            m.vault_detail = step.detail.clone();
        }
        if !simulated {
            if step.healthy {
                self.switch.set(self.kv(&vault));
            } else {
                self.switch.set(self.remote.clone());
            }
        }
        out.services
            .push(service("openbao", step.healthy, "voter", step.detail));
    }

    fn vault_files(
        &self,
        data: &Path,
        s: &Snapshot,
        me: &ServerInfo,
        vault: &Vault,
    ) -> Result<(), String> {
        let dir = Self::openbao_dir(data);
        let tls = dir.join("config").join("tls");
        let config = dir.join("config");
        std::fs::create_dir_all(dir.join("data")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&tls).map_err(|e| e.to_string())?;
        if !self.mem.lock().init_loaded {
            if let Ok(text) = std::fs::read_to_string(Self::init_file(data))
                && let Ok(sealed) = serde_json::from_str::<BTreeMap<ServerId, String>>(&text)
            {
                vault.remember_local_init(sealed, true);
            }
            self.mem.lock().init_loaded = true;
        }
        let issued: u64 = std::fs::read_to_string(tls.join("issued_ms"))
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0);
        let rotation = rotate::latest(&s.state, Kind::Certificates, |scope| {
            rotate::scope_covers(&s.state, scope, None, &BTreeSet::from([s.cell.clone()]))
        })
        .unwrap_or(0);
        let index = voters(&s.state, &s.cell)
            .iter()
            .position(|v| v.id == me.id)
            .unwrap_or(0) as u64;
        let missing = !tls.join("cert.pem").exists() || !tls.join("key.pem").exists();
        let due = rotation > issued && s.now_ms >= rotation + index * TLS_STAGGER_MS;
        if missing || due {
            let mut names = vec![
                me.address.clone(),
                me.id.to_string(),
                "localhost".to_string(),
                "127.0.0.1".to_string(),
            ];
            names.retain(|n| !n.is_empty());
            names.sort();
            names.dedup();
            let days = (rotate::cert_days(&s.state) * 2).min(3650) as u32;
            let files = certs::issue_tls(&format!("openbao {}", me.id), &names, days)?;
            write_if_changed(&tls, "ca.pem", &files.ca_pem)?;
            write_if_changed(&tls, "key.pem", &files.key_pem)?;
            write_if_changed(&tls, "cert.pem", &files.cert_pem)?;
            write_if_changed(&tls, "issued_ms", &s.now_ms.to_string())?;
        }
        let hcl = vault::config_hcl(&me.id, &s.cell, &me.address, &self.cfg.openbao);
        write_if_changed(&config, "celliary.hcl", &hcl)?;
        let cert = std::fs::read_to_string(tls.join("cert.pem")).unwrap_or_default();
        let spec = vault::openbao_spec(
            &self.cfg.openbao_image,
            &dir,
            &stamp(&format!("{hcl}{cert}")),
        );
        self.mem.lock().units.insert(OPENBAO_UNIT.into(), spec);
        Ok(())
    }

    async fn keep_apps(
        &self,
        node: &dyn NodeHandle,
        s: &Snapshot,
        me: &ServerInfo,
        voter: bool,
        out: &mut Cycle,
    ) {
        let rotation = s
            .state
            .rotations
            .iter()
            .map(|r| r.at.wall_ms)
            .max()
            .unwrap_or(0);
        let heal = {
            let m = self.mem.lock();
            let every = if m.heal_failed {
                HEAL_RETRY_MS
            } else {
                HEAL_EVERY_MS
            };
            s.controller
                && voter
                && (s.now_ms.saturating_sub(m.heal_at) >= every || m.heal_rotation != rotation)
        };
        if heal {
            let report = apps::heal(
                node,
                &s.state,
                &s.placement,
                &s.unreachable,
                s.now_ms,
                false,
            )
            .await;
            out.errors.extend(report.errors.clone());
            let mut m = self.mem.lock();
            m.heal_at = s.now_ms;
            m.heal_rotation = rotation;
            m.heal_failed = !report.errors.is_empty() || !report.waiting.is_empty();
        }
        if node.simulated() {
            return;
        }
        let due = s.now_ms.saturating_sub(self.mem.lock().podman_at) >= PODMAN_EVERY_MS;
        if !due {
            return;
        }
        self.mem.lock().podman_at = s.now_ms;
        self.sync_podman(node, s, me, out).await;
    }

    async fn sync_podman(
        &self,
        node: &dyn NodeHandle,
        s: &Snapshot,
        me: &ServerInfo,
        out: &mut Cycle,
    ) {
        let placed = apps::placed_secrets(&s.state, &s.placement, &me.id);
        let store = self.store();
        let runner = node.runner();
        let tmp_dir = node
            .data_dir()
            .map(|d| d.join("secrets").join("tmp"))
            .unwrap_or_else(std::env::temp_dir);
        let _ = std::fs::create_dir_all(&tmp_dir);
        let mut missing = Vec::new();
        for (name, (app_ref, level_ref)) in &placed {
            let value = match apps::resolve(store.as_ref(), &s.state, app_ref, level_ref).await {
                Ok(Some(v)) => v,
                Ok(None) => {
                    missing.push(app_ref.key());
                    continue;
                }
                Err(e) => {
                    out.errors.push(format!("{}: {e}", app_ref.key()));
                    continue;
                }
            };
            let identity = stamp(&format!("{}:{}", value.identity(), value.value));
            if self.mem.lock().podman.get(name) == Some(&identity) {
                continue;
            }
            let file = match tempfile::Builder::new()
                .prefix(".celliary-secret-")
                .tempfile_in(&tmp_dir)
            {
                Ok(f) => f,
                Err(e) => {
                    out.errors.push(format!("cannot stage {name}: {e}"));
                    continue;
                }
            };
            if let Err(e) = std::fs::write(file.path(), value.value.as_bytes()) {
                out.errors.push(format!("cannot stage {name}: {e}"));
                continue;
            }
            let path = file.path().to_string_lossy().to_string();
            let label = format!("celliary.version={identity}");
            let result = runner
                .exec(
                    "podman",
                    &[
                        "secret",
                        "create",
                        "--replace",
                        "--label",
                        "celliary.secret=app",
                        "--label",
                        &label,
                        name,
                        &path,
                    ],
                )
                .await;
            drop(file);
            match result {
                Ok(_) => {
                    self.mem.lock().podman.insert(name.clone(), identity);
                }
                Err(e) => out
                    .errors
                    .push(format!("cannot create Podman secret {name}: {e}")),
            }
        }
        if !missing.is_empty() {
            out.errors.push(format!(
                "no value yet for {}; set it in the panel or wait for the voters to generate it",
                missing.join(", ")
            ));
        }
        if let Ok(list) = runner
            .exec(
                "podman",
                &[
                    "secret",
                    "ls",
                    "--filter",
                    "label=celliary.secret=app",
                    "--format",
                    "{{.Name}}",
                ],
            )
            .await
        {
            for name in list.lines().map(str::trim).filter(|n| !n.is_empty()) {
                if !placed.contains_key(name)
                    && runner.exec("podman", &["secret", "rm", name]).await.is_ok()
                {
                    self.mem.lock().podman.remove(name);
                }
            }
        }
    }

    fn dns_way(&self, state: &CombState, store_token: Option<String>) -> DnsWay {
        match (&state.dns, store_token) {
            (Some(DnsMode::Provider { .. }), Some(token)) => {
                DnsWay::Provider(Cloudflare::new(&self.cfg.cloudflare_api, &token))
            }
            (Some(DnsMode::Own), _) => DnsWay::Own,
            _ => DnsWay::None,
        }
    }

    async fn dns_token(&self, state: &CombState) -> Result<Option<String>, String> {
        match &state.dns {
            Some(DnsMode::Provider {
                provider,
                secret_ref,
            }) => {
                if provider != dns::CLOUDFLARE {
                    return Err(format!(
                        "DNS provider {provider} has no API client; use cloudflare, or manual or own DNS"
                    ));
                }
                Ok(self
                    .store()
                    .read(secret_ref)
                    .await?
                    .and_then(|m| m.get("token").cloned()))
            }
            _ => Ok(None),
        }
    }

    async fn keep_certs(&self, node: &dyn NodeHandle, s: &Snapshot, out: &mut Cycle) {
        let store = self.store();
        let wanted = issue::wanted_certs(&s.state, &s.placement);
        let token = match self.dns_token(&s.state).await {
            Ok(t) => t,
            Err(e) => {
                out.errors.push(e);
                None
            }
        };
        for w in wanted {
            if first_reachable(w.cells.iter().cloned(), &s.unreachable).as_ref() != Some(&s.cell) {
                continue;
            }
            let key = format!("{}/secrets/cert/{}", s.cell, w.domain);
            let path = cert_path(&w.domain);
            let record = match store.read(&path).await {
                Ok(r) => r.and_then(|m| CertRecord::from_map(&m)),
                Err(e) => {
                    out.errors.push(format!("{}: {e}", w.domain));
                    continue;
                }
            };
            let forced = s
                .state
                .rotations
                .iter()
                .filter(|r| r.reason == rotate::renew_reason(&w.domain))
                .map(|r| r.at.wall_ms)
                .max()
                .unwrap_or(0);
            let everything =
                rotate::latest(&s.state, Kind::Everything, |sc| *sc == Scope::Comb).unwrap_or(0);
            let rotate_after = forced.max(everything);
            match issue::method_of(&w.mode) {
                None => {
                    if record.is_none() {
                        out.errors.push(format!(
                            "the uploaded certificate for {} is not in the secret store",
                            w.domain
                        ));
                    }
                }
                Some(method) => {
                    let due = issue::renew_due(record.as_ref(), s.now_ms, rotate_after);
                    if due && node.simulated() {
                        match certs::simulated_record(&w.domain, s.now_ms) {
                            Ok(rec) => {
                                if let Err(e) = store.write(&path, &rec.to_map()).await {
                                    out.errors.push(format!("{}: {e}", w.domain));
                                    continue;
                                }
                                out.drafts.push(Draft::new(Action::CertIssued {
                                    domain: w.domain.clone(),
                                    not_after_ms: rec.not_after_ms,
                                    fingerprint: rec.fingerprint.clone(),
                                    issuer: rec.issuer.clone(),
                                    server: s.server.clone(),
                                }));
                            }
                            Err(e) => out.errors.push(format!("{}: {e}", w.domain)),
                        }
                        continue;
                    }
                    let allowed = self.acme.busy(&w.domain)
                        || self.acme.may_try(&w.domain, s.now_ms)
                        || self
                            .acme
                            .failure(&w.domain)
                            .is_some_and(|(at, _)| forced > at);
                    if due && allowed {
                        let publisher = ChallengePublisher {
                            node,
                            state: &s.state,
                            cells: w.cells.clone(),
                            local: &self.challenges,
                            dns: self.dns_way(&s.state, token.clone()),
                        };
                        match self
                            .acme
                            .step(&w.domain, method, store.as_ref(), &publisher, s.now_ms)
                            .await
                        {
                            Ok((Progress::Issued, Some(rec))) => {
                                if let Err(e) = store.write(&path, &rec.to_map()).await {
                                    out.errors.push(format!("{}: {e}", w.domain));
                                    continue;
                                }
                                let others: BTreeSet<CellId> = s
                                    .state
                                    .cells
                                    .keys()
                                    .filter(|c| **c != s.cell)
                                    .cloned()
                                    .collect();
                                let spread = apps::spread(
                                    node,
                                    &s.state,
                                    &others,
                                    &s.unreachable,
                                    &path,
                                    &rec.to_map(),
                                )
                                .await;
                                for (c, e) in spread.failed {
                                    out.errors
                                        .push(format!("certificate {} to {c}: {e}", w.domain));
                                }
                                out.drafts.push(Draft::new(Action::CertIssued {
                                    domain: w.domain.clone(),
                                    not_after_ms: rec.not_after_ms,
                                    fingerprint: rec.fingerprint.clone(),
                                    issuer: rec.issuer.clone(),
                                    server: s.server.clone(),
                                }));
                                out.controller_drafts.extend(resolve(&s.state, &key));
                            }
                            Ok((p, _)) => {
                                out.services.push(service(
                                    &format!("acme {}", w.domain),
                                    true,
                                    "issuer",
                                    format!("{p:?}").to_lowercase(),
                                ));
                            }
                            Err(e) => {
                                let text = format!("certificate for {} not issued: {e}", w.domain);
                                out.errors.push(text.clone());
                                let severity = match &record {
                                    Some(r) if r.not_after_ms > s.now_ms + 7 * rotate::DAY_MS => {
                                        Severity::Warning
                                    }
                                    _ => Severity::Critical,
                                };
                                out.controller_drafts
                                    .extend(raise(&s.state, &s.cell, &key, severity, &text));
                            }
                        }
                        continue;
                    }
                }
            }
            if let Some(r) = &record
                && s.state.cert_status.get(&w.domain).map(|c| &c.fingerprint)
                    != Some(&r.fingerprint)
            {
                out.drafts.push(Draft::new(Action::CertIssued {
                    domain: w.domain.clone(),
                    not_after_ms: r.not_after_ms,
                    fingerprint: r.fingerprint.clone(),
                    issuer: r.issuer.clone(),
                    server: s.server.clone(),
                }));
            }
        }
    }

    async fn replicate_shared(&self, node: &dyn NodeHandle, s: &Snapshot, out: &mut Cycle) {
        if s.now_ms.saturating_sub(self.mem.lock().replicate_at) < REPLICATE_EVERY_MS {
            return;
        }
        self.mem.lock().replicate_at = s.now_ms;
        let store = self.store();
        let paths = match store.list(SHARED_PREFIX).await {
            Ok(p) => p,
            Err(e) => {
                out.errors.push(format!("cannot list shared secrets: {e}"));
                return;
            }
        };
        for path in paths {
            let Ok(Some(mine)) = store.read(&path).await else {
                continue;
            };
            for cell in s.state.cells.keys().filter(|c| **c != s.cell) {
                if s.unreachable.iter().any(|(u, _)| u == cell) {
                    continue;
                }
                match apps::read_from_cell(node, &s.state, cell, &path).await {
                    Ok(Some(theirs)) if theirs == mine => {}
                    Ok(Some(theirs)) if map_stamp(&theirs) > map_stamp(&mine) => {
                        if let Err(e) = store.write(&path, &theirs).await {
                            out.errors.push(format!("{path}: {e}"));
                        }
                        break;
                    }
                    Ok(_) => {
                        if let Err(e) =
                            apps::write_to_cell(node, &s.state, cell, &path, &mine).await
                        {
                            out.errors.push(format!("{path} to {cell}: {e}"));
                        }
                    }
                    Err(e) => out.errors.push(format!("{path} in {cell}: {e}")),
                }
            }
        }
    }

    async fn keep_dns(
        &self,
        node: &dyn NodeHandle,
        s: &Snapshot,
        me: &ServerInfo,
        ready: bool,
        out: &mut Cycle,
    ) {
        let down = dns::down_entries(&s.state, &s.reports, &s.unreachable, s.now_ms);
        let plan = dns::live_plan(&s.state, &s.placement, &down);
        match &s.state.dns {
            Some(DnsMode::Provider { .. }) if s.comb_issuer() && ready => {
                let due = {
                    let m = self.mem.lock();
                    m.dns_plan != plan.records || s.now_ms.saturating_sub(m.dns_at) >= DNS_EVERY_MS
                };
                if due {
                    let key = format!("{}/secrets/dns", s.cell);
                    let result = match self.dns_token(&s.state).await {
                        Ok(Some(token)) => {
                            let sync = Cloudflare::new(&self.cfg.cloudflare_api, &token)
                                .sync(&plan.records)
                                .await;
                            if sync.errors.is_empty() {
                                Ok(format!(
                                    "{} records in step; {} created, {} deleted",
                                    plan.records.len(),
                                    sync.created.len(),
                                    sync.deleted.len()
                                ))
                            } else {
                                Err(sync.errors.join("; "))
                            }
                        }
                        Ok(None) => Err("the DNS provider has no token in the secret store".into()),
                        Err(e) => Err(e),
                    };
                    let mut m = self.mem.lock();
                    m.dns_at = s.now_ms;
                    match result {
                        Ok(detail) => {
                            m.dns_plan = plan.records.clone();
                            m.dns_detail = detail;
                            m.dns_healthy = true;
                            out.controller_drafts.extend(resolve(&s.state, &key));
                        }
                        Err(e) => {
                            m.dns_detail = e.clone();
                            m.dns_healthy = false;
                            out.errors.push(format!("DNS: {e}"));
                            out.controller_drafts.extend(raise(
                                &s.state,
                                &s.cell,
                                &key,
                                Severity::Warning,
                                &format!("DNS records are not in step: {e}"),
                            ));
                        }
                    }
                }
                let m = self.mem.lock();
                out.services.push(service(
                    "dns",
                    m.dns_healthy,
                    "provider",
                    m.dns_detail.clone(),
                ));
            }
            Some(DnsMode::Own) if me.has(Role::Entry) && !node.simulated() => {
                match self.own_dns(node, s, &plan.records) {
                    Ok(detail) => out.services.push(service("dns", true, "own", detail)),
                    Err(e) => {
                        out.errors.push(format!("DNS: {e}"));
                        out.services.push(service("dns", false, "own", e));
                    }
                }
            }
            _ => {
                self.mem.lock().units.remove(dns::DNS_UNIT);
            }
        }
        if !plan.missing.is_empty() && s.comb_issuer() {
            out.errors.push(format!(
                "no entry server can answer for {}",
                plan.missing.join(", ")
            ));
        }
    }

    fn own_dns(
        &self,
        node: &dyn NodeHandle,
        s: &Snapshot,
        records: &[Record],
    ) -> Result<String, String> {
        let data = node.data_dir().ok_or("no data directory for DNS")?;
        let dir = data.join("secrets").join("dns");
        let mut all = records.to_vec();
        for (name, value) in self.challenges.txt(s.now_ms) {
            all.push(Record::new(&name, "TXT", &value));
        }
        all.sort();
        all.dedup();
        let cells: BTreeSet<CellId> = s.state.cells.keys().cloned().collect();
        let ns = dns::entry_ips(&s.state, &cells);
        let configured = dns::configured_zones(&s.state);
        let hash = stamp(&format!("{all:?}{ns:?}{configured:?}"));
        let serial = {
            let mut m = self.mem.lock();
            if m.own_hash != hash {
                m.own_hash = hash.clone();
                m.own_serial = (m.own_serial + 1).max((s.now_ms / 1000) as u32);
            }
            m.own_serial
        };
        let zones = dns::zones(&all, &ns, &configured, serial);
        let toml = dns::hickory_toml(&zones, self.cfg.dns_port, "/etc/celliary-dns");
        for z in &zones {
            write_if_changed(&dir, &dns::zone_file(&z.name), &z.text)?;
        }
        write_if_changed(&dir, "named.toml", &toml)?;
        let keep: BTreeSet<String> = zones.iter().map(|z| dns::zone_file(&z.name)).collect();
        if let Ok(list) = std::fs::read_dir(&dir) {
            for e in list.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".zone") && !keep.contains(&name) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let unit = dns::dns_unit(&self.cfg.dns_image, &dir, &hash);
        self.mem.lock().units.insert(
            dns::DNS_UNIT.into(),
            UnitSpec {
                name: dns::DNS_UNIT.into(),
                unit,
                labels: system_labels(DUTY, "dns"),
            },
        );
        Ok(format!("{} zones, {} records", zones.len(), all.len()))
    }

    async fn keep_edge(
        &self,
        node: &dyn NodeHandle,
        s: &Snapshot,
        me: &ServerInfo,
        out: &mut Cycle,
    ) {
        let Some(data) = node.data_dir() else {
            return;
        };
        let dir = data.join("secrets").join("edge");
        let domains = public_domains(&s.state);
        let cells = domain_cells(&s.state, &s.placement, &domains);
        let mut keys: BTreeSet<String> = BTreeSet::new();
        for d in &domains {
            if cells.get(&d.domain).is_some_and(|c| c.contains(&me.cell)) {
                keys.insert(d.domain.clone());
                if let Some(w) = edge::wildcard_of(&d.domain)
                    && s.state.certs.contains_key(&w)
                {
                    keys.insert(w);
                }
            }
        }
        let refresh = {
            let m = self.mem.lock();
            s.now_ms.saturating_sub(m.edge_certs_at) >= EDGE_CERTS_EVERY_MS
                || keys.iter().any(|k| {
                    s.state.cert_status.get(k).map(|c| &c.fingerprint)
                        != m.edge_certs.get(k).map(|r| &r.fingerprint)
                })
        };
        if refresh {
            let store = self.store();
            let mut fresh = BTreeMap::new();
            let mut failed = false;
            for k in &keys {
                match store.read(&cert_path(k)).await {
                    Ok(Some(m)) => {
                        if let Some(r) = CertRecord::from_map(&m) {
                            fresh.insert(k.clone(), r);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        failed = true;
                        out.errors.push(format!("certificate {k}: {e}"));
                    }
                }
            }
            let mut m = self.mem.lock();
            if !failed {
                m.edge_certs_at = s.now_ms;
            }
            for (k, r) in fresh {
                m.edge_certs.insert(k, r);
            }
            m.edge_certs.retain(|k, _| keys.contains(k));
        }
        let certs = self.mem.lock().edge_certs.clone();
        let planned = edge::plan_edge(
            &s.state,
            &s.placement,
            me,
            &s.reports,
            &certs,
            &self.cfg.edge,
            self.cfg.agent_port,
            s.now_ms,
        );
        match planned {
            Ok(None) => {
                self.mem.lock().units.remove(edge::EDGE_UNIT);
            }
            Ok(Some(files)) => {
                if let Err(e) = edge::write_files(&dir, &files) {
                    out.errors.push(format!("edge: {e}"));
                    return;
                }
                let tls = files.edge.sites.iter().filter(|x| x.tls).count();
                let boot = files
                    .files
                    .get(celliary_net::BOOTSTRAP_FILE)
                    .cloned()
                    .unwrap_or_default();
                self.mem.lock().units.insert(
                    edge::EDGE_UNIT.into(),
                    UnitSpec {
                        name: edge::EDGE_UNIT.into(),
                        unit: edge::edge_unit(&self.cfg.edge.image, &dir, &stamp(&boot)),
                        labels: system_labels(DUTY, "edge"),
                    },
                );
                out.services.push(service(
                    "edge",
                    true,
                    "entry",
                    format!("{} sites, {tls} with TLS", files.edge.sites.len()),
                ));
            }
            Err(e) => out.errors.push(format!("edge: {e}")),
        }
    }

    async fn serve_store(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        let state = node.state();
        let me = state
            .servers
            .get(&node.server())
            .cloned()
            .ok_or_else(|| DutyError::Failed("this server is not in the journal".into()))?;
        if !me.has(Role::Voter) {
            return Err(DutyError::Forbidden(
                "only voters serve the secret store".into(),
            ));
        }
        let req: StoreRequest = serde_json::from_slice(body).map_err(bad)?;
        let backend = self.local_backend(node).map_err(DutyError::Failed)?;
        let reply = match req {
            StoreRequest::Read { path } => {
                may_use(&state, &me, from, false, &path).map_err(DutyError::Forbidden)?;
                let sealed = match backend.read(&path).await? {
                    Some(data) => Some(
                        seal::seal_json(
                            &from.public_key,
                            &store_context("read", &path, &from.id),
                            &data,
                        )
                        .map_err(DutyError::Failed)?,
                    ),
                    None => None,
                };
                StoreReply {
                    sealed,
                    ..Default::default()
                }
            }
            StoreRequest::Write { path, sealed } => {
                may_use(&state, &me, from, true, &path).map_err(DutyError::Forbidden)?;
                let data: BTreeMap<String, String> =
                    seal::open_json(&node.key(), &store_context("write", &path, &me.id), &sealed)
                        .map_err(bad)?;
                StoreReply {
                    version: backend.write(&path, &data).await?,
                    ..Default::default()
                }
            }
            StoreRequest::Delete { path } => {
                may_use(&state, &me, from, true, &path).map_err(DutyError::Forbidden)?;
                backend.delete(&path).await?;
                StoreReply::default()
            }
            StoreRequest::List { prefix } => {
                let paths = backend
                    .list(&prefix)
                    .await?
                    .into_iter()
                    .filter(|p| may_use(&state, &me, from, false, p).is_ok())
                    .collect();
                StoreReply {
                    paths,
                    ..Default::default()
                }
            }
        };
        let bytes = serde_json::to_vec(&reply).map_err(|e| DutyError::Failed(e.to_string()))?;
        Ok(seal::sign_reply(&node.key(), &me.id, STORE_CALL, &bytes))
    }

    fn serve_ca(&self, node: &dyn NodeHandle, from: &ServerInfo) -> Result<Vec<u8>, DutyError> {
        let state = node.state();
        if from.cell != node.cell() || !voters(&state, &node.cell()).iter().any(|v| v.id == from.id)
        {
            return Err(DutyError::Forbidden(
                "only voters of this cell may ask for the CA".into(),
            ));
        }
        let ca = if node.simulated() {
            format!("simulated CA of {}", node.server())
        } else {
            let data = node
                .data_dir()
                .ok_or_else(|| DutyError::Failed("no data directory".into()))?;
            std::fs::read_to_string(
                Self::openbao_dir(&data)
                    .join("config")
                    .join("tls")
                    .join("ca.pem"),
            )
            .map_err(|e| DutyError::Failed(format!("no CA yet: {e}")))?
        };
        Ok(seal::sign_reply(
            &node.key(),
            &node.server(),
            CA_CALL,
            ca.as_bytes(),
        ))
    }

    fn serve_challenge(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        let state = node.state();
        let ok = state
            .servers
            .get(&from.id)
            .is_some_and(|s| s.has(Role::Voter) && s.state == ServerState::Active);
        if !ok {
            return Err(DutyError::Forbidden(
                "only voters publish ACME challenges".into(),
            ));
        }
        let call: ChallengeCall = serde_json::from_slice(body).map_err(bad)?;
        match call {
            ChallengeCall::Put { challenge, .. } => {
                if !issue::valid_challenge(&challenge) {
                    return Err(bad("malformed challenge"));
                }
                self.challenges.put(&challenge, node.now_ms());
            }
            ChallengeCall::Delete { challenge, .. } => self.challenges.delete(&challenge),
        }
        Ok(b"ok".to_vec())
    }
}

#[derive(Deserialize)]
struct SecretArgs {
    level: LevelId,
    #[serde(default)]
    app: Option<AppId>,
    name: String,
    #[serde(default)]
    value: Option<String>,
}

#[derive(Deserialize)]
struct UploadArgs {
    domain: String,
    chain_pem: String,
    key_pem: String,
}

#[derive(Deserialize)]
struct TokenArgs {
    provider: String,
    token: String,
}

#[derive(Deserialize)]
struct S3KeysArgs {
    name: String,
    access_key: String,
    secret_key: String,
}

impl Inner {
    async fn local_call(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        body: Value,
    ) -> Result<Value, DutyError> {
        let state = node.state();
        let unreachable = self.mem.lock().unreachable.clone();
        let now = node.now_ms();
        match call {
            "status" => Ok(self.status(node, &state)),
            "secrets" => self.list_secrets(&state).await,
            "set" => {
                let a: SecretArgs = serde_json::from_value(body).map_err(bad)?;
                let value = a.value.ok_or_else(|| bad("value is missing"))?;
                let r = SecretRef {
                    level: a.level,
                    app: a.app,
                    name: a.name,
                };
                let result = apps::set_value(node, &state, &unreachable, &r, value, now)
                    .await
                    .map_err(bad)?;
                Ok(serde_json::to_value(result).unwrap_or_default())
            }
            "delete" => {
                let a: SecretArgs = serde_json::from_value(body).map_err(bad)?;
                let r = SecretRef {
                    level: a.level,
                    app: a.app,
                    name: a.name,
                };
                let spread = apps::delete_value(node, &state, &unreachable, &r).await;
                Ok(serde_json::to_value(spread).unwrap_or_default())
            }
            "cert_upload" => {
                let a: UploadArgs = serde_json::from_value(body).map_err(bad)?;
                let domain = a.domain.to_ascii_lowercase();
                if !celliary_net::valid_domain(&domain) {
                    return Err(bad(format!("{domain:?} is not a domain name")));
                }
                let info =
                    certs::check_pair(&a.chain_pem, &a.key_pem, &domain, now).map_err(bad)?;
                let record = CertRecord {
                    key_pem: a.key_pem,
                    chain_pem: a.chain_pem,
                    not_after_ms: info.not_after_ms,
                    issued_ms: now,
                    fingerprint: info.fingerprint.clone(),
                    issuer: info.issuer.clone(),
                    source: "uploaded".into(),
                };
                let path = cert_path(&domain);
                let cells: BTreeSet<CellId> = state.cells.keys().cloned().collect();
                let spread =
                    apps::spread(node, &state, &cells, &unreachable, &path, &record.to_map()).await;
                if spread.written.is_empty() {
                    return Err(DutyError::Failed(format!(
                        "no cell took the certificate: {:?}",
                        spread.failed
                    )));
                }
                Ok(json!({
                    "secret_ref": path,
                    "not_after_ms": info.not_after_ms,
                    "fingerprint": info.fingerprint,
                    "issuer": info.issuer,
                    "names": info.names,
                    "cells": spread,
                }))
            }
            "dns_token" => {
                let a: TokenArgs = serde_json::from_value(body).map_err(bad)?;
                if a.provider != dns::CLOUDFLARE {
                    return Err(bad("only the cloudflare provider is supported"));
                }
                if a.token.trim().is_empty() || a.token.len() > 4096 {
                    return Err(bad("the token must not be empty"));
                }
                let path = dns_token_path(&a.provider);
                let data = BTreeMap::from([
                    ("token".to_string(), a.token.trim().to_string()),
                    ("set_ms".to_string(), now.to_string()),
                ]);
                let cells: BTreeSet<CellId> = state.cells.keys().cloned().collect();
                let spread = apps::spread(node, &state, &cells, &unreachable, &path, &data).await;
                if spread.written.is_empty() {
                    return Err(DutyError::Failed(format!(
                        "no cell took the token: {:?}",
                        spread.failed
                    )));
                }
                Ok(json!({ "secret_ref": path, "cells": spread }))
            }
            "s3_keys" => {
                let a: S3KeysArgs = serde_json::from_value(body).map_err(bad)?;
                if !s3_keys_name_ok(&a.name) {
                    return Err(bad(
                        "the name takes 1 to 40 lowercase letters, digits and inner dashes",
                    ));
                }
                let (access, secret) = (a.access_key.trim(), a.secret_key.trim());
                if access.is_empty()
                    || secret.is_empty()
                    || access.len() > 256
                    || secret.len() > 256
                {
                    return Err(bad("both keys are needed, at most 256 characters each"));
                }
                let path = s3_keys_path(&a.name);
                let data = BTreeMap::from([
                    ("access_key".to_string(), access.to_string()),
                    ("secret_key".to_string(), secret.to_string()),
                    ("set_ms".to_string(), now.to_string()),
                ]);
                let cells: BTreeSet<CellId> = state.cells.keys().cloned().collect();
                let spread = apps::spread(node, &state, &cells, &unreachable, &path, &data).await;
                if spread.written.is_empty() {
                    return Err(DutyError::Failed(format!(
                        "no cell took the keys: {:?}",
                        spread.failed
                    )));
                }
                Ok(json!({ "secret_ref": path, "cells": spread }))
            }
            "dns_records" => {
                let placement = placement_of(&state);
                let down = dns::down_entries(&state, &node.reports(), &unreachable, now);
                let plan = dns::live_plan(&state, &placement, &down);
                Ok(json!({
                    "mode": state.dns,
                    "records": plan.records,
                    "missing": plan.missing,
                    "left_out": plan.left_out,
                }))
            }
            "certs" => Ok(self.list_certs(&state, now)),
            _ => Err(DutyError::NotFound(format!("{DUTY}/{call}"))),
        }
    }

    fn status(&self, node: &dyn NodeHandle, state: &CombState) -> Value {
        let cell = node.cell();
        let m = self.mem.lock();
        let vault = self.vault.get().and_then(|v| v.status());
        json!({
            "server": node.server(),
            "cell": cell,
            "store_ready": self.switch.ready(),
            "vault": {
                "initialized_by": state.vaults.get(&cell).map(|v| v.by.clone()),
                "initialized_at": state.vaults.get(&cell).map(|v| v.at),
                "holders": state.vaults.get(&cell).map(|v| v.sealed.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
                "healthy": m.vault_healthy,
                "detail": m.vault_detail,
                "initialized": vault.as_ref().map(|s| s.initialized),
                "sealed": vault.as_ref().map(|s| s.sealed),
            },
            "cells": state.vaults.keys().collect::<Vec<_>>(),
            "rotations": state.rotations.iter().rev().take(20).map(|r| json!({
                "scope": r.scope, "reason": r.reason, "at": r.at,
            })).collect::<Vec<_>>(),
            "rotation_days": {
                "certificates": rotate::cert_days(state),
                "passwords": rotate::password_days(state),
            },
            "errors": m.last_errors,
        })
    }

    async fn list_secrets(&self, state: &CombState) -> Result<Value, DutyError> {
        let placement = placement_of(state);
        let store = self.store();
        let mut out = Vec::new();
        for w in apps::wanted(state, &placement) {
            let held = store
                .read(&w.secret.path())
                .await
                .ok()
                .flatten()
                .and_then(|m| apps::Value::from_map(&m));
            let declared = w.secret.app.as_ref().is_some_and(|a| {
                manifest_of(state, &w.secret.level, a)
                    .is_some_and(|m| m.secrets.contains_key(&w.secret.name))
            });
            out.push(json!({
                "level": w.secret.level,
                "app": w.secret.app,
                "name": w.secret.name,
                "declared": declared,
                "journal_version": w.admin_version,
                "set": state.secrets.get(&w.secret.key()).map(|s| s.set),
                "source": held.as_ref().map(|v| v.source.clone()),
                "version": held.as_ref().map(|v| v.version),
                "rotated_ms": held.as_ref().map(|v| v.rotated_ms),
                "present": held.is_some(),
                "cells": w.targets,
                "podman": w.secret.app.as_ref().map(|a| podman_secret(&w.secret.level, a, &w.secret.name)),
            }));
        }
        Ok(Value::Array(out))
    }

    fn list_certs(&self, state: &CombState, now: u64) -> Value {
        let placement = placement_of(state);
        let list: Vec<Value> = issue::wanted_certs(state, &placement)
            .into_iter()
            .map(|w| {
                let status = state.cert_status.get(&w.domain);
                json!({
                    "domain": w.domain,
                    "mode": w.mode,
                    "configured": state.certs.contains_key(&w.domain),
                    "cells": w.cells,
                    "not_after_ms": status.map(|c| c.not_after_ms),
                    "days_left": status.map(|c| (c.not_after_ms.saturating_sub(now)) / rotate::DAY_MS),
                    "fingerprint": status.map(|c| c.fingerprint.clone()),
                    "issuer": status.map(|c| c.issuer.clone()),
                    "issued_by": status.map(|c| c.server.clone()),
                    "last_error": self.acme.failure(&w.domain).map(|(_, e)| e),
                })
            })
            .collect();
        Value::Array(list)
    }
}

impl SecretsDuty {
    pub fn new(cfg: Config) -> Self {
        Self {
            inner: Arc::new(Inner::new(cfg)),
        }
    }

    pub fn with_bao(cfg: Config, bao: Arc<dyn Bao>) -> Self {
        let inner = Inner::new(cfg);
        let _ = inner
            .vault
            .set(Arc::new(Vault::new(bao, inner.cfg.openbao.clone())));
        Self {
            inner: Arc::new(inner),
        }
    }

    pub fn inline(self) -> Self {
        self.inner.inline.store(true, Ordering::SeqCst);
        self
    }

    pub fn challenge_answer(&self, token: &str, now_ms: u64) -> Option<String> {
        self.inner.challenges.http(token, now_ms)
    }
}

async fn answer_challenge(
    State((challenges, handle)): State<(Arc<Challenges>, SharedHandle)>,
    UrlPath(token): UrlPath<String>,
) -> Result<String, StatusCode> {
    let now = handle
        .get()
        .and_then(Weak::upgrade)
        .map(|n| n.now_ms())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        });
    challenges.http(&token, now).ok_or(StatusCode::NOT_FOUND)
}

#[async_trait]
impl Duty for SecretsDuty {
    fn name(&self) -> &'static str {
        DUTY
    }

    fn openings(&self, state: &CombState, server: &ServerId) -> Vec<celliary_duty::Opening> {
        use celliary_core::Proto::{Tcp, Udp};
        use celliary_duty::{OpenFrom, Opening};
        let ports = &self.inner.cfg.openbao;
        let mut out = vec![Opening::range(
            OpenFrom::Voters,
            Tcp,
            ports.api.min(ports.cluster),
            ports.api.max(ports.cluster),
            "openbao",
        )];
        let entry = state
            .servers
            .get(server)
            .is_some_and(|s| s.has(Role::Entry));
        if entry && matches!(state.dns, Some(DnsMode::Own)) {
            out.push(Opening::range(
                OpenFrom::Internet,
                Tcp,
                self.inner.cfg.dns_port,
                self.inner.cfg.dns_port,
                "dns",
            ));
            out.push(Opening::range(
                OpenFrom::Internet,
                Udp,
                self.inner.cfg.dns_port,
                self.inner.cfg.dns_port,
                "dns",
            ));
        }
        out
    }

    async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome {
        let snap = Snapshot::of(ctx);
        let node = self
            .inner
            .handle
            .get()
            .and_then(Weak::upgrade)
            .filter(|_| !self.inner.inline.load(Ordering::SeqCst));
        let Some(node) = node else {
            let c = self.inner.cycle(ctx.node, &snap).await;
            {
                let mut m = self.inner.mem.lock();
                m.last_errors = c.errors.clone();
                m.last_services = c.services.clone();
            }
            return DutyOutcome {
                errors: c.errors,
                drafts: c.drafts,
                controller_drafts: c.controller_drafts,
                services: c.services,
            };
        };
        if !self.inner.running.swap(true, Ordering::SeqCst) {
            let inner = self.inner.clone();
            tokio::spawn(async move {
                let c = inner.cycle(node.as_ref(), &snap).await;
                let mut errors = c.errors;
                for d in c.drafts {
                    if let Err(e) = node.write(d, false) {
                        errors.push(format!("entry not written: {e}"));
                    }
                }
                if node.is_controller() {
                    for d in c.controller_drafts {
                        if let Err(e) = node.write(d, true) {
                            errors.push(format!("controller entry not written: {e}"));
                        }
                    }
                }
                {
                    let mut m = inner.mem.lock();
                    m.last_errors = errors;
                    m.last_services = c.services;
                }
                inner.running.store(false, Ordering::SeqCst);
            });
        }
        let m = self.inner.mem.lock();
        DutyOutcome {
            errors: m.last_errors.clone(),
            services: m.last_services.clone(),
            ..Default::default()
        }
    }

    async fn handle(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        call: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        let inner = &self.inner;
        match call {
            SHARE_CALL => inner
                .vault(node.simulated())
                .serve_share(node, from)
                .await
                .map_err(DutyError::Forbidden),
            TOKEN_CALL => inner
                .vault(node.simulated())
                .serve_token(node, from)
                .await
                .map_err(DutyError::Forbidden),
            CA_CALL => inner.serve_ca(node, from),
            STATUS_CALL => {
                let mut v = inner.status(node, &node.state());
                if let Some(o) = v.as_object_mut() {
                    for k in ["errors", "rotations", "rotation_days", "cells"] {
                        o.remove(k);
                    }
                }
                serde_json::to_vec(&v).map_err(|e| DutyError::Failed(e.to_string()))
            }
            STORE_CALL => inner.serve_store(node, from, body).await,
            issue::CHALLENGE_CALL => inner.serve_challenge(node, from, body),
            _ => Err(DutyError::NotFound(format!("{DUTY}/{call}"))),
        }
    }

    async fn local(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        body: Value,
    ) -> Result<Value, DutyError> {
        self.inner.local_call(node, call, body).await
    }

    fn container(&self, state: &CombState, _server: &ServerId, slot: &AppSlot) -> Vec<String> {
        apps::container_lines(state, slot)
    }

    fn routes(&self, node: Arc<dyn NodeHandle>) -> Option<Router> {
        let _ = self.inner.handle.set(Arc::downgrade(&node));
        Some(
            Router::new()
                .route(
                    &format!("{}{{token}}", celliary_net::ACME_CHALLENGE_PREFIX),
                    get(answer_challenge),
                )
                .with_state((self.inner.challenges.clone(), self.inner.handle.clone())),
        )
    }

    fn secret_store(&self) -> Option<Arc<dyn SecretStore>> {
        Some(self.inner.switch.clone())
    }
}
