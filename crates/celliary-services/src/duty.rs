use crate::backup::{self, RepoHistory};
use crate::config::Config;
use crate::connect;
use crate::creds::{self, Data};
use crate::etcd;
use crate::greptime;
use crate::http;
use crate::iggy;
use crate::image::{self, Sharing, Step};
use crate::naming::{self, DUTY, fnv, path, scope};
use crate::plan::{
    self, ClusterKind, ClusterRole, CombPlan, GreptimeStore, PgCluster, ranked, voters,
};
use crate::postgres::{self, Bootstrap, Member, MemberStatus, StandbyTarget};
use crate::reconcile::reconcile;
use crate::rivet;
use crate::s3;
use async_trait::async_trait;
use celliary_core::action::{Action, Draft};
use celliary_core::*;
use celliary_duty::{
    AppSlot, Duty, DutyCtx, DutyError, DutyOutcome, MemorySecretStore, NodeHandle, Runner,
    SecretStore, UnitSpec,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

#[derive(Default)]
struct Memory {
    files: BTreeMap<String, u64>,
    podman_secrets: BTreeMap<String, u64>,
    roles: BTreeMap<String, u64>,
    databases: BTreeSet<String>,
    stanzas: BTreeSet<String>,
    sim: BTreeMap<String, RepoHistory>,
    busy: BTreeSet<String>,
    done: Vec<Draft>,
    escrow_at: Option<u64>,
    offsite_at: Option<u64>,
    repo_at: BTreeMap<CellId, u64>,
    identities: Option<u64>,
    buckets: BTreeSet<String>,
    iggy: BTreeSet<String>,
    writers: BTreeMap<String, Option<(CellId, u64)>>,
    retired: BTreeSet<String>,
    forced: BTreeMap<String, RunRequest>,
    restored: BTreeMap<String, Result<u64, String>>,
    handed: BTreeMap<String, Result<u64, String>>,
    status: Vec<ServiceReport>,
}

struct Shared {
    mem: Mutex<Memory>,
    image: Arc<Mutex<Sharing>>,
    plan: Mutex<Option<(usize, Hlc, Arc<CombPlan>)>>,
}

pub struct ServicesDuty {
    cfg: Config,
    shared: Arc<Shared>,
}

struct FileOut {
    path: String,
    content: String,
    secret: bool,
    owner: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequest {
    pub cell: CellId,
    pub what: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub kind: Option<BackupKind>,
}

fn svc(
    name: impl Into<String>,
    kind: &str,
    healthy: bool,
    role: impl Into<String>,
    detail: impl Into<String>,
) -> ServiceReport {
    ServiceReport {
        name: name.into(),
        kind: kind.into(),
        healthy,
        role: role.into(),
        detail: detail.into(),
    }
}

fn hash(text: &str) -> u64 {
    fnv(text)
}

pub const POSTGRES_CONTAINERFILE: &str = include_str!("../images/postgres-patroni/Containerfile");

fn tail(text: &str, max: usize) -> String {
    let n = text.chars().count();
    text.chars().skip(n.saturating_sub(max)).collect()
}

fn uses_image(unit: &UnitSpec, image: &str) -> bool {
    unit.unit
        .lines()
        .any(|l| l.trim() == format!("Image={image}"))
}

fn role_text(r: &ClusterRole) -> String {
    match r {
        ClusterRole::Primary => "primary".into(),
        ClusterRole::Restore => "restore".into(),
        ClusterRole::Standby { following } => format!("standby of {following}"),
        ClusterRole::Retire { to } => format!("hand back to {to}"),
    }
}

impl ServicesDuty {
    fn build_image(&self, runner: &Arc<dyn Runner>, image: &str) {
        {
            let mut s = self.shared.image.lock();
            if s.building {
                return;
            }
            s.building = true;
        }
        let runner = runner.clone();
        let sharing = self.shared.image.clone();
        let dir = format!("{}/images/postgres-patroni", self.cfg.data_root);
        let tag = image.to_string();
        tokio::spawn(async move {
            let file = format!("{dir}/Containerfile");
            let built = async {
                runner.exec("mkdir", &["-p", &dir]).await?;
                runner
                    .write(Path::new(&file), POSTGRES_CONTAINERFILE)
                    .await?;
                runner.exec("podman", &["build", "-t", &tag, &dir]).await
            }
            .await;
            let mut s = sharing.lock();
            s.building = false;
            s.error = built.err().map(|e| tail(&e.to_string(), 400));
            if s.error.is_some() {
                s.bad.clear();
            }
        });
    }

    async fn local_images(
        &self,
        node: &dyn NodeHandle,
        runner: &Arc<dyn Runner>,
        units: Vec<UnitSpec>,
        out: &mut DutyOutcome,
    ) -> Vec<UnitSpec> {
        let image = self.cfg.images.postgres.clone();
        if !image.starts_with("localhost/") {
            return units;
        }
        let wants = units.iter().any(|u| uses_image(u, &image));
        self.shared.image.lock().wants = wants;
        if runner
            .exec("podman", &["image", "exists", &image])
            .await
            .is_ok()
        {
            image::keep_archive(
                runner.clone(),
                &self.cfg.data_root,
                &image,
                &self.shared.image,
            );
            return units;
        }
        if !wants {
            return units;
        }
        let building = self.shared.image.lock().building;
        let step = if building {
            Step::Build
        } else {
            image::fetch_step(
                node,
                runner.clone(),
                &self.cfg.data_root,
                &image,
                &self.shared.image,
            )
            .await
        };
        let last = self.shared.image.lock().error.clone();
        let (role, detail) = match step {
            Step::Build => {
                self.build_image(runner, &image);
                (
                    "build",
                    match last {
                        Some(e) => format!("building {image} failed, retrying: {e}"),
                        None => format!("building {image} on this server"),
                    },
                )
            }
            Step::Fetching { from, got, size } => (
                "copy",
                format!(
                    "copying {image} from {from}: {} of {} MB",
                    got >> 20,
                    size.div_ceil(1 << 20)
                ),
            ),
            Step::Loading => (
                "copy",
                format!("loading {image} copied from another server"),
            ),
            Step::Waiting { on } => (
                "wait",
                format!("waiting for {on}, which builds {image} for the cell"),
            ),
            Step::Failed(e) => ("copy", format!("copying {image} failed, trying again: {e}")),
        };
        out.services
            .push(svc("postgres-image", "image", false, role, detail));
        units
            .into_iter()
            .filter(|u| !uses_image(u, &image))
            .collect()
    }

    pub fn new(cfg: Config) -> Self {
        Self {
            cfg,
            shared: Arc::new(Shared {
                mem: Mutex::new(Memory::default()),
                image: Arc::new(Mutex::new(Sharing::default())),
                plan: Mutex::new(None),
            }),
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn plan(&self, state: &CombState) -> Arc<CombPlan> {
        let mut cache = self.shared.plan.lock();
        if let Some((n, last, p)) = cache.as_ref()
            && *n == state.applied
            && *last == state.last
        {
            return p.clone();
        }
        let p = Arc::new(plan::build(state, &self.cfg));
        *cache = Some((state.applied, state.last, p.clone()));
        p
    }

    fn store(&self, node: &dyn NodeHandle) -> Option<Arc<dyn SecretStore>> {
        node.secrets()
            .or_else(|| node.simulated().then(|| simulated_store(&node.cell())))
    }

    fn standby_target(
        &self,
        state: &CombState,
        plan: &CombPlan,
        scope: &str,
        following: &CellId,
        me: &CellId,
    ) -> Option<StandbyTarget> {
        let hosts: Vec<String> = voters(state, following)
            .into_iter()
            .map(|v| v.address)
            .collect();
        if hosts.is_empty() {
            return None;
        }
        Some(StandbyTarget {
            hosts,
            port: plan.pg_port(&self.cfg, scope)?,
            slot: postgres::slot_name(me),
        })
    }

    async fn repos(
        &self,
        store: &dyn SecretStore,
        state: &CombState,
        source: &CellId,
        sc: &str,
    ) -> (Vec<postgres::Repo>, Vec<String>) {
        let mut repos = Vec::new();
        let mut errors = Vec::new();
        let guardians: Vec<CellId> = state
            .cells
            .get(source)
            .map(|c| {
                c.guardians
                    .iter()
                    .map(|g| g.cell.clone())
                    .filter(|g| g != source)
                    .collect()
            })
            .unwrap_or_default();
        for g in guardians {
            match creds::read(store, &path::repo(source, g.as_str())).await {
                Some(d) => match creds::repo_from_record(
                    g.as_str(),
                    sc,
                    &d,
                    self.cfg.backup.guardian_retention_full,
                ) {
                    Some(r) => repos.push(r),
                    None => errors.push(format!(
                        "{sc}: the repository record of guardian {g} is incomplete"
                    )),
                },
                None => errors.push(format!(
                    "{sc}: no credentials yet for the repository in guardian {g}"
                )),
            }
        }
        for x in &self.cfg.extra_repos {
            match creds::extra_repo(store, x, sc).await {
                Ok(r) => repos.push(r),
                Err(e) => errors.push(e),
            }
        }
        (repos, errors)
    }

    #[allow(clippy::too_many_arguments)]
    async fn pg_member_units(
        &self,
        state: &CombState,
        plan: &CombPlan,
        me: &ServerInfo,
        store: &dyn SecretStore,
        running: &BTreeSet<String>,
        units: &mut Vec<UnitSpec>,
        keep: &mut BTreeSet<String>,
        files: &mut Vec<FileOut>,
        errors: &mut Vec<String>,
    ) {
        let cfg = &self.cfg;
        let writers = self.shared.mem.lock().writers.clone();
        let retired = self.shared.mem.lock().retired.clone();
        let mut members: Vec<(Member, CellId, LevelId)> = Vec::new();
        for c in plan.clusters_on(&me.id) {
            let container = postgres::container(&c.scope);
            if let ClusterRole::Retire { .. } = c.role {
                if !running.contains(&container) || retired.contains(&c.scope) {
                    continue;
                }
                keep.insert(container.clone());
            }
            let (Some(port), Some(rest)) = (
                plan.pg_port(cfg, &c.scope),
                plan.patroni_port(cfg, &c.scope),
            ) else {
                continue;
            };
            let dcs = etcd::endpoints(cfg, &voters(state, &c.host));
            let bootstrap = match &c.role {
                ClusterRole::Primary => match (&c.kind, writers.get(&c.scope).cloned().flatten()) {
                    (ClusterKind::Own, Some((g, _))) => self
                        .standby_target(state, plan, &c.scope, &g, &c.host)
                        .map(Bootstrap::Standby)
                        .unwrap_or(Bootstrap::Init),
                    _ => Bootstrap::Init,
                },
                ClusterRole::Restore => Bootstrap::Restore,
                ClusterRole::Standby { following } | ClusterRole::Retire { to: following } => {
                    match self.standby_target(state, plan, &c.scope, following, &c.host) {
                        Some(t) => Bootstrap::Standby(t),
                        None => {
                            errors.push(format!(
                                "{}: cell {following} has no voter to follow",
                                c.scope
                            ));
                            continue;
                        }
                    }
                }
            };
            let slots = self.slots_for(c);
            let standby = match &bootstrap {
                Bootstrap::Standby(t) => Some(t.clone()),
                _ => None,
            };
            let dynamic = postgres::dynamic(cfg, &c.scope, true, standby.as_ref(), &slots);
            members.push((
                Member {
                    scope: c.scope.clone(),
                    name: me.id.clone(),
                    address: me.address.clone(),
                    dcs,
                    port,
                    rest_port: rest,
                    nofailover: false,
                    nosync: false,
                    bootstrap,
                    archive: true,
                    dynamic,
                },
                c.source.clone(),
                c.level.clone(),
            ));
        }
        for r in plan.remotes_on(&me.id) {
            let (Some(port), Some(rest)) = (
                plan.pg_port(cfg, &r.scope),
                plan.patroni_port(cfg, &r.scope),
            ) else {
                continue;
            };
            let dcs = etcd::endpoints(cfg, &voters(state, &r.serving));
            members.push((
                Member {
                    scope: r.scope.clone(),
                    name: me.id.clone(),
                    address: me.address.clone(),
                    dcs,
                    port,
                    rest_port: rest,
                    nofailover: true,
                    nosync: true,
                    bootstrap: Bootstrap::Init,
                    archive: true,
                    dynamic: postgres::dynamic(cfg, &r.scope, true, None, &[]),
                },
                r.source.clone(),
                r.level.clone(),
            ));
        }
        for (m, source, level) in members {
            let Some(pw) = creds::read(store, &path::pg(&source, &level)).await else {
                errors.push(format!(
                    "{}: waiting for the PostgreSQL credentials of cell {source}",
                    m.scope
                ));
                continue;
            };
            let get = |k: &str| pw.get(k).cloned().unwrap_or_default();
            let dir = postgres::host_dir(cfg, &m.scope);
            files.push(FileOut {
                path: format!("{dir}/patroni.yml"),
                content: postgres::patroni_config(
                    &m,
                    &get("superuser"),
                    &get("replication"),
                    &get("rewind"),
                ),
                secret: true,
                owner: Some(postgres::PG_UID),
            });
            let (repos, repo_errors) = self.repos(store, state, &source, &m.scope).await;
            errors.extend(repo_errors);
            let cipher = creds::read(store, &path::backup_key(&source))
                .await
                .and_then(|d| d.get("cipher_pass").cloned());
            match cipher {
                Some(cipher) => {
                    files.push(FileOut {
                        path: format!("{dir}/pgbackrest.conf"),
                        content: postgres::pgbackrest_conf(&m.scope, m.port, &repos, &cipher),
                        secret: true,
                        owner: Some(postgres::PG_UID),
                    });
                    for (i, r) in repos.iter().enumerate() {
                        if let Some(ca) = &r.ca_pem {
                            files.push(FileOut {
                                path: format!("{dir}/repo{}-ca.pem", i + 1),
                                content: ca.clone(),
                                secret: false,
                                owner: Some(postgres::PG_UID),
                            });
                        }
                    }
                }
                None => errors.push(format!(
                    "{}: waiting for the backup key of cell {source}",
                    m.scope
                )),
            }
            units.push(postgres::unit(cfg, &m).render());
        }
    }

    fn slots_for(&self, c: &PgCluster) -> Vec<String> {
        c.followers.iter().map(postgres::slot_name).collect()
    }

    #[allow(clippy::too_many_arguments)]
    async fn plan_units(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        me: &ServerInfo,
        store: Option<&dyn SecretStore>,
        running: &BTreeSet<String>,
        errors: &mut Vec<String>,
    ) -> (Vec<UnitSpec>, BTreeSet<String>, Vec<FileOut>) {
        let cfg = &self.cfg;
        let state = ctx.state;
        let cell = ctx.cell;
        let runner = ctx.node.runner();
        let sim = ctx.node.simulated();
        let mut units = Vec::new();
        let mut keep = BTreeSet::new();
        let mut files = Vec::new();
        let cell_voters = voters(state, cell);
        if plan.etcd.get(cell).is_some_and(|v| v.contains(&me.id)) {
            let has_data = !sim
                && runner
                    .exec("test", &["-d", &format!("{}/member", etcd::data_dir(cfg))])
                    .await
                    .is_ok();
            let mut start = true;
            if !has_data && !running.contains(&etcd::container()) {
                let initial: Vec<(String, String)> = cell_voters
                    .iter()
                    .map(|v| (v.id.to_string(), etcd::peer_url(cfg, v)))
                    .collect();
                let mut env = etcd::bootstrap_env(&initial, etcd::ClusterState::New);
                if !sim {
                    match self
                        .etcd_cluster_from_peers(ctx.node, &cell_voters, me)
                        .await
                    {
                        PeerView::Fresh => {}
                        PeerView::Joined(members) => {
                            env = etcd::bootstrap_env(
                                &etcd::initial_from_members(cfg, me, &members),
                                etcd::ClusterState::Existing,
                            );
                        }
                        PeerView::NotAdded => {
                            errors.push(
                                "etcd: waiting for the cell controller to add this voter".into(),
                            );
                            start = false;
                        }
                    }
                }
                if start {
                    files.push(FileOut {
                        path: etcd::bootstrap_file(cfg),
                        content: env,
                        secret: false,
                        owner: None,
                    });
                }
            } else if running.contains(&etcd::container()) || has_data {
                keep.insert(etcd::container());
            }
            if start {
                units.push(etcd::unit(cfg, cell, me).render());
            }
        }
        if let Some(store) = store {
            self.pg_member_units(
                state, plan, me, store, running, &mut units, &mut keep, &mut files, errors,
            )
            .await;
            if let Some(s3c) = plan.s3.get(cell).filter(|s| s.bundled) {
                let is_server = s3c.servers.contains(&me.id);
                let is_volume = s3c.volumes.contains(&me.id);
                if is_server {
                    match creds::read(store, &path::s3_tls(cell)).await {
                        Some(tls) => {
                            let dir = format!("{}/tls", s3::host_dir(cfg));
                            files.push(FileOut {
                                path: format!("{dir}/s3.crt"),
                                content: tls.get("cert").cloned().unwrap_or_default(),
                                secret: false,
                                owner: None,
                            });
                            files.push(FileOut {
                                path: format!("{dir}/s3.key"),
                                content: tls.get("key").cloned().unwrap_or_default(),
                                secret: false,
                                owner: None,
                            });
                            units.push(s3::server_unit(cfg, cell, me, &cell_voters).render());
                        }
                        None => errors.push(
                            "s3: waiting for the TLS certificate from the cell controller".into(),
                        ),
                    }
                }
                if is_volume {
                    units.push(s3::volume_unit(cfg, cell, me, &cell_voters).render());
                }
                if s3c.sync_from.as_ref() == Some(&me.id) {
                    for g in &s3c.sync_to {
                        let Some(rec) = creds::read(store, &path::repo(cell, g.as_str())).await
                        else {
                            errors
                                .push(format!("s3: no credentials yet for the bucket copy to {g}"));
                            continue;
                        };
                        let Some(endpoint) = creds::s3_endpoint_of(&rec, false) else {
                            continue;
                        };
                        let dir = s3::sync_dir(cfg, g);
                        files.push(FileOut {
                            path: format!("{dir}/replication.toml"),
                            content: s3::replication_toml(
                                &endpoint,
                                rec.get("region").map(String::as_str).unwrap_or("us-east-1"),
                                rec.get("bucket").map(String::as_str).unwrap_or_default(),
                                cell,
                            ),
                            secret: false,
                            owner: None,
                        });
                        files.push(FileOut {
                            path: format!("{dir}/secrets.env"),
                            content: format!(
                                "AWS_ACCESS_KEY_ID={}\nAWS_SECRET_ACCESS_KEY={}\n",
                                rec.get("access_key").cloned().unwrap_or_default(),
                                rec.get("secret_key").cloned().unwrap_or_default()
                            ),
                            secret: true,
                            owner: None,
                        });
                        units.push(s3::sync_unit(cfg, cell, g).render());
                    }
                }
            }
            for q in plan.queues.iter().filter(|q| q.members.contains(&me.id)) {
                let Some(slot) = plan.level_slot(&q.key) else {
                    continue;
                };
                let Some(sec) = creds::read(store, &path::iggy(&q.cell, &q.level)).await else {
                    errors.push(format!("queue {}: waiting for credentials", q.key));
                    continue;
                };
                let members: Vec<ServerInfo> = q
                    .members
                    .iter()
                    .filter_map(|m| state.servers.get(m).cloned())
                    .collect();
                files.push(FileOut {
                    path: iggy::secrets_file(cfg, &q.key),
                    content: iggy::secrets_env(
                        sec.get("root_password")
                            .map(String::as_str)
                            .unwrap_or_default(),
                        sec.get("cluster_secret")
                            .map(String::as_str)
                            .unwrap_or_default(),
                    ),
                    secret: true,
                    owner: None,
                });
                units.push(iggy::unit(cfg, &q.key, me, &members, iggy::ports(cfg, slot)).render());
            }
            if let Some(gc) = plan
                .greptime
                .get(cell)
                .filter(|g| g.servers.contains(&me.id))
            {
                let nodes: Vec<ServerInfo> = gc
                    .servers
                    .iter()
                    .filter_map(|s| state.servers.get(s).cloned())
                    .collect();
                let etcd_eps = etcd::endpoints(cfg, &cell_voters);
                let env = match &gc.storage {
                    GreptimeStore::Local => None,
                    GreptimeStore::ExternalS3 => {
                        match state.cells.get(cell).map(|c| c.s3.clone()) {
                            Some(S3Choice::External {
                                endpoint,
                                region,
                                bucket_prefix,
                                secret_ref,
                            }) => creds::read(store, &secret_ref).await.map(|d| {
                                greptime::s3_env(
                                    &format!("{bucket_prefix}celliary-greptime"),
                                    &format!("/{cell}"),
                                    &endpoint,
                                    &region,
                                    d.get("access_key").map(String::as_str).unwrap_or_default(),
                                    d.get("secret_key").map(String::as_str).unwrap_or_default(),
                                )
                            }),
                            _ => None,
                        }
                    }
                    GreptimeStore::BundledS3 => {
                        creds::read(store, &path::s3_admin(cell)).await.map(|d| {
                            greptime::s3_env(
                                "celliary-greptime",
                                &format!("/{cell}"),
                                &format!("http://127.0.0.1:{}", cfg.ports.s3_http),
                                &cfg.s3_region,
                                d.get("access_key").map(String::as_str).unwrap_or_default(),
                                d.get("secret_key").map(String::as_str).unwrap_or_default(),
                            )
                        })
                    }
                };
                let wants_s3 = gc.storage != GreptimeStore::Local;
                if wants_s3 && env.is_none() {
                    errors.push("greptime: waiting for S3 credentials".into());
                } else {
                    if let Some(env) = env {
                        files.push(FileOut {
                            path: greptime::secrets_file(cfg),
                            content: env,
                            secret: true,
                            owner: None,
                        });
                    }
                    for u in greptime::units(cfg, cell, me, &nodes, &etcd_eps, wants_s3) {
                        units.push(u.render());
                    }
                }
            }
        } else {
            errors.push("no secret store yet: bundled services wait for OpenBao".into());
        }
        if let Some(image) = &self.cfg.images.rivet {
            for c in plan
                .caches
                .iter()
                .filter(|c| c.server.as_ref() == Some(&me.id))
            {
                if let Some(slot) = plan.level_slot(&c.key) {
                    units.push(rivet::unit(cfg, &c.key, image, slot).render());
                }
            }
        }
        (units, keep, files)
    }

    async fn write_files(
        &self,
        runner: &dyn Runner,
        files: &[FileOut],
        sim: bool,
    ) -> (Vec<String>, Vec<String>) {
        let mut errors = Vec::new();
        let mut changed = Vec::new();
        let mut dirs_done: BTreeSet<String> = BTreeSet::new();
        for f in files {
            let h = hash(&f.content);
            if self.shared.mem.lock().files.get(&f.path) == Some(&h) {
                continue;
            }
            if !sim
                && let Some(dir) = Path::new(&f.path)
                    .parent()
                    .map(|d| d.to_string_lossy().to_string())
                && dirs_done.insert(dir.clone())
            {
                let _ = runner.exec("mkdir", &["-p", &dir]).await;
                if f.secret {
                    let _ = runner.exec("chmod", &["700", &dir]).await;
                }
                if let Some(o) = f.owner {
                    let _ = runner.exec("chown", &[&format!("{o}:{o}"), &dir]).await;
                }
            }
            if let Err(e) = runner.write(Path::new(&f.path), &f.content).await {
                errors.push(format!("cannot write {}: {e}", f.path));
                continue;
            }
            if !sim {
                if f.secret {
                    let _ = runner.exec("chmod", &["600", &f.path]).await;
                }
                if let Some(o) = f.owner {
                    let _ = runner.exec("chown", &[&format!("{o}:{o}"), &f.path]).await;
                }
            }
            self.shared.mem.lock().files.insert(f.path.clone(), h);
            changed.push(f.path.clone());
        }
        (errors, changed)
    }

    async fn etcd_cluster_from_peers(
        &self,
        node: &dyn NodeHandle,
        voters: &[ServerInfo],
        me: &ServerInfo,
    ) -> PeerView {
        for v in voters.iter().filter(|v| v.id != me.id) {
            if let Ok(body) = node.call(&v.id, DUTY, "etcd-members", Vec::new()).await
                && let Ok(members) = serde_json::from_slice::<Vec<etcd::Member>>(&body)
                && !members.is_empty()
            {
                let mine = etcd::peer_url(&self.cfg, me);
                return if members.iter().any(|m| m.peer_urls.contains(&mine)) {
                    PeerView::Joined(members)
                } else {
                    PeerView::NotAdded
                };
            }
        }
        PeerView::Fresh
    }

    async fn etcd_members(&self, runner: &dyn Runner) -> Result<Vec<etcd::Member>, String> {
        let health = etcd::etcdctl(&["endpoint", "status", "-w", "json"]);
        let args: Vec<&str> = health.iter().map(String::as_str).collect();
        let out = runner
            .exec("podman", &args)
            .await
            .map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
        let leader = v[0]["Status"]["leader"].as_u64().unwrap_or(0);
        if leader == 0 {
            return Err("etcd has no leader".into());
        }
        let list = etcd::etcdctl(&["member", "list", "-w", "json"]);
        let args: Vec<&str> = list.iter().map(String::as_str).collect();
        let out = runner
            .exec("podman", &args)
            .await
            .map_err(|e| e.to_string())?;
        etcd::parse_members(&out)
    }

    async fn controller_work(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        store: &dyn SecretStore,
        out: &mut DutyOutcome,
    ) {
        let cell = ctx.cell;
        let node = ctx.node;
        if creds::read(store, &path::backup_key(cell)).await.is_none() {
            self.recover_escrow(ctx, store).await;
        }
        out.errors
            .extend(creds::ensure_cell(store, ctx.state, plan, cell).await);
        let now = ctx.now_ms;
        let guardians: Vec<CellId> = ctx
            .state
            .cells
            .get(cell)
            .map(|c| {
                c.guardians
                    .iter()
                    .map(|g| g.cell.clone())
                    .filter(|g| g != cell)
                    .collect()
            })
            .unwrap_or_default();
        let needs = plan::needs_backups(ctx.state, &plan.needs, &self.cfg, cell);
        for g in guardians.iter().filter(|_| needs) {
            let last = self.shared.mem.lock().repo_at.get(g).copied();
            let have = creds::read(store, &path::repo(cell, g.as_str()))
                .await
                .is_some();
            if have && last.is_some_and(|t| now.saturating_sub(t) < self.cfg.backup.escrow_every_ms)
            {
                continue;
            }
            match self
                .call_cell(ctx, g, "repo-credentials", &json!({ "source": cell }))
                .await
            {
                Ok(v) => {
                    let d: Data = serde_json::from_value(v).unwrap_or_default();
                    if !d.is_empty() {
                        if let Err(e) = store.write(&path::repo(cell, g.as_str()), &d).await {
                            out.errors.push(format!("secret store: {e}"));
                        }
                        self.shared.mem.lock().repo_at.insert(g.clone(), now);
                    }
                }
                Err(e) => out
                    .errors
                    .push(format!("guardian {g}: no repository credentials: {e}")),
            }
        }
        let due = self
            .shared
            .mem
            .lock()
            .escrow_at
            .is_none_or(|t| now.saturating_sub(t) >= self.cfg.backup.escrow_every_ms);
        if due && !guardians.is_empty() {
            match creds::subtree(store, cell).await {
                Ok(secrets) => {
                    let mut ok = true;
                    for g in &guardians {
                        if let Err(e) = self
                            .call_cell(
                                ctx,
                                g,
                                "escrow",
                                &json!({ "source": cell, "secrets": secrets }),
                            )
                            .await
                        {
                            ok = false;
                            out.errors.push(format!("guardian {g}: escrow failed: {e}"));
                        }
                    }
                    if ok {
                        self.shared.mem.lock().escrow_at = Some(now);
                    }
                }
                Err(e) => out.errors.push(format!("secret store: {e}")),
            }
        }
        let offsite_due = self
            .shared
            .mem
            .lock()
            .offsite_at
            .is_none_or(|t| now.saturating_sub(t) >= self.cfg.backup.escrow_every_ms);
        if offsite_due && needs && !self.cfg.extra_repos.is_empty() {
            match self.offsite_escrow(ctx.state, cell, store, now).await {
                Ok(()) => self.shared.mem.lock().offsite_at = Some(now),
                Err(e) => out.errors.extend(e),
            }
        }
        let _ = node;
    }

    async fn offsite_escrow(
        &self,
        state: &CombState,
        cell: &CellId,
        store: &dyn SecretStore,
        now: u64,
    ) -> Result<(), Vec<String>> {
        let secrets = creds::subtree(store, cell)
            .await
            .map_err(|e| vec![format!("secret store: {e}")])?;
        let escrow = crate::offsite::seal(state, cell, now, secrets).map_err(|e| vec![e])?;
        let mut errors = Vec::new();
        for repo in &self.cfg.extra_repos {
            let Some(keys) = creds::read(store, &repo.secret_ref).await else {
                errors.push(format!(
                    "extra repository {}: no keys at {}",
                    repo.name, repo.secret_ref
                ));
                continue;
            };
            let (Some(access), Some(secret)) = (keys.get("access_key"), keys.get("secret_key"))
            else {
                errors.push(format!(
                    "extra repository {}: the keys at {} lack access_key or secret_key",
                    repo.name, repo.secret_ref
                ));
                continue;
            };
            if let Err(e) = crate::offsite::upload(repo, access, secret, &escrow).await {
                errors.push(e);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    async fn recover_escrow(&self, ctx: &DutyCtx<'_>, store: &dyn SecretStore) {
        let cell = ctx.cell;
        let guardians: Vec<CellId> = ctx
            .state
            .cells
            .get(cell)
            .map(|c| c.guardians.iter().map(|g| g.cell.clone()).collect())
            .unwrap_or_default();
        for g in guardians.iter().filter(|g| *g != cell) {
            if let Ok(v) = self
                .call_cell(ctx, g, "escrow-get", &json!({ "source": cell }))
                .await
                && let Ok(map) = serde_json::from_value::<BTreeMap<String, Data>>(v)
                && !map.is_empty()
            {
                for (p, d) in map {
                    if p.starts_with(&path::root(cell)) {
                        let _ = store.write(&p, &d).await;
                    }
                }
                return;
            }
        }
    }

    async fn call_cell(
        &self,
        ctx: &DutyCtx<'_>,
        cell: &CellId,
        call: &str,
        body: &Value,
    ) -> Result<Value, String> {
        let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let mut last = format!("cell {cell} has no live voter");
        for v in voters(ctx.state, cell) {
            match ctx.node.call(&v.id, DUTY, call, bytes.clone()).await {
                Ok(b) => return serde_json::from_slice(&b).map_err(|e| e.to_string()),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    async fn sync_podman_secrets(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        store: &dyn SecretStore,
        sim: bool,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        let mut apps: BTreeSet<(LevelId, AppId)> = BTreeSet::new();
        for a in ctx.placement.on_server(ctx.server) {
            apps.insert((a.level.clone(), a.app.clone()));
        }
        let runner = ctx.node.runner();
        for (level, app) in apps {
            let c = connect::for_app(plan, ctx.state, &self.cfg, ctx.cell, &level, &app);
            let mut seen = BTreeSet::new();
            for s in c.secrets {
                if !seen.insert(s.podman.clone()) {
                    continue;
                }
                let Some(value) = creds::read(store, &s.store_path)
                    .await
                    .and_then(|d| d.get(&s.field).cloned())
                else {
                    errors.push(format!(
                        "{level}/{app}: secret {} is not in the store yet",
                        s.store_path
                    ));
                    continue;
                };
                let h = hash(&value);
                if self.shared.mem.lock().podman_secrets.get(&s.podman) == Some(&h) {
                    continue;
                }
                if !sim {
                    let tmp_dir = format!("{}/tmp", self.cfg.data_root);
                    let tmp = format!("{tmp_dir}/{}", s.podman);
                    let _ = runner.exec("mkdir", &["-p", &tmp_dir]).await;
                    let _ = runner.exec("chmod", &["700", &tmp_dir]).await;
                    if let Err(e) = runner.write(Path::new(&tmp), &value).await {
                        errors.push(format!("podman secret {}: {e}", s.podman));
                        continue;
                    }
                    let r = runner
                        .exec(
                            "podman",
                            &[
                                "secret",
                                "create",
                                "--replace",
                                "--label",
                                "celliary.system=services",
                                &s.podman,
                                &tmp,
                            ],
                        )
                        .await;
                    let _ = runner.exec("rm", &["-f", &tmp]).await;
                    if let Err(e) = r {
                        errors.push(format!("podman secret {}: {e}", s.podman));
                        continue;
                    }
                }
                self.shared.mem.lock().podman_secrets.insert(s.podman, h);
            }
        }
        errors
    }

    async fn pg_runtime(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        store: &dyn SecretStore,
        out: &mut DutyOutcome,
    ) {
        let cfg = &self.cfg;
        let runner = ctx.node.runner();
        let me = ctx.server;
        for c in plan.clusters_on(me) {
            let Some(rest) = plan.patroni_port(cfg, &c.scope) else {
                continue;
            };
            let Some(port) = plan.pg_port(cfg, &c.scope) else {
                continue;
            };
            let name = format!("postgresql/{}", c.scope);
            let status = match http::get_json(&http::patroni(rest, "/patroni")).await {
                Ok((_, v)) => postgres::parse_patroni(&v),
                Err(e) => {
                    if matches!(c.role, ClusterRole::Retire { .. }) {
                        continue;
                    }
                    out.services
                        .push(svc(&name, "postgresql", false, role_text(&c.role), e));
                    continue;
                }
            };
            let mut detail = format!(
                "{} {}, timeline {}",
                status.role,
                status.state,
                status.timeline.unwrap_or(0)
            );
            if status.is_leader() {
                match self.leader_config(ctx, plan, c, rest, &status).await {
                    Ok(Some(note)) => detail.push_str(&format!("; {note}")),
                    Ok(None) => {}
                    Err(e) => out.errors.push(format!("{}: {e}", c.scope)),
                }
            }
            if let ClusterRole::Retire { to } = &c.role
                && !status.is_writer()
                && let Ok(v) = self
                    .call_cell(ctx, to, "pg-status", &json!({ "scope": c.scope }))
                    .await
                && v["writer"].as_bool() == Some(true)
            {
                self.shared.mem.lock().retired.insert(c.scope.clone());
                detail.push_str("; handed back, stopping");
            }
            if status.is_writer() {
                out.errors
                    .extend(self.ensure_databases(&*runner, store, c, port).await);
                self.schedule_pg_jobs(ctx, plan, c, store).await;
            }
            out.services.push(svc(
                name,
                "postgresql",
                status.state == "running" || status.state == "streaming",
                status.role.clone(),
                detail,
            ));
        }
        for r in plan.remotes_on(me) {
            let Some(rest) = plan.patroni_port(cfg, &r.scope) else {
                continue;
            };
            let (healthy, detail) = match http::get_json(&http::patroni(rest, "/patroni")).await {
                Ok((_, v)) => {
                    let s = postgres::parse_patroni(&v);
                    (
                        s.state == "running" || s.state == "streaming",
                        format!("local-read replica, {} {}", s.role, s.state),
                    )
                }
                Err(e) => (false, e),
            };
            out.services.push(svc(
                format!("postgresql/{}", r.scope),
                "postgresql",
                healthy,
                "nofailover",
                detail,
            ));
        }
    }

    async fn leader_config(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        c: &PgCluster,
        rest: u16,
        status: &MemberStatus,
    ) -> Result<Option<String>, String> {
        let (_, current) = http::get_json(&http::patroni(rest, "/config")).await?;
        let mut note = None;
        let following: Option<CellId> = match &c.role {
            ClusterRole::Primary | ClusterRole::Restore => {
                if c.kind == ClusterKind::Own {
                    let mut writer: Option<(CellId, u64)> = None;
                    let mut unknown = false;
                    for other in plan
                        .clusters
                        .iter()
                        .filter(|o| o.scope == c.scope && o.host != c.host)
                    {
                        match self
                            .call_cell(ctx, &other.host, "pg-status", &json!({ "scope": c.scope }))
                            .await
                        {
                            Ok(v) if v["writer"].as_bool() == Some(true) => {
                                writer = Some((other.host.clone(), v["lsn"].as_u64().unwrap_or(0)));
                            }
                            Ok(v)
                                if v["running"].as_bool() == Some(true) && !status.is_writer() =>
                            {
                                let lsn = v["lsn"].as_u64().unwrap_or(0);
                                let (_, me) =
                                    http::get_json(&http::patroni(rest, "/patroni")).await?;
                                let mine = me["xlog"]["replayed_location"].as_u64().unwrap_or(0);
                                if mine < lsn {
                                    unknown = true;
                                    note = Some(format!(
                                        "catching up with {} before promotion",
                                        other.host
                                    ));
                                }
                            }
                            Ok(_) => {}
                            Err(_) if !status.is_writer() => unknown = true,
                            Err(_) => {}
                        }
                    }
                    self.shared
                        .mem
                        .lock()
                        .writers
                        .insert(c.scope.clone(), writer.clone());
                    match writer {
                        Some((g, _)) => {
                            note = Some(format!("waiting for guardian {g} to hand back"));
                            Some(g)
                        }
                        None if unknown && !status.is_writer() => {
                            return Ok(Some(note.unwrap_or_else(|| {
                                "waiting to reach the guardians before promotion".into()
                            })));
                        }
                        None => None,
                    }
                } else {
                    None
                }
            }
            ClusterRole::Standby { following } | ClusterRole::Retire { to: following } => {
                Some(following.clone())
            }
        };
        let target = match &following {
            Some(f) => match self.standby_target(ctx.state, plan, &c.scope, f, &c.host) {
                Some(t) => Some(t),
                None => return Ok(Some(format!("cell {f} has no voter to follow"))),
            },
            None => None,
        };
        let desired = postgres::dynamic(
            &self.cfg,
            &c.scope,
            true,
            target.as_ref(),
            &self.slots_for(c),
        );
        if let Some(patch) = postgres::config_diff(&current, &desired) {
            let (st, body) =
                http::send_json("PATCH", &http::patroni(rest, "/config"), &patch).await?;
            if st >= 300 {
                return Err(format!(
                    "Patroni refused the configuration: HTTP {st}: {body}"
                ));
            }
            note = Some(
                match (
                    &following,
                    current.get("standby_cluster").is_some_and(|v| !v.is_null()),
                ) {
                    (None, true) => "promoted".to_string(),
                    (Some(f), false) => format!("demoted to follow {f}"),
                    _ => "configuration updated".to_string(),
                },
            );
        }
        Ok(note)
    }

    async fn ensure_databases(
        &self,
        runner: &dyn Runner,
        store: &dyn SecretStore,
        c: &PgCluster,
        port: u16,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        for db in &c.databases {
            let Some(pw) = creds::read(store, &path::db(&db.home, &db.level, &db.app, &db.name))
                .await
                .and_then(|d| d.get("password").cloned())
            else {
                errors.push(format!(
                    "{}: waiting for the password of {}",
                    c.scope, db.ident
                ));
                continue;
            };
            let key = format!("{}/{}", c.scope, db.ident);
            let h = hash(&pw);
            if self.shared.mem.lock().roles.get(&key) != Some(&h) {
                let mut salt = [0u8; 16];
                let _ = getrandom::fill(&mut salt);
                let verifier = postgres::scram_verifier(&pw, &salt, 4096);
                let args = postgres::psql_at(
                    &c.scope,
                    port,
                    "postgres",
                    &postgres::role_sql(&db.ident, &verifier),
                );
                let a: Vec<&str> = args.iter().map(String::as_str).collect();
                match runner.exec("podman", &a).await {
                    Ok(_) => {
                        self.shared.mem.lock().roles.insert(key.clone(), h);
                    }
                    Err(e) => {
                        errors.push(format!("{}: role {}: {e}", c.scope, db.ident));
                        continue;
                    }
                }
            }
            if self.shared.mem.lock().databases.contains(&key) {
                continue;
            }
            let check = postgres::psql_at(
                &c.scope,
                port,
                "postgres",
                &postgres::database_exists_sql(&db.ident),
            );
            let a: Vec<&str> = check.iter().map(String::as_str).collect();
            let exists = match runner.exec("podman", &a).await {
                Ok(o) => o.trim() == "1",
                Err(e) => {
                    errors.push(format!("{}: {e}", c.scope));
                    continue;
                }
            };
            if !exists {
                let create = postgres::psql_at(
                    &c.scope,
                    port,
                    "postgres",
                    &postgres::create_database_sql(&db.ident, &db.ident),
                );
                let a: Vec<&str> = create.iter().map(String::as_str).collect();
                if let Err(e) = runner.exec("podman", &a).await {
                    errors.push(format!("{}: database {}: {e}", c.scope, db.ident));
                    continue;
                }
            }
            let lock = postgres::psql_at(
                &c.scope,
                port,
                "postgres",
                &postgres::lock_database_sql(&db.ident, &db.ident),
            );
            let a: Vec<&str> = lock.iter().map(String::as_str).collect();
            if runner.exec("podman", &a).await.is_ok() {
                self.shared.mem.lock().databases.insert(key);
            }
        }
        errors
    }

    async fn schedule_pg_jobs(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        c: &PgCluster,
        store: &dyn SecretStore,
    ) {
        let (repos, _) = self.repos(store, ctx.state, &c.source, &c.scope).await;
        if repos.is_empty() {
            return;
        }
        let runner = ctx.node.runner();
        let shared = self.shared.clone();
        let policy = self.cfg.backup;
        let scope_name = c.scope.clone();
        let job = format!("pg/{scope_name}");
        if !shared.mem.lock().busy.insert(job.clone()) {
            return;
        }
        let source = c.source.clone();
        let service = backup::pg_service(&c.level);
        let now = ctx.now_ms;
        let restores: Vec<Option<RestoreRecord>> = repos
            .iter()
            .map(|r| {
                ctx.state
                    .restores
                    .get(&backup_key(&source, &service, &r.id))
                    .cloned()
            })
            .collect();
        let dbs: Vec<String> = c.databases.iter().map(|d| d.ident.clone()).collect();
        let image = self.cfg.images.postgres.clone();
        let host_dir = postgres::host_dir(&self.cfg, &c.scope);
        let first_stanza = !shared.mem.lock().stanzas.contains(&scope_name);
        let forced = shared.mem.lock().forced.remove(&scope_name);
        let _ = plan;
        tokio::spawn(async move {
            let mut drafts = Vec::new();
            let run = |args: Vec<String>| {
                let runner = runner.clone();
                async move {
                    let a: Vec<&str> = args.iter().map(String::as_str).collect();
                    runner.exec("podman", &a).await.map_err(|e| e.to_string())
                }
            };
            if first_stanza {
                match run(postgres::pgbackrest(&scope_name, &["stanza-create"])).await {
                    Ok(_) => {
                        shared.mem.lock().stanzas.insert(scope_name.clone());
                    }
                    Err(e) => {
                        drafts.push(Draft::new(Action::BackupDone {
                            cell: source.clone(),
                            service: service.clone(),
                            repo: repos[0].id.clone(),
                            kind: BackupKind::Full,
                            ok: false,
                            size_bytes: 0,
                            duration_ms: 0,
                            detail: format!("stanza-create failed: {}", truncate(&e)),
                        }));
                        let mut m = shared.mem.lock();
                        m.done.extend(drafts);
                        m.busy.remove(&job);
                        return;
                    }
                }
            }
            let info = run(postgres::pgbackrest(
                &scope_name,
                &["info", "--output=json"],
            ))
            .await
            .ok()
            .and_then(|o| backup::parse_info(&o, &scope_name).ok())
            .unwrap_or_default();
            for (i, repo) in repos.iter().enumerate() {
                let n = (i + 1) as u64;
                let h = info.get(&n).cloned().unwrap_or_default();
                let asked = forced
                    .as_ref()
                    .filter(|f| f.repo.as_ref().is_none_or(|r| r == &repo.id));
                let asked_backup = asked
                    .filter(|f| f.what == "backup")
                    .map(|f| f.kind.unwrap_or(BackupKind::Full));
                let asked_restore = asked.is_some_and(|f| f.what == "restore-check");
                if let Some(kind) = asked_backup.or_else(|| backup::due(now, &h, &policy)) {
                    let started = std::time::Instant::now();
                    let res = run(postgres::pgbackrest(
                        &scope_name,
                        &[
                            &format!("--repo={n}"),
                            &format!("--type={}", backup::kind_arg(kind)),
                            "backup",
                        ],
                    ))
                    .await;
                    let after = run(postgres::pgbackrest(
                        &scope_name,
                        &["info", "--output=json", &format!("--repo={n}")],
                    ))
                    .await
                    .ok()
                    .and_then(|o| backup::parse_info(&o, &scope_name).ok())
                    .and_then(|m| m.get(&n).cloned())
                    .unwrap_or_default();
                    drafts.push(Draft::new(Action::BackupDone {
                        cell: source.clone(),
                        service: service.clone(),
                        repo: repo.id.clone(),
                        kind,
                        ok: res.is_ok(),
                        size_bytes: after.last_size,
                        duration_ms: started.elapsed().as_millis() as u64,
                        detail: match &res {
                            Ok(_) => format!(
                                "pgbackrest {} backup {}",
                                backup::kind_arg(kind),
                                after.last_label.unwrap_or_default()
                            ),
                            Err(e) => truncate(e),
                        },
                    }));
                }
                if (asked_restore || backup::restore_due(now, restores[i].as_ref(), &policy))
                    && (h.last_full_ms.is_some() || asked_backup.is_some())
                {
                    let started = std::time::Instant::now();
                    let script = postgres::restore_check_script(&scope_name, n as usize, &dbs);
                    let name = naming::container(&["restore", &scope_name, &n.to_string()]);
                    let args = vec![
                        "run".to_string(),
                        "--rm".into(),
                        "--name".into(),
                        name,
                        "--network=host".into(),
                        "--user=postgres".into(),
                        "--entrypoint=/bin/sh".into(),
                        format!("--volume={host_dir}:{}:ro,Z", postgres::CONF_DIR),
                        image.clone(),
                        "-c".into(),
                        script,
                    ];
                    let res = run(args).await;
                    let (ok, detail) = match &res {
                        Ok(o) => {
                            let r = postgres::parse_restore_output(o);
                            let missing: Vec<&String> = r
                                .tables
                                .iter()
                                .filter(|(_, n)| n == "missing")
                                .map(|(d, _)| d)
                                .collect();
                            (
                                r.databases > 0 && missing.is_empty(),
                                format!(
                                    "restored {} into a scratch container: {} databases, tables per app database: {}",
                                    if r.label.is_empty() {
                                        "the latest backup".to_string()
                                    } else {
                                        r.label.clone()
                                    },
                                    r.databases,
                                    r.tables
                                        .iter()
                                        .map(|(d, n)| format!("{d}={n}"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ),
                            )
                        }
                        Err(e) => (false, truncate(e)),
                    };
                    drafts.push(Draft::new(Action::RestoreChecked {
                        cell: source.clone(),
                        service: service.clone(),
                        repo: repo.id.clone(),
                        ok,
                        duration_ms: started.elapsed().as_millis() as u64,
                        detail,
                    }));
                }
            }
            let mut m = shared.mem.lock();
            m.done.extend(drafts);
            m.busy.remove(&job);
        });
    }

    async fn s3_runtime(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        store: &dyn SecretStore,
        out: &mut DutyOutcome,
    ) {
        let cfg = &self.cfg;
        let cell = ctx.cell;
        let Some(s3c) = plan.s3.get(cell) else { return };
        if !s3c.bundled {
            if !ctx.controller {
                return;
            }
            let Some(S3Choice::External {
                endpoint,
                region,
                bucket_prefix,
                secret_ref,
            }) = ctx.state.cells.get(cell).map(|c| c.s3.clone())
            else {
                return;
            };
            let (healthy, detail) = match creds::read(store, &secret_ref).await {
                Some(d) => match s3::Client::new(
                    &endpoint,
                    &region,
                    d.get("access_key").map(String::as_str).unwrap_or_default(),
                    d.get("secret_key").map(String::as_str).unwrap_or_default(),
                    None,
                    true,
                ) {
                    Ok(client) => match client.list_buckets().await {
                        Ok(list) => {
                            let mut made = 0;
                            for b in &s3c.buckets {
                                let name = format!("{bucket_prefix}{}", b.bucket);
                                if !list.contains(&name)
                                    && client.create_bucket(&name).await.is_ok()
                                {
                                    made += 1;
                                }
                            }
                            (
                                true,
                                format!(
                                    "external S3 {endpoint} answers: {} buckets, {made} created",
                                    list.len()
                                ),
                            )
                        }
                        Err(e) => (false, format!("external S3 {endpoint}: {e}")),
                    },
                    Err(e) => (false, e),
                },
                None => match s3::probe(&endpoint, None).await {
                    Ok(st) => (
                        false,
                        format!(
                            "external S3 {endpoint} answers HTTP {st}, but no credentials at {secret_ref}"
                        ),
                    ),
                    Err(e) => (false, e),
                },
            };
            out.services
                .push(svc("s3", "s3-external", healthy, "external", detail));
            return;
        }
        let v = voters(ctx.state, cell);
        let admin_host = ranked(&v, "s3-admin").first().map(|s| s.id.clone());
        if !s3c.servers.contains(ctx.server) {
            if s3c.volumes.contains(ctx.server) {
                out.services
                    .push(svc("s3", "seaweedfs", true, "volume", "volume server"));
            }
            return;
        }
        let local = format!("http://127.0.0.1:{}", cfg.ports.s3_http);
        let mut detail = String::from("master, volume, filer and S3 gateway");
        let mut healthy = s3::probe(&format!("{local}/healthz"), None).await.is_ok();
        if admin_host.as_ref() == Some(ctx.server) && healthy {
            let Some(admin) = creds::read(store, &path::s3_admin(cell)).await else {
                return;
            };
            let mut ids = vec![s3::Identity {
                name: s3::ADMIN.into(),
                access_key: admin.get("access_key").cloned().unwrap_or_default(),
                secret_key: admin.get("secret_key").cloned().unwrap_or_default(),
                buckets: None,
            }];
            for (home, level, app) in &s3c.apps {
                if let Some(d) = creds::read(store, &path::s3_app(home, level, app)).await {
                    let buckets: Vec<String> = s3c
                        .buckets
                        .iter()
                        .filter(|b| &b.home == home && &b.level == level && &b.app == app)
                        .map(|b| b.bucket.clone())
                        .collect();
                    ids.push(s3::Identity {
                        name: format!("app-{home}-{level}-{app}"),
                        access_key: d.get("access_key").cloned().unwrap_or_default(),
                        secret_key: d.get("secret_key").cloned().unwrap_or_default(),
                        buckets: Some(buckets),
                    });
                }
            }
            for g in &s3c.guarded {
                if let Some(d) = creds::read(store, &path::s3_guard(cell, g)).await {
                    ids.push(s3::Identity {
                        name: format!("guard-{g}"),
                        access_key: d.get("access_key").cloned().unwrap_or_default(),
                        secret_key: d.get("secret_key").cloned().unwrap_or_default(),
                        buckets: Some(vec![naming::backup_bucket(g)]),
                    });
                }
            }
            let text = s3::identities_json(&ids);
            let h = hash(&text);
            if self.shared.mem.lock().identities != Some(h) {
                match s3::upload_identities(
                    &format!("http://127.0.0.1:{}", cfg.ports.s3_filer),
                    &text,
                )
                .await
                {
                    Ok(()) => self.shared.mem.lock().identities = Some(h),
                    Err(e) => out.errors.push(format!("s3 identities: {e}")),
                }
            }
            let mut wanted: Vec<String> = s3c.buckets.iter().map(|b| b.bucket.clone()).collect();
            wanted.extend(s3c.guarded.iter().map(naming::backup_bucket));
            if plan
                .greptime
                .get(cell)
                .is_some_and(|g| g.storage == GreptimeStore::BundledS3)
            {
                wanted.push("celliary-greptime".into());
            }
            let missing: Vec<String> = {
                let m = self.shared.mem.lock();
                wanted
                    .into_iter()
                    .filter(|b| !m.buckets.contains(b))
                    .collect()
            };
            if !missing.is_empty() {
                match s3::Client::new(
                    &local,
                    &cfg.s3_region,
                    admin
                        .get("access_key")
                        .map(String::as_str)
                        .unwrap_or_default(),
                    admin
                        .get("secret_key")
                        .map(String::as_str)
                        .unwrap_or_default(),
                    None,
                    true,
                ) {
                    Ok(client) => {
                        for b in missing {
                            match client.create_bucket(&b).await {
                                Ok(()) => {
                                    self.shared.mem.lock().buckets.insert(b);
                                }
                                Err(e) => out.errors.push(format!("s3: {e}")),
                            }
                        }
                    }
                    Err(e) => out.errors.push(format!("s3: {e}")),
                }
            }
            let n = self.shared.mem.lock().buckets.len();
            detail.push_str(&format!("; {} identities, {n} buckets", ids.len()));
            for b in s3c.buckets.iter().filter(|b| &b.home != cell) {
                let known = self.shared.mem.lock().restored.get(&b.bucket).cloned();
                match known {
                    Some(Ok(n)) => {
                        detail.push_str(&format!(
                            "; {} taken over from the copy of {} ({n} objects copied)",
                            b.bucket, b.home
                        ));
                        continue;
                    }
                    Some(Err(e)) => {
                        out.errors
                            .push(format!("s3: taking over {}: {e}", b.bucket));
                        self.shared.mem.lock().restored.remove(&b.bucket);
                    }
                    None => {}
                }
                let job = format!("takeover/{}", b.bucket);
                if !self.shared.mem.lock().busy.insert(job.clone()) {
                    continue;
                }
                let shared = self.shared.clone();
                let filer = format!("http://127.0.0.1:{}", cfg.ports.s3_filer);
                let from = s3::takeover_source(&b.home, &b.bucket);
                let bucket = b.bucket.clone();
                tokio::spawn(async move {
                    let marker = s3::takeover_marker(&bucket);
                    let r = async {
                        if s3::filer_exists(&filer, &marker).await? {
                            return Ok(0);
                        }
                        let n = s3::filer_copy_tree(&filer, &from, &format!("/buckets/{bucket}"))
                            .await?;
                        s3::filer_put(&filer, &marker, &from).await?;
                        Ok::<u64, String>(n)
                    }
                    .await;
                    let mut m = shared.mem.lock();
                    m.busy.remove(&job);
                    m.restored.insert(bucket, r);
                });
            }
            self.hand_back_buckets(ctx, plan, store, &mut detail, out)
                .await;
        }
        if !healthy {
            detail = format!("S3 gateway on {local} does not answer");
        }
        if s3c.sync_from.as_ref() == Some(ctx.server) {
            for g in &s3c.sync_to {
                let up = self.running_up(ctx, &s3::sync_container(g)).await;
                healthy &= up;
                detail.push_str(&format!(
                    "; copy to {g} {}",
                    if up { "running" } else { "down" }
                ));
                if up {
                    self.sync_mark(ctx, g, out);
                }
            }
        }
        out.services
            .push(svc("s3", "seaweedfs", healthy, "server", detail));
    }

    async fn hand_back_buckets(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        store: &dyn SecretStore,
        detail: &mut String,
        out: &mut DutyOutcome,
    ) {
        let cfg = &self.cfg;
        let filer = format!("http://127.0.0.1:{}", cfg.ports.s3_filer);
        let served: BTreeSet<String> = plan
            .s3
            .get(ctx.cell)
            .map(|s| s.buckets.iter().map(|b| b.bucket.clone()).collect())
            .unwrap_or_default();
        let markers = match s3::filer_list_files(&filer, s3::TAKEOVER_MARKERS).await {
            Ok(m) => m,
            Err(e) => {
                out.errors.push(format!("s3: takeover markers: {e}"));
                return;
            }
        };
        for m in markers.into_iter().filter(|m| !served.contains(&m.key)) {
            let bucket = m.key;
            let known = self.shared.mem.lock().handed.remove(&bucket);
            match known {
                Some(Ok(n)) => {
                    detail.push_str(&format!("; {bucket} handed back ({n} objects copied)"));
                    continue;
                }
                Some(Err(e)) => out.errors.push(format!("s3: handing {bucket} back: {e}")),
                None => {}
            }
            let job = format!("handback/{bucket}");
            if self.shared.mem.lock().busy.contains(&job) {
                detail.push_str(&format!("; handing {bucket} back"));
                continue;
            }
            let marker = match s3::filer_get(&filer, &s3::takeover_marker(&bucket)).await {
                Ok(b) => String::from_utf8_lossy(&b).to_string(),
                Err(e) => {
                    out.errors.push(format!("s3: marker of {bucket}: {e}"));
                    continue;
                }
            };
            let Some(home) = s3::takeover_home(&marker) else {
                out.errors
                    .push(format!("s3: marker of {bucket} names no home cell"));
                continue;
            };
            let Some(hc) = plan.s3.get(&home).filter(|h| h.bundled) else {
                continue;
            };
            let Some(owner) = hc
                .buckets
                .iter()
                .find(|b| b.bucket == bucket && b.home == home)
                .cloned()
            else {
                continue;
            };
            let Some(address) = hc
                .servers
                .iter()
                .find_map(|s| ctx.state.servers.get(s))
                .map(|s| s.address.clone())
            else {
                continue;
            };
            let Some(keys) =
                creds::read(store, &path::s3_app(&home, &owner.level, &owner.app)).await
            else {
                out.errors.push(format!(
                    "s3: no escrowed keys of {}/{} to hand {bucket} back to {home}",
                    owner.level, owner.app
                ));
                continue;
            };
            let ca = creds::read(store, &path::s3_tls(&home))
                .await
                .and_then(|t| t.get("ca").cloned());
            let client = match s3::Client::new(
                &format!("https://{address}:{}", cfg.ports.s3_https),
                &cfg.s3_region,
                keys.get("access_key")
                    .map(String::as_str)
                    .unwrap_or_default(),
                keys.get("secret_key")
                    .map(String::as_str)
                    .unwrap_or_default(),
                ca.as_deref(),
                true,
            ) {
                Ok(c) => c,
                Err(e) => {
                    out.errors.push(format!("s3: handing {bucket} back: {e}"));
                    continue;
                }
            };
            self.shared.mem.lock().busy.insert(job.clone());
            detail.push_str(&format!("; handing {bucket} back to {home}"));
            let shared = self.shared.clone();
            let filer = filer.clone();
            let guardian = ctx.cell.clone();
            tokio::spawn(async move {
                let r = async {
                    let n = s3::hand_back(&filer, &bucket, &client).await?;
                    s3::filer_delete_tree(&filer, &format!("/buckets/{bucket}")).await?;
                    s3::filer_delete_tree(&filer, &s3::takeover_marker(&bucket)).await?;
                    Ok::<u64, String>(n)
                }
                .await;
                let mut m = shared.mem.lock();
                m.busy.remove(&job);
                if let Ok(n) = &r {
                    m.buckets.remove(&bucket);
                    m.restored.remove(&bucket);
                    m.done.push(Draft::new(Action::BucketHandback {
                        cell: home,
                        guardian,
                        bucket: bucket.clone(),
                        objects: *n,
                    }));
                }
                m.handed.insert(bucket, r);
            });
        }
    }

    fn sync_mark(&self, ctx: &DutyCtx<'_>, g: &CellId, out: &mut DutyOutcome) {
        let key = backup_key(ctx.cell, backup::S3_SERVICE, g.as_str());
        let fresh = ctx.state.backups_ok.get(&key).is_some_and(|r| {
            ctx.now_ms.saturating_sub(r.at.wall_ms) < self.cfg.backup.diff_every_ms
        });
        if !fresh {
            out.drafts.push(Draft::new(Action::BackupDone {
                cell: ctx.cell.clone(),
                service: backup::S3_SERVICE.into(),
                repo: g.to_string(),
                kind: BackupKind::Sync,
                ok: true,
                size_bytes: 0,
                duration_ms: 0,
                detail: "buckets copy continuously with weed filer.backup".into(),
            }));
        }
    }

    async fn running_up(&self, ctx: &DutyCtx<'_>, name: &str) -> bool {
        ctx.node
            .runner()
            .running()
            .await
            .map(|l| l.iter().any(|r| r.name == name && r.up))
            .unwrap_or(false)
    }

    async fn iggy_runtime(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        store: &dyn SecretStore,
        out: &mut DutyOutcome,
    ) {
        for q in plan
            .queues
            .iter()
            .filter(|q| q.members.contains(ctx.server))
        {
            let Some(slot) = plan.level_slot(&q.key) else {
                continue;
            };
            let p = iggy::ports(&self.cfg, slot);
            let base = format!("http://127.0.0.1:{}", p.http);
            let mut client = match iggy::Client::new(&base) {
                Ok(c) => c,
                Err(e) => {
                    out.errors.push(e);
                    continue;
                }
            };
            let up = client.ping().await.is_ok_and(|s| s == 200);
            let mut detail = format!(
                "{} of {} requested replicas placed",
                q.members.len(),
                q.requested
            );
            if up && q.members.first() == Some(ctx.server) {
                let Some(sec) = creds::read(store, &path::iggy(&q.cell, &q.level)).await else {
                    continue;
                };
                let root = sec.get("root_password").cloned().unwrap_or_default();
                match client.login(iggy::ROOT, &root).await {
                    Ok(()) => {
                        for aq in &q.queues {
                            let stream = naming::stream_name(&aq.home, &aq.app);
                            let key = format!("{}/{stream}/{}", q.key, aq.name);
                            if self.shared.mem.lock().iggy.contains(&key) {
                                continue;
                            }
                            let pw = creds::read(store, &path::queue(&aq.home, &aq.level, &aq.app))
                                .await
                                .and_then(|d| d.get("password").cloned());
                            let r = async {
                                client.ensure_stream(&stream).await?;
                                client.ensure_topic(&stream, &aq.name, 1).await?;
                                if let Some(pw) = &pw {
                                    client
                                        .ensure_user(
                                            &iggy::user_name(&aq.home, &aq.app),
                                            pw,
                                            &stream,
                                        )
                                        .await?;
                                }
                                Ok::<(), String>(())
                            }
                            .await;
                            match r {
                                Ok(()) => {
                                    self.shared.mem.lock().iggy.insert(key);
                                }
                                Err(e) => out.errors.push(format!("queue {}: {e}", q.key)),
                            }
                        }
                    }
                    Err(e) => out.errors.push(format!("queue {}: {e}", q.key)),
                }
            }
            if !up {
                detail = format!("Iggy on {base} does not answer");
            }
            out.services.push(svc(
                format!("queue/{}", q.level),
                "iggy",
                up,
                "replica",
                detail,
            ));
        }
    }

    async fn greptime_runtime(
        &self,
        ctx: &DutyCtx<'_>,
        plan: &CombPlan,
        store: &dyn SecretStore,
        out: &mut DutyOutcome,
    ) {
        let Some(gc) = plan.greptime.get(ctx.cell) else {
            return;
        };
        if !gc.servers.contains(ctx.server) {
            return;
        }
        let base = format!("http://127.0.0.1:{}", self.cfg.ports.greptime_http);
        let up = s3::probe(&format!("{base}/health"), None)
            .await
            .is_ok_and(|s| s == 200);
        out.services.push(svc(
            "greptime",
            "greptimedb",
            up,
            "metasrv+datanode+frontend",
            format!(
                "storage {:?}; region failover is off because it needs a remote WAL",
                gc.storage
            ),
        ));
        if !up || gc.servers.first() != Some(ctx.server) {
            return;
        }
        let guardians: Vec<CellId> = ctx
            .state
            .cells
            .get(ctx.cell)
            .map(|c| {
                c.guardians
                    .iter()
                    .map(|g| g.cell.clone())
                    .filter(|g| g != ctx.cell)
                    .collect()
            })
            .unwrap_or_default();
        for g in guardians {
            let key = backup_key(ctx.cell, backup::LOGS_SERVICE, g.as_str());
            let last = ctx.state.backups_ok.get(&key).map(|r| r.at.wall_ms);
            if last
                .is_some_and(|t| ctx.now_ms.saturating_sub(t) < self.cfg.greptime.export_every_ms)
            {
                continue;
            }
            let Some(rec) = creds::read(store, &path::repo(ctx.cell, g.as_str())).await else {
                continue;
            };
            let job = format!("logs/{g}");
            if !self.shared.mem.lock().busy.insert(job.clone()) {
                continue;
            }
            let from = last.unwrap_or(ctx.now_ms.saturating_sub(self.cfg.greptime.export_every_ms));
            let to = ctx.now_ms;
            let (y, m, d, _, _, _) = s3::civil(to);
            let sql = greptime::export_sql(
                &self.cfg.greptime.database,
                rec.get("bucket").map(String::as_str).unwrap_or_default(),
                &format!("greptime/{y:04}-{m:02}-{d:02}"),
                from,
                to,
                &creds::s3_endpoint_of(&rec, false).unwrap_or_default(),
                rec.get("region").map(String::as_str).unwrap_or("us-east-1"),
                rec.get("access_key")
                    .map(String::as_str)
                    .unwrap_or_default(),
                rec.get("secret_key")
                    .map(String::as_str)
                    .unwrap_or_default(),
            );
            let shared = self.shared.clone();
            let cell = ctx.cell.clone();
            let db = self.cfg.greptime.database.clone();
            let base = base.clone();
            tokio::spawn(async move {
                let started = std::time::Instant::now();
                let create = format!("CREATE DATABASE IF NOT EXISTS \"{db}\"");
                let r = match greptime::sql(&base, "public", &create).await {
                    Ok(_) => greptime::sql(&base, &db, &sql).await,
                    Err(e) => Err(e),
                };
                let draft = Draft::new(Action::BackupDone {
                    cell,
                    service: backup::LOGS_SERVICE.into(),
                    repo: g.to_string(),
                    kind: BackupKind::Sync,
                    ok: r.is_ok(),
                    size_bytes: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    detail: match r {
                        Ok(_) => format!(
                            "GreptimeDB COPY DATABASE to the guardian, {} to {}",
                            s3::iso_date(from),
                            s3::iso_date(to)
                        ),
                        Err(e) => truncate(&e),
                    },
                });
                let mut m = shared.mem.lock();
                m.done.push(draft);
                m.busy.remove(&job);
            });
        }
    }

    async fn etcd_runtime(&self, ctx: &DutyCtx<'_>, plan: &CombPlan, out: &mut DutyOutcome) {
        let Some(members) = plan.etcd.get(ctx.cell) else {
            return;
        };
        if !members.contains(ctx.server) {
            return;
        }
        let runner = ctx.node.runner();
        match self.etcd_members(&*runner).await {
            Ok(list) => {
                let v = voters(ctx.state, ctx.cell);
                let ch = etcd::changes(&self.cfg, &v, &list);
                let mut detail = format!("{} members", list.len());
                if ctx.controller {
                    for m in &ch.remove {
                        let id = format!("{:x}", m.id);
                        let args = etcd::etcdctl(&["member", "remove", &id]);
                        let a: Vec<&str> = args.iter().map(String::as_str).collect();
                        match runner.exec("podman", &a).await {
                            Ok(_) => detail.push_str(&format!("; removed {}", m.name)),
                            Err(e) => out
                                .errors
                                .push(format!("etcd: cannot remove {}: {e}", m.name)),
                        }
                    }
                    if ch.remove.is_empty() {
                        for (name, url) in &ch.add {
                            let args = etcd::etcdctl(&[
                                "member",
                                "add",
                                name.as_str(),
                                &format!("--peer-urls={url}"),
                            ]);
                            let a: Vec<&str> = args.iter().map(String::as_str).collect();
                            match runner.exec("podman", &a).await {
                                Ok(_) => detail.push_str(&format!("; added {name}")),
                                Err(e) => out.errors.push(format!("etcd: cannot add {name}: {e}")),
                            }
                        }
                    }
                }
                out.services
                    .push(svc("etcd", "etcd", true, "member", detail));
            }
            Err(e) => out.services.push(svc("etcd", "etcd", false, "member", e)),
        }
    }

    fn simulated_reports(&self, ctx: &DutyCtx<'_>, plan: &CombPlan, out: &mut DutyOutcome) {
        let me = ctx.server;
        let cell = ctx.cell;
        if plan.etcd.get(cell).is_some_and(|m| m.contains(me)) {
            out.services
                .push(svc("etcd", "etcd", true, "member", "simulated"));
        }
        for c in plan.clusters_on(me) {
            out.services.push(svc(
                format!("postgresql/{}", c.scope),
                "postgresql",
                true,
                role_text(&c.role),
                "simulated",
            ));
        }
        for r in plan.remotes_on(me) {
            out.services.push(svc(
                format!("postgresql/{}", r.scope),
                "postgresql",
                true,
                "nofailover",
                "simulated local-read replica",
            ));
        }
        if let Some(s) = plan.s3.get(cell) {
            if !s.bundled && ctx.controller {
                out.services
                    .push(svc("s3", "s3-external", true, "external", "simulated"));
            }
            if s.servers.contains(me) {
                out.services
                    .push(svc("s3", "seaweedfs", true, "server", "simulated"));
            } else if s.volumes.contains(me) {
                out.services
                    .push(svc("s3", "seaweedfs", true, "volume", "simulated"));
            }
        }
        for q in plan.queues.iter().filter(|q| q.members.contains(me)) {
            out.services.push(svc(
                format!("queue/{}", q.level),
                "iggy",
                true,
                "replica",
                "simulated",
            ));
        }
        for c in plan.caches.iter().filter(|c| c.server.as_ref() == Some(me)) {
            let (ok, detail) = match &self.cfg.images.rivet {
                Some(_) => (true, "simulated".to_string()),
                None => (false, "not available: images.rivet is not set".to_string()),
            };
            out.services.push(svc(
                format!("cache/{}", c.level),
                "rivet",
                ok,
                "instance",
                detail,
            ));
        }
        if plan
            .greptime
            .get(cell)
            .is_some_and(|g| g.servers.contains(me))
        {
            out.services.push(svc(
                "greptime",
                "greptimedb",
                true,
                "metasrv+datanode+frontend",
                "simulated",
            ));
        }
    }

    fn simulated_backups(&self, ctx: &DutyCtx<'_>, plan: &CombPlan, out: &mut DutyOutcome) {
        let state = ctx.state;
        let now = ctx.now_ms;
        let policy = self.cfg.backup;
        for c in plan.clusters.iter().filter(|c| {
            &c.host == ctx.cell && matches!(c.role, ClusterRole::Primary | ClusterRole::Restore)
        }) {
            let service = backup::pg_service(&c.level);
            let mut repos: Vec<String> = state
                .cells
                .get(&c.source)
                .map(|i| {
                    i.guardians
                        .iter()
                        .filter(|g| g.cell != c.source)
                        .map(|g| g.cell.to_string())
                        .collect()
                })
                .unwrap_or_default();
            repos.extend(
                self.cfg
                    .extra_repos
                    .iter()
                    .map(|x| format!("extra-{}", x.name)),
            );
            for repo in repos {
                let key = backup_key(&c.source, &service, &repo);
                let mut h = self
                    .shared
                    .mem
                    .lock()
                    .sim
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        backup::history_from_state(state, &c.source, &service, &repo)
                    });
                if let Some(kind) = backup::due(now, &h, &policy) {
                    h.record(kind, now, None, 0);
                    out.controller_drafts.push(Draft::new(Action::BackupDone {
                        cell: c.source.clone(),
                        service: service.clone(),
                        repo: repo.clone(),
                        kind,
                        ok: true,
                        size_bytes: 0,
                        duration_ms: 0,
                        detail: format!("simulated {} backup", backup::kind_arg(kind)),
                    }));
                }
                self.shared.mem.lock().sim.insert(key.clone(), h);
                if backup::restore_due(now, state.restores.get(&key), &policy)
                    && state.backups_ok.contains_key(&key)
                {
                    out.controller_drafts
                        .push(Draft::new(Action::RestoreChecked {
                            cell: c.source.clone(),
                            service: service.clone(),
                            repo,
                            ok: true,
                            duration_ms: 0,
                            detail: "simulated restore check".into(),
                        }));
                }
            }
        }
        if let Some(s) = plan.s3.get(ctx.cell) {
            for g in &s.sync_to {
                self.sync_mark(ctx, g, out);
            }
        }
    }

    async fn trigger(
        &self,
        node: &dyn NodeHandle,
        req: &RunRequest,
        forward: bool,
    ) -> Result<Value, DutyError> {
        if req.what != "backup" && req.what != "restore-check" {
            return Err(DutyError::BadRequest(format!(
                "unknown run {:?}; use backup or restore-check",
                req.what
            )));
        }
        let state = node.state();
        let plan = self.plan(&state);
        if req.cell != node.cell() && forward {
            let mut last = DutyError::Failed(format!("cell {} has no live voter", req.cell));
            let body = serde_json::to_vec(req).map_err(|e| DutyError::Failed(e.to_string()))?;
            for v in voters(&state, &req.cell) {
                match node.call(&v.id, DUTY, "run", body.clone()).await {
                    Ok(b) => {
                        return serde_json::from_slice(&b)
                            .map_err(|e| DutyError::Failed(e.to_string()));
                    }
                    Err(e) => last = DutyError::Failed(e),
                }
            }
            return Err(last);
        }
        let me = node.server();
        let clusters: Vec<&PgCluster> = plan
            .clusters
            .iter()
            .filter(|c| {
                c.host == req.cell && matches!(c.role, ClusterRole::Primary | ClusterRole::Restore)
            })
            .filter(|c| req.scope.as_ref().is_none_or(|s| s == &c.scope))
            .collect();
        if clusters.is_empty() {
            return Err(DutyError::NotFound(format!(
                "cell {} serves no PostgreSQL cluster to back up",
                req.cell
            )));
        }
        let mut accepted = Vec::new();
        for c in clusters {
            let mine = c.members.contains(&me);
            let writer = mine
                && match plan.patroni_port(&self.cfg, &c.scope) {
                    Some(rest) if !node.simulated() => {
                        http::get_json(&http::patroni(rest, "/patroni"))
                            .await
                            .map(|(_, v)| postgres::parse_patroni(&v).is_writer())
                            .unwrap_or(false)
                    }
                    _ => node.is_controller(),
                };
            if writer {
                if node.simulated() {
                    let service = backup::pg_service(&c.level);
                    let mut repos: Vec<String> = state
                        .cells
                        .get(&c.source)
                        .map(|i| {
                            i.guardians
                                .iter()
                                .filter(|g| g.cell != c.source)
                                .map(|g| g.cell.to_string())
                                .collect()
                        })
                        .unwrap_or_default();
                    repos.extend(
                        self.cfg
                            .extra_repos
                            .iter()
                            .map(|x| format!("extra-{}", x.name)),
                    );
                    let mut m = self.shared.mem.lock();
                    for repo in repos
                        .into_iter()
                        .filter(|r| req.repo.as_ref().is_none_or(|x| x == r))
                    {
                        m.done.push(Draft::new(if req.what == "backup" {
                            let kind = req.kind.unwrap_or(BackupKind::Full);
                            Action::BackupDone {
                                cell: c.source.clone(),
                                service: service.clone(),
                                repo,
                                kind,
                                ok: true,
                                size_bytes: 0,
                                duration_ms: 0,
                                detail: format!(
                                    "simulated {} backup on request",
                                    backup::kind_arg(kind)
                                ),
                            }
                        } else {
                            Action::RestoreChecked {
                                cell: c.source.clone(),
                                service: service.clone(),
                                repo,
                                ok: true,
                                duration_ms: 0,
                                detail: "simulated restore check on request".into(),
                            }
                        }));
                    }
                } else {
                    self.shared
                        .mem
                        .lock()
                        .forced
                        .insert(c.scope.clone(), req.clone());
                }
                accepted.push(c.scope.clone());
            } else if forward {
                let body = serde_json::to_vec(req).map_err(|e| DutyError::Failed(e.to_string()))?;
                for m in c.members.iter().filter(|m| **m != me) {
                    if let Ok(b) = node.call(m, DUTY, "run-local", body.clone()).await
                        && let Ok(v) = serde_json::from_slice::<Value>(&b)
                        && v["accepted"].as_array().is_some_and(|a| !a.is_empty())
                    {
                        accepted.push(c.scope.clone());
                        break;
                    }
                }
            }
        }
        Ok(json!({ "accepted": accepted }))
    }

    fn overview(&self, node: &dyn NodeHandle, cell: Option<CellId>) -> Value {
        let state = node.state();
        let plan = self.plan(&state);
        let reports = node.reports();
        let cells: Vec<CellId> = match cell {
            Some(c) => vec![c],
            None => state.cells.keys().cloned().collect(),
        };
        let list: Vec<Value> = cells
            .iter()
            .map(|c| {
                let live: BTreeMap<String, Vec<ServiceReport>> = reports
                    .values()
                    .filter(|r| &r.cell == c)
                    .map(|r| (r.server.to_string(), r.services.clone()))
                    .collect();
                json!({
                    "cell": c,
                    "etcd": plan.etcd.get(c),
                    "postgres": plan.clusters.iter().filter(|x| &x.host == c).collect::<Vec<_>>(),
                    "remote_replicas": plan.remotes.iter().filter(|x| &x.cell == c).collect::<Vec<_>>(),
                    "s3": plan.s3.get(c),
                    "queues": plan.queues.iter().filter(|x| &x.cell == c).collect::<Vec<_>>(),
                    "caches": plan.caches.iter().filter(|x| &x.cell == c).collect::<Vec<_>>(),
                    "greptime": plan.greptime.get(c),
                    "live": live,
                })
            })
            .collect();
        json!({
            "cells": list,
            "errors": plan.errors,
            "rivet_available": self.cfg.images.rivet.is_some(),
        })
    }
}

fn simulated_store(cell: &CellId) -> Arc<dyn SecretStore> {
    static STORES: OnceLock<Mutex<BTreeMap<CellId, Arc<MemorySecretStore>>>> = OnceLock::new();
    STORES
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .entry(cell.clone())
        .or_insert_with(|| Arc::new(MemorySecretStore::new()))
        .clone()
}

enum PeerView {
    Fresh,
    Joined(Vec<etcd::Member>),
    NotAdded,
}

fn truncate(s: &str) -> String {
    let t: String = s
        .chars()
        .rev()
        .take(400)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    t.trim().to_string()
}

fn parse<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, DutyError> {
    serde_json::from_slice(body).map_err(|e| DutyError::BadRequest(e.to_string()))
}

fn guards(state: &CombState, guardian: &CellId, source: &CellId) -> bool {
    state
        .cells
        .get(source)
        .is_some_and(|c| c.guardians.iter().any(|g| &g.cell == guardian))
}

#[async_trait]
impl Duty for ServicesDuty {
    fn name(&self) -> &'static str {
        DUTY
    }

    fn openings(&self, state: &CombState, server: &ServerId) -> Vec<celliary_duty::Opening> {
        let _ = (state, server);
        if !self.cfg.enabled {
            return Vec::new();
        }
        openings(&self.cfg.ports)
    }

    fn every_ms(&self) -> u64 {
        self.cfg.every_ms
    }

    async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome {
        let mut out = DutyOutcome::default();
        if !self.cfg.enabled {
            return out;
        }
        let Some(me) = ctx.me().cloned() else {
            return out;
        };
        if me.state != ServerState::Active {
            return out;
        }
        let plan = self.plan(ctx.state);
        let sim = ctx.node.simulated();
        let store = self.store(ctx.node);
        out.drafts
            .extend(std::mem::take(&mut self.shared.mem.lock().done));
        out.errors.extend(
            plan.errors
                .iter()
                .filter(|_| ctx.controller)
                .map(|e| format!("plan: {e}")),
        );
        if ctx.controller
            && let Some(store) = &store
        {
            self.controller_work(ctx, &plan, store.as_ref(), &mut out)
                .await;
        }
        let runner = ctx.node.runner();
        let running: BTreeSet<String> = runner
            .running()
            .await
            .map(|l| {
                l.into_iter()
                    .filter(|r| r.label("system") == Some(DUTY))
                    .map(|r| r.name)
                    .collect()
            })
            .unwrap_or_default();
        let mut errors = Vec::new();
        let (units, keep, files) = self
            .plan_units(ctx, &plan, &me, store.as_deref(), &running, &mut errors)
            .await;
        out.errors.extend(errors);
        let (write_errors, changed) = self.write_files(&*runner, &files, sim).await;
        out.errors.extend(write_errors);
        let units = if sim {
            units
        } else {
            self.local_images(ctx.node, &runner, units, &mut out).await
        };
        let rec = reconcile(&*runner, &units, &keep).await;
        out.errors.extend(rec.errors);
        if !sim {
            for p in changed.iter().filter(|p| p.ends_with("/patroni.yml")) {
                let Some(scope) = Path::new(p)
                    .parent()
                    .and_then(|d| d.file_name())
                    .map(|s| s.to_string_lossy().to_string())
                else {
                    continue;
                };
                let up = rec
                    .running
                    .get(&postgres::container(&scope))
                    .is_some_and(|r| r.up);
                if up
                    && !rec.started.contains(&postgres::container(&scope))
                    && let Some(rest) = plan.patroni_port(&self.cfg, &scope)
                {
                    let _ =
                        http::send_json("POST", &http::patroni(rest, "/reload"), &json!({})).await;
                }
            }
        }
        if let Some(store) = &store {
            out.errors.extend(
                self.sync_podman_secrets(ctx, &plan, store.as_ref(), sim)
                    .await,
            );
        }
        if sim {
            self.simulated_reports(ctx, &plan, &mut out);
            if ctx.controller {
                self.simulated_backups(ctx, &plan, &mut out);
            }
        } else {
            self.etcd_runtime(ctx, &plan, &mut out).await;
            if let Some(store) = &store {
                self.pg_runtime(ctx, &plan, store.as_ref(), &mut out).await;
                self.s3_runtime(ctx, &plan, store.as_ref(), &mut out).await;
                self.iggy_runtime(ctx, &plan, store.as_ref(), &mut out)
                    .await;
                self.greptime_runtime(ctx, &plan, store.as_ref(), &mut out)
                    .await;
            }
            for c in plan
                .caches
                .iter()
                .filter(|c| c.server.as_ref() == Some(&me.id))
            {
                let (ok, detail) = match &self.cfg.images.rivet {
                    Some(_) => {
                        let up = rec
                            .running
                            .get(&rivet::container(&c.key))
                            .is_some_and(|r| r.up);
                        (
                            up,
                            if up {
                                "running".to_string()
                            } else {
                                "not running".to_string()
                            },
                        )
                    }
                    None => (false, "not available: images.rivet is not set".to_string()),
                };
                out.services.push(svc(
                    format!("cache/{}", c.level),
                    "rivet",
                    ok,
                    "instance",
                    detail,
                ));
            }
        }
        self.shared.mem.lock().status = out.services.clone();
        out
    }

    async fn handle(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        call: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        let state = node.state();
        let me = node.cell();
        let reply = |v: Value| serde_json::to_vec(&v).map_err(|e| DutyError::Failed(e.to_string()));
        match call {
            image::INFO_CALL | image::CHUNK_CALL => {
                image::serve(&self.cfg.data_root, &self.shared.image, call, body)
            }
            "etcd-members" => {
                if from.cell != me {
                    return Err(DutyError::Forbidden(
                        "etcd members are shown to the same cell only".into(),
                    ));
                }
                if node.simulated() {
                    return reply(json!([]));
                }
                let members = self
                    .etcd_members(&*node.runner())
                    .await
                    .map_err(DutyError::Failed)?;
                reply(serde_json::to_value(members).unwrap_or_default())
            }
            "repo-credentials" => {
                #[derive(Deserialize)]
                struct Req {
                    source: CellId,
                }
                let r: Req = parse(body)?;
                if from.cell != r.source || !guards(&state, &me, &r.source) {
                    return Err(DutyError::Forbidden(format!(
                        "cell {me} does not guard {}",
                        r.source
                    )));
                }
                let store = self
                    .store(node)
                    .ok_or_else(|| DutyError::Failed("no secret store".into()))?;
                let rec = creds::guardian_record(store.as_ref(), &state, &self.cfg, &me, &r.source)
                    .await
                    .map_err(DutyError::Failed)?;
                reply(serde_json::to_value(rec).unwrap_or_default())
            }
            "escrow" => {
                #[derive(Deserialize)]
                struct Req {
                    source: CellId,
                    secrets: BTreeMap<String, Data>,
                }
                let r: Req = parse(body)?;
                if from.cell != r.source || !guards(&state, &me, &r.source) {
                    return Err(DutyError::Forbidden(format!(
                        "cell {me} does not guard {}",
                        r.source
                    )));
                }
                let store = self
                    .store(node)
                    .ok_or_else(|| DutyError::Failed("no secret store".into()))?;
                let prefix = path::root(&r.source);
                let mut n = 0;
                for (p, d) in r.secrets.iter().filter(|(p, _)| p.starts_with(&prefix)) {
                    store.write(p, d).await.map_err(DutyError::Failed)?;
                    n += 1;
                }
                reply(json!({ "stored": n }))
            }
            "escrow-get" => {
                #[derive(Deserialize)]
                struct Req {
                    source: CellId,
                }
                let r: Req = parse(body)?;
                if from.cell != r.source || !guards(&state, &me, &r.source) {
                    return Err(DutyError::Forbidden(format!(
                        "cell {me} does not guard {}",
                        r.source
                    )));
                }
                let store = self
                    .store(node)
                    .ok_or_else(|| DutyError::Failed("no secret store".into()))?;
                let map = creds::subtree(store.as_ref(), &r.source)
                    .await
                    .map_err(DutyError::Failed)?;
                reply(serde_json::to_value(map).unwrap_or_default())
            }
            "pg-status" => {
                #[derive(Deserialize)]
                struct Req {
                    scope: String,
                }
                let r: Req = parse(body)?;
                let plan = self.plan(&state);
                let Some(rest) = plan.patroni_port(&self.cfg, &r.scope) else {
                    return reply(json!({ "running": false, "writer": false }));
                };
                if node.simulated() {
                    let writer = plan.cluster(&me, &r.scope).is_some_and(|c| {
                        matches!(c.role, ClusterRole::Primary | ClusterRole::Restore)
                    });
                    return reply(json!({ "running": true, "writer": writer, "lsn": 0 }));
                }
                match http::get_json(&http::patroni(rest, "/cluster")).await {
                    Ok((_, v)) => {
                        let members = v["members"].as_array().cloned().unwrap_or_default();
                        let writer = members.iter().any(|m| {
                            matches!(
                                m["role"].as_str(),
                                Some("leader") | Some("primary") | Some("master")
                            )
                        });
                        let (_, me_v) = http::get_json(&http::patroni(rest, "/patroni"))
                            .await
                            .unwrap_or((0, Value::Null));
                        let lsn = me_v["xlog"]["location"]
                            .as_u64()
                            .or_else(|| me_v["xlog"]["replayed_location"].as_u64())
                            .unwrap_or(0);
                        reply(json!({ "running": true, "writer": writer, "lsn": lsn }))
                    }
                    Err(_) => reply(json!({ "running": false, "writer": false })),
                }
            }
            "run" | "run-local" => {
                let r: RunRequest = parse(body)?;
                let v = self.trigger(node, &r, call == "run").await?;
                reply(v)
            }
            other => Err(DutyError::NotFound(format!("{DUTY}/{other}"))),
        }
    }

    async fn local(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        body: Value,
    ) -> Result<Value, DutyError> {
        match call {
            "overview" => {
                let cell = body
                    .get("cell")
                    .and_then(|c| c.as_str())
                    .map(|c| CellId::new(c).map_err(|e| DutyError::BadRequest(e.to_string())))
                    .transpose()?;
                Ok(self.overview(node, cell))
            }
            "connection" => {
                #[derive(Deserialize)]
                struct Req {
                    level: LevelId,
                    app: AppId,
                    #[serde(default)]
                    cell: Option<CellId>,
                }
                let r: Req = serde_json::from_value(body)
                    .map_err(|e| DutyError::BadRequest(e.to_string()))?;
                let state = node.state();
                if !state
                    .apps
                    .get(&r.level)
                    .is_some_and(|a| a.contains_key(&r.app))
                {
                    return Err(DutyError::NotFound(format!(
                        "{}/{} is not deployed",
                        r.level, r.app
                    )));
                }
                let plan = self.plan(&state);
                let cells: Vec<CellId> = match r.cell {
                    Some(c) => vec![c],
                    None => {
                        let m = state.apps[&r.level][&r.app].manifest.clone();
                        let parsed = celliary_manifest::parse(&m).ok();
                        let mut cs: BTreeSet<CellId> = BTreeSet::new();
                        if let Some(p) = parsed {
                            for h in &p.app.cells {
                                cs.insert(state.home_of(h));
                            }
                            for c in p.components.values() {
                                if let Some(s) = &c.scale {
                                    cs.extend(s.cells.iter().map(|x| state.home_of(x)));
                                }
                            }
                        }
                        cs.into_iter()
                            .filter(|c| state.cells.contains_key(c))
                            .collect()
                    }
                };
                let list: Vec<Value> = cells
                    .iter()
                    .map(|c| {
                        let conn = connect::for_app(&plan, &state, &self.cfg, c, &r.level, &r.app);
                        json!({
                            "cell": c,
                            "env": conn.env.iter().map(|(k, v)| json!({ "name": k, "value": v })).collect::<Vec<_>>(),
                            "secrets": conn.secrets.iter().map(|s| json!({ "env": s.target, "podman_secret": s.podman, "store_path": s.store_path })).collect::<Vec<_>>(),
                            "notes": conn.notes,
                        })
                    })
                    .collect();
                Ok(json!({ "level": r.level, "app": r.app, "copies": list }))
            }
            "run" => {
                let r: RunRequest = serde_json::from_value(body)
                    .map_err(|e| DutyError::BadRequest(e.to_string()))?;
                self.trigger(node, &r, true).await
            }
            "status" => Ok(json!({ "services": self.shared.mem.lock().status })),
            other => Err(DutyError::NotFound(format!("{DUTY}/{other}"))),
        }
    }

    fn container(&self, state: &CombState, server: &ServerId, slot: &AppSlot) -> Vec<String> {
        if !self.cfg.enabled {
            return Vec::new();
        }
        let Some(cell) = state.servers.get(server).map(|s| s.cell.clone()) else {
            return Vec::new();
        };
        let plan = self.plan(state);
        connect::for_app(&plan, state, &self.cfg, &cell, &slot.level, &slot.app).lines()
    }
}

pub fn scope_of(cell: &CellId, level: &LevelId) -> String {
    scope(cell, level)
}

pub fn openings(p: &crate::config::Ports) -> Vec<celliary_duty::Opening> {
    use celliary_core::Proto::Tcp;
    use celliary_duty::{OpenFrom::*, Opening};
    let top = p.rivet.saturating_add(p.slots.saturating_sub(1));
    let mut out = vec![
        Opening::range(
            Cell,
            Tcp,
            p.postgres,
            top,
            "postgresql, patroni, iggy, rivet",
        ),
        Opening::range(
            Comb,
            Tcp,
            p.postgres,
            p.patroni.saturating_add(p.slots.saturating_sub(1)),
            "postgresql and patroni of guardians",
        ),
        Opening::tcp(Comb, p.etcd_client, "etcd for local-read replicas"),
        Opening::tcp(Comb, p.s3_https, "s3 over https for guardians"),
    ];
    for port in [p.s3_master, p.s3_volume, p.s3_filer, p.s3_http, p.s3_https] {
        out.push(Opening::tcp(Cell, port, "seaweedfs"));
    }
    for port in [p.s3_master, p.s3_volume, p.s3_filer] {
        out.push(Opening::tcp(
            Cell,
            port.saturating_add(10_000),
            "seaweedfs grpc",
        ));
    }
    for port in [
        p.greptime_http,
        p.greptime_grpc,
        p.greptime_mysql,
        p.greptime_postgres,
        p.greptime_meta_grpc,
        p.greptime_meta_http,
        p.greptime_data_grpc,
        p.greptime_data_http,
        p.greptime_flow_grpc,
        p.greptime_flow_http,
    ] {
        out.push(Opening::tcp(Cell, port, "greptimedb"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_postgres_image_recipe_ships_inside_the_binary() {
        assert!(POSTGRES_CONTAINERFILE.contains("patroni"));
        let unit = UnitSpec {
            name: "celliary-services-pg-madrid-prod".into(),
            unit: "[Container]\nImage=localhost/celliary-postgres-patroni:19\n".into(),
            labels: Default::default(),
        };
        assert!(uses_image(&unit, "localhost/celliary-postgres-patroni:19"));
        assert!(!uses_image(&unit, "localhost/celliary-postgres-patroni:1"));
        assert_eq!(
            tail(
                "pulling
error: no space",
                15
            ),
            "error: no space"
        );
        assert_eq!(tail("short", 15), "short");
    }
}
