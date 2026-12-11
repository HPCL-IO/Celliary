use crate::config::{Config, GreptimeStorage};
use crate::naming::{self, allocate_slots, fnv, scope};
use celliary_core::*;
use celliary_manifest::{AppManifest, DatabaseAccess};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AppDb {
    pub home: CellId,
    pub level: LevelId,
    pub app: AppId,
    pub name: String,
    pub ident: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AppBucket {
    pub home: CellId,
    pub level: LevelId,
    pub app: AppId,
    pub name: String,
    pub bucket: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AppQueue {
    pub home: CellId,
    pub level: LevelId,
    pub app: AppId,
    pub name: String,
    pub replicas: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AppCache {
    pub cell: CellId,
    pub level: LevelId,
    pub app: AppId,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LocalRead {
    pub home: CellId,
    pub level: LevelId,
    pub app: AppId,
    pub cell: CellId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Needs {
    pub databases: Vec<AppDb>,
    pub local_reads: Vec<LocalRead>,
    pub buckets: Vec<AppBucket>,
    pub queues: Vec<AppQueue>,
    pub caches: Vec<AppCache>,
    pub errors: Vec<String>,
}

pub fn manifests(state: &CombState) -> Vec<(LevelId, AppId, Result<AppManifest, String>)> {
    let mut out = Vec::new();
    for (level, apps) in &state.apps {
        for (app, info) in apps {
            out.push((
                level.clone(),
                app.clone(),
                celliary_manifest::parse(&info.manifest).map_err(|e| e.to_string()),
            ));
        }
    }
    out
}

pub fn needs(state: &CombState) -> Needs {
    let mut n = Needs::default();
    for (level, app, parsed) in manifests(state) {
        let m = match parsed {
            Ok(m) => m,
            Err(e) => {
                n.errors.push(format!("{level}/{app}: manifest: {e}"));
                continue;
            }
        };
        let homes: Vec<CellId> = m
            .app
            .cells
            .iter()
            .filter(|c| state.cells.contains_key(*c))
            .cloned()
            .collect();
        for home in &homes {
            for name in m.databases.keys() {
                n.databases.push(AppDb {
                    home: home.clone(),
                    level: level.clone(),
                    app: app.clone(),
                    name: name.clone(),
                    ident: naming::pg_ident(&app, name),
                });
            }
            for name in m.buckets.keys() {
                n.buckets.push(AppBucket {
                    home: home.clone(),
                    level: level.clone(),
                    app: app.clone(),
                    name: name.clone(),
                    bucket: naming::bucket_name(home, &level, &app, name),
                });
            }
            for (name, q) in &m.queues {
                n.queues.push(AppQueue {
                    home: home.clone(),
                    level: level.clone(),
                    app: app.clone(),
                    name: name.clone(),
                    replicas: q.replicas.max(1),
                });
            }
        }
        let mut run_cells: BTreeSet<CellId> = homes.iter().map(|c| state.home_of(c)).collect();
        for c in m.components.values() {
            if let Some(s) = &c.scale {
                for x in &s.cells {
                    if state.cells.contains_key(x) {
                        run_cells.insert(state.home_of(x));
                    }
                    if s.database == Some(DatabaseAccess::LocalRead)
                        && !m.databases.is_empty()
                        && !homes.contains(x)
                        && state.cells.contains_key(x)
                        && let Some(home) = homes.first()
                    {
                        n.local_reads.push(LocalRead {
                            home: home.clone(),
                            level: level.clone(),
                            app: app.clone(),
                            cell: x.clone(),
                        });
                    }
                }
            }
        }
        for cell in &run_cells {
            for name in m.caches.keys() {
                n.caches.push(AppCache {
                    cell: cell.clone(),
                    level: level.clone(),
                    app: app.clone(),
                    name: name.clone(),
                });
            }
        }
    }
    n.databases.sort();
    n.databases.dedup();
    n.local_reads.sort();
    n.local_reads.dedup();
    n.buckets.sort();
    n.buckets.dedup();
    n.queues.sort();
    n.queues.dedup();
    n.caches.sort();
    n.caches.dedup();
    n
}

pub fn voters(state: &CombState, cell: &CellId) -> Vec<ServerInfo> {
    let mut v: Vec<ServerInfo> = state
        .cell_servers(cell)
        .filter(|s| s.state == ServerState::Active && s.has(Role::Voter) && !s.has(Role::Spare))
        .cloned()
        .collect();
    v.sort_by(|a, b| a.id.cmp(&b.id));
    v
}

pub fn workers(state: &CombState, cell: &CellId) -> Vec<ServerInfo> {
    let mut v: Vec<ServerInfo> = state
        .cell_servers(cell)
        .filter(|s| s.state == ServerState::Active && s.has(Role::Worker) && !s.has(Role::Spare))
        .cloned()
        .collect();
    v.sort_by(|a, b| a.id.cmp(&b.id));
    v
}

pub fn ranked(list: &[ServerInfo], key: &str) -> Vec<ServerInfo> {
    let mut v = list.to_vec();
    v.sort_by_key(|s| (u64::MAX - fnv(&format!("{key}|{}", s.id)), s.id.clone()));
    v
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum ClusterRole {
    Primary,
    Restore,
    Standby { following: CellId },
    Retire { to: CellId },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClusterKind {
    Own,
    Guardian { mode: GuardianMode },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgCluster {
    pub source: CellId,
    pub level: LevelId,
    pub host: CellId,
    pub scope: String,
    pub kind: ClusterKind,
    pub role: ClusterRole,
    pub members: Vec<ServerId>,
    pub databases: Vec<AppDb>,
    pub followers: Vec<CellId>,
    pub remote: Vec<ServerId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgRemote {
    pub source: CellId,
    pub level: LevelId,
    pub serving: CellId,
    pub scope: String,
    pub server: ServerId,
    pub cell: CellId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3Cell {
    pub cell: CellId,
    pub bundled: bool,
    pub servers: Vec<ServerId>,
    pub volumes: Vec<ServerId>,
    pub buckets: Vec<AppBucket>,
    pub apps: Vec<(CellId, LevelId, AppId)>,
    pub guarded: Vec<CellId>,
    pub sync_from: Option<ServerId>,
    pub sync_to: Vec<CellId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueCluster {
    pub cell: CellId,
    pub level: LevelId,
    pub key: String,
    pub members: Vec<ServerId>,
    pub requested: u32,
    pub queues: Vec<AppQueue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheInstance {
    pub cell: CellId,
    pub level: LevelId,
    pub key: String,
    pub server: Option<ServerId>,
    pub caches: Vec<AppCache>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GreptimeStore {
    Local,
    BundledS3,
    ExternalS3,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GreptimeCell {
    pub cell: CellId,
    pub servers: Vec<ServerId>,
    pub storage: GreptimeStore,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombPlan {
    pub needs: Needs,
    pub pg_slots: BTreeMap<String, u16>,
    pub level_slots: BTreeMap<String, u16>,
    pub etcd: BTreeMap<CellId, Vec<ServerId>>,
    pub clusters: Vec<PgCluster>,
    pub remotes: Vec<PgRemote>,
    pub s3: BTreeMap<CellId, S3Cell>,
    pub queues: Vec<QueueCluster>,
    pub caches: Vec<CacheInstance>,
    pub greptime: BTreeMap<CellId, GreptimeCell>,
    pub errors: Vec<String>,
}

fn ids(list: &[ServerInfo]) -> Vec<ServerId> {
    list.iter().map(|s| s.id.clone()).collect()
}

fn has_bundled_s3(state: &CombState, cell: &CellId) -> bool {
    state
        .cells
        .get(cell)
        .is_some_and(|c| matches!(c.s3, S3Choice::Bundled))
}

pub fn build(state: &CombState, cfg: &Config) -> CombPlan {
    let needs = needs(state);
    let mut plan = CombPlan {
        errors: needs.errors.clone(),
        ..CombPlan::default()
    };
    if !cfg.enabled {
        plan.needs = needs;
        return plan;
    }
    if cfg.etcd {
        for cell in state.cells.keys() {
            let v = voters(state, cell);
            if !v.is_empty() {
                plan.etcd.insert(cell.clone(), ids(&v));
            }
        }
    }
    let mut pg_levels: BTreeMap<(CellId, LevelId), Vec<AppDb>> = BTreeMap::new();
    for db in &needs.databases {
        pg_levels
            .entry((db.home.clone(), db.level.clone()))
            .or_default()
            .push(db.clone());
    }
    plan.pg_slots = allocate_slots(
        &pg_levels.keys().map(|(c, l)| scope(c, l)).collect(),
        cfg.ports.slots,
    );
    for ((source, level), dbs) in &pg_levels {
        let sc = scope(source, level);
        let serving = state.home_of(source);
        let info = state.cells.get(source);
        let guardians: Vec<Guardian> = info.map(|i| i.guardians.clone()).unwrap_or_default();
        let mut hosts: Vec<(CellId, ClusterKind, ClusterRole)> = Vec::new();
        let own_role = if serving == *source {
            ClusterRole::Primary
        } else {
            ClusterRole::Standby {
                following: serving.clone(),
            }
        };
        hosts.push((source.clone(), ClusterKind::Own, own_role));
        for g in guardians.iter().filter(|g| &g.cell != source) {
            let role = if serving == g.cell {
                match g.mode {
                    GuardianMode::Hot => ClusterRole::Primary,
                    GuardianMode::Cold => ClusterRole::Restore,
                }
            } else {
                match g.mode {
                    GuardianMode::Hot => ClusterRole::Standby {
                        following: serving.clone(),
                    },
                    GuardianMode::Cold => ClusterRole::Retire {
                        to: serving.clone(),
                    },
                }
            };
            hosts.push((g.cell.clone(), ClusterKind::Guardian { mode: g.mode }, role));
        }
        if serving != *source && !hosts.iter().any(|(c, _, _)| c == &serving) {
            hosts.push((
                serving.clone(),
                ClusterKind::Guardian {
                    mode: GuardianMode::Cold,
                },
                ClusterRole::Restore,
            ));
        }
        let followers: Vec<CellId> = hosts
            .iter()
            .filter(|(c, _, r)| c != &serving && matches!(r, ClusterRole::Standby { .. }))
            .map(|(c, _, _)| c.clone())
            .collect();
        let hosted: BTreeSet<CellId> = hosts.iter().map(|(c, _, _)| c.clone()).collect();
        let mut remote_ids = Vec::new();
        let mut seen_remote: BTreeSet<CellId> = BTreeSet::new();
        for lr in needs
            .local_reads
            .iter()
            .filter(|lr| &lr.home == source && &lr.level == level)
        {
            if hosted.contains(&lr.cell) || !seen_remote.insert(lr.cell.clone()) {
                continue;
            }
            let v = voters(state, &lr.cell);
            match ranked(&v, &sc).first() {
                Some(s) => {
                    remote_ids.push(s.id.clone());
                    plan.remotes.push(PgRemote {
                        source: source.clone(),
                        level: level.clone(),
                        serving: serving.clone(),
                        scope: sc.clone(),
                        server: s.id.clone(),
                        cell: lr.cell.clone(),
                    });
                }
                None => plan.errors.push(format!(
                    "{sc}: cell {} has no voter for the local-read replica",
                    lr.cell
                )),
            }
        }
        for (host, kind, role) in hosts {
            let members = ids(&voters(state, &host));
            if members.is_empty() {
                if host == serving {
                    plan.errors
                        .push(format!("{sc}: cell {host} has no active voter to run it"));
                }
                continue;
            }
            let is_serving = host == serving;
            plan.clusters.push(PgCluster {
                source: source.clone(),
                level: level.clone(),
                host: host.clone(),
                scope: sc.clone(),
                kind,
                role,
                members,
                databases: dbs.clone(),
                followers: if is_serving {
                    followers.clone()
                } else {
                    Vec::new()
                },
                remote: if is_serving {
                    remote_ids.clone()
                } else {
                    Vec::new()
                },
            });
        }
    }
    let mut level_keys: BTreeSet<String> = BTreeSet::new();
    let mut queue_groups: BTreeMap<(CellId, LevelId), Vec<AppQueue>> = BTreeMap::new();
    for q in &needs.queues {
        let serving = state.home_of(&q.home);
        queue_groups
            .entry((serving.clone(), q.level.clone()))
            .or_default()
            .push(q.clone());
        level_keys.insert(scope(&serving, &q.level));
    }
    let mut cache_groups: BTreeMap<(CellId, LevelId), Vec<AppCache>> = BTreeMap::new();
    for c in &needs.caches {
        cache_groups
            .entry((c.cell.clone(), c.level.clone()))
            .or_default()
            .push(c.clone());
        level_keys.insert(scope(&c.cell, &c.level));
    }
    plan.level_slots = allocate_slots(&level_keys, cfg.ports.slots);
    for ((cell, level), queues) in queue_groups {
        let key = scope(&cell, &level);
        let v = voters(state, &cell);
        let requested = queues.iter().map(|q| q.replicas).max().unwrap_or(1);
        let members: Vec<ServerId> = ranked(&v, &key)
            .into_iter()
            .take(requested.max(1) as usize)
            .map(|s| s.id)
            .collect();
        if members.is_empty() {
            plan.errors
                .push(format!("queue {key}: cell {cell} has no active voter"));
        }
        let mut members = members;
        members.sort();
        plan.queues.push(QueueCluster {
            cell,
            level,
            key,
            members,
            requested,
            queues,
        });
    }
    for ((cell, level), caches) in cache_groups {
        let key = scope(&cell, &level);
        let v = voters(state, &cell);
        let server = ranked(&v, &key).first().map(|s| s.id.clone());
        plan.caches.push(CacheInstance {
            cell,
            level,
            key,
            server,
            caches,
        });
    }
    for cell in state.cells.keys() {
        let served_buckets: Vec<AppBucket> = needs
            .buckets
            .iter()
            .filter(|b| state.home_of(&b.home) == *cell)
            .cloned()
            .collect();
        let apps: BTreeSet<(CellId, LevelId, AppId)> = served_buckets
            .iter()
            .map(|b| (b.home.clone(), b.level.clone(), b.app.clone()))
            .collect();
        let guarded: Vec<CellId> = state
            .cells
            .values()
            .filter(|c| &c.id != cell && c.guardians.iter().any(|g| &g.cell == cell))
            .filter(|c| needs_backups(state, &needs, cfg, &c.id))
            .map(|c| c.id.clone())
            .collect();
        let own_buckets = needs.buckets.iter().any(|b| &b.home == cell);
        let greptime_s3 = cfg.greptime.enabled
            && cfg.etcd
            && cfg.greptime.storage == GreptimeStorage::S3
            && has_bundled_s3(state, cell);
        let wanted = !served_buckets.is_empty() || !guarded.is_empty() || greptime_s3;
        let bundled = has_bundled_s3(state, cell);
        let v = voters(state, cell);
        let sync_to: Vec<CellId> = if own_buckets && bundled {
            state
                .cells
                .get(cell)
                .map(|c| {
                    c.guardians
                        .iter()
                        .filter(|g| &g.cell != cell && state.home_of(cell) == *cell)
                        .map(|g| g.cell.clone())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if !wanted && sync_to.is_empty() {
            continue;
        }
        plan.s3.insert(
            cell.clone(),
            S3Cell {
                cell: cell.clone(),
                bundled,
                servers: if bundled { ids(&v) } else { Vec::new() },
                volumes: if bundled {
                    ids(&workers(state, cell))
                        .into_iter()
                        .filter(|w| !v.iter().any(|x| &x.id == w))
                        .collect()
                } else {
                    Vec::new()
                },
                buckets: served_buckets,
                apps: apps.into_iter().collect(),
                guarded,
                sync_from: if bundled && !sync_to.is_empty() {
                    ranked(&v, "s3-sync").first().map(|s| s.id.clone())
                } else {
                    None
                },
                sync_to,
            },
        );
    }
    if cfg.greptime.enabled && cfg.etcd {
        for (cell, info) in &state.cells {
            let v = voters(state, cell);
            if v.is_empty() {
                continue;
            }
            let mut servers: Vec<ServerId> = ranked(&v, "greptime")
                .into_iter()
                .take(2)
                .map(|s| s.id)
                .collect();
            servers.sort();
            let storage = match (&info.s3, cfg.greptime.storage) {
                (_, GreptimeStorage::Local) => GreptimeStore::Local,
                (S3Choice::External { .. }, _) => GreptimeStore::ExternalS3,
                (S3Choice::Bundled, GreptimeStorage::S3) => GreptimeStore::BundledS3,
                (S3Choice::Bundled, _) => GreptimeStore::Local,
            };
            plan.greptime.insert(
                cell.clone(),
                GreptimeCell {
                    cell: cell.clone(),
                    servers,
                    storage,
                },
            );
        }
    }
    plan.needs = needs;
    plan
}

pub fn needs_backups(state: &CombState, needs: &Needs, cfg: &Config, cell: &CellId) -> bool {
    let _ = state;
    needs.databases.iter().any(|d| &d.home == cell)
        || needs.buckets.iter().any(|b| &b.home == cell)
        || (cfg.greptime.enabled && cfg.etcd)
}

impl CombPlan {
    pub fn pg_port(&self, cfg: &Config, scope: &str) -> Option<u16> {
        self.pg_slots.get(scope).map(|s| cfg.ports.postgres + s)
    }

    pub fn patroni_port(&self, cfg: &Config, scope: &str) -> Option<u16> {
        self.pg_slots.get(scope).map(|s| cfg.ports.patroni + s)
    }

    pub fn level_slot(&self, key: &str) -> Option<u16> {
        self.level_slots.get(key).copied()
    }

    pub fn cluster(&self, host: &CellId, scope: &str) -> Option<&PgCluster> {
        self.clusters
            .iter()
            .find(|c| &c.host == host && c.scope == scope)
    }

    pub fn serving_cluster(
        &self,
        state: &CombState,
        source: &CellId,
        level: &LevelId,
    ) -> Option<&PgCluster> {
        let serving = state.home_of(source);
        self.cluster(&serving, &scope(source, level))
    }

    pub fn clusters_on<'a>(
        &'a self,
        server: &'a ServerId,
    ) -> impl Iterator<Item = &'a PgCluster> + 'a {
        self.clusters
            .iter()
            .filter(move |c| c.members.contains(server))
    }

    pub fn remotes_on<'a>(
        &'a self,
        server: &'a ServerId,
    ) -> impl Iterator<Item = &'a PgRemote> + 'a {
        self.remotes.iter().filter(move |r| &r.server == server)
    }

    pub fn wants_postgres(&self, server: &ServerId) -> bool {
        self.clusters_on(server).next().is_some() || self.remotes_on(server).next().is_some()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use celliary_core::action::Action;
    use celliary_core::fixture::Fixture;

    pub fn comb(cells: &[&str]) -> Fixture {
        let mut f = Fixture::new("acme");
        for (i, c) in cells.iter().enumerate() {
            f.standard_cell(c, "eu", c, 40.0 + i as f64, -3.0 + i as f64);
        }
        f.root_write(Action::LevelCreate {
            level: LevelId::new("prod").unwrap(),
            name: "Production".into(),
            kind: LevelKind::Production,
            priority: 10,
            servers: None,
            domain_prefix: None,
            resource_share: 100,
        });
        f
    }

    pub fn deploy(f: &mut Fixture, app: &str, manifest: &str) {
        let first = f.keys.keys().next().unwrap().clone();
        f.write(
            &first,
            Author::Admin(AdminId::new("owner").unwrap()),
            Action::AppDeploy {
                level: LevelId::new("prod").unwrap(),
                app: AppId::new(app).unwrap(),
                manifest: manifest.into(),
                version: "1".into(),
            },
        );
    }

    pub fn guard(f: &mut Fixture, cell: &str, guardian: &str, mode: GuardianMode) {
        let first = f.keys.keys().next().unwrap().clone();
        f.write(
            &first,
            Author::Admin(AdminId::new("owner").unwrap()),
            Action::CellSetGuardians {
                cell: CellId::new(cell).unwrap(),
                guardians: vec![Guardian {
                    cell: CellId::new(guardian).unwrap(),
                    mode,
                }],
            },
        );
    }

    pub fn takeover(f: &mut Fixture, cell: &str, guardian: &str) {
        let first = f.keys.keys().next().unwrap().clone();
        f.write(
            &first,
            Author::Admin(AdminId::new("owner").unwrap()),
            Action::GuardianTakeover {
                cell: CellId::new(cell).unwrap(),
                guardian: CellId::new(guardian).unwrap(),
            },
        );
    }

    pub const SHOP: &str = r#"
[app]
name = "shop"
cells = ["madrid"]

[component.web]
image = "registry.example/shop@sha256:1"
ports = { http = 8080 }

[component.web.scale]
min = 1
max = 4
cells = ["madrid", "lisbon"]
database = "local-read"

[database.main]
kind = "postgresql"

[bucket.files]
kind = "s3"

[cache.sessions]
kind = "rivet"

[queue.events]
kind = "iggy"
replicas = 3
"#;

    pub const PLAIN: &str = r#"
[app]
name = "blog"
cells = ["madrid"]

[component.web]
image = "registry.example/blog@sha256:2"
ports = { http = 8080 }
"#;

    fn cell(s: &str) -> CellId {
        CellId::new(s).unwrap()
    }

    #[test]
    fn a_comb_without_service_requests_plans_only_etcd_and_greptime() {
        let mut f = comb(&["madrid"]);
        deploy(&mut f, "blog", PLAIN);
        let p = build(&f.state(), &Config::default());
        assert!(p.clusters.is_empty());
        assert!(p.s3.is_empty());
        assert!(p.queues.is_empty() && p.caches.is_empty());
        assert_eq!(p.etcd[&cell("madrid")].len(), 3);
        assert_eq!(p.greptime[&cell("madrid")].servers.len(), 2);
        assert_eq!(p.greptime[&cell("madrid")].storage, GreptimeStore::Local);
        for s in f.state().servers.keys() {
            assert!(!p.wants_postgres(s));
        }
    }

    #[test]
    fn the_spec_example_plans_a_cluster_a_local_read_replica_and_the_rest() {
        let mut f = comb(&["madrid", "lisbon", "frankfurt"]);
        guard(&mut f, "madrid", "frankfurt", GuardianMode::Hot);
        deploy(&mut f, "shop", SHOP);
        let state = f.state();
        let p = build(&state, &Config::default());
        let own = p.cluster(&cell("madrid"), "madrid-prod").unwrap();
        assert_eq!(own.role, ClusterRole::Primary);
        assert_eq!(own.members.len(), 3);
        assert_eq!(own.databases[0].ident, "shop_main");
        assert_eq!(own.followers, vec![cell("frankfurt")]);
        assert_eq!(own.remote.len(), 1);
        let hot = p.cluster(&cell("frankfurt"), "madrid-prod").unwrap();
        assert_eq!(
            hot.role,
            ClusterRole::Standby {
                following: cell("madrid")
            }
        );
        assert_eq!(p.remotes[0].cell, cell("lisbon"));
        assert!(p.cluster(&cell("lisbon"), "madrid-prod").is_none());
        let s3 = &p.s3[&cell("madrid")];
        assert!(s3.bundled);
        assert_eq!(s3.buckets[0].bucket, "madrid-prod-shop-files");
        assert_eq!(s3.sync_to, vec![cell("frankfurt")]);
        assert!(s3.sync_from.is_some());
        assert_eq!(p.s3[&cell("frankfurt")].guarded, vec![cell("madrid")]);
        assert_eq!(p.queues[0].members.len(), 3);
        let caches: BTreeSet<CellId> = p.caches.iter().map(|c| c.cell.clone()).collect();
        assert_eq!(caches, BTreeSet::from([cell("madrid"), cell("lisbon")]));
        assert_ne!(p.pg_port(&Config::default(), "madrid-prod"), None);
    }

    #[test]
    fn a_hot_takeover_promotes_the_guardian_and_the_home_follows_it() {
        let mut f = comb(&["madrid", "frankfurt"]);
        guard(&mut f, "madrid", "frankfurt", GuardianMode::Hot);
        deploy(&mut f, "shop", SHOP);
        takeover(&mut f, "madrid", "frankfurt");
        let state = f.state();
        let p = build(&state, &Config::default());
        assert_eq!(
            p.cluster(&cell("frankfurt"), "madrid-prod").unwrap().role,
            ClusterRole::Primary
        );
        let home = p.cluster(&cell("madrid"), "madrid-prod").unwrap();
        assert_eq!(
            home.role,
            ClusterRole::Standby {
                following: cell("frankfurt")
            }
        );
        assert_eq!(
            p.cluster(&cell("frankfurt"), "madrid-prod")
                .unwrap()
                .followers,
            vec![cell("madrid")]
        );
        assert!(p.s3.contains_key(&cell("frankfurt")));
        assert!(
            p.s3.get(&cell("madrid"))
                .is_none_or(|s| s.sync_to.is_empty())
        );
        assert_eq!(p.queues[0].cell, cell("frankfurt"));
    }

    #[test]
    fn a_cold_guardian_restores_on_takeover_and_retires_after_return() {
        let mut f = comb(&["madrid", "frankfurt"]);
        guard(&mut f, "madrid", "frankfurt", GuardianMode::Cold);
        deploy(&mut f, "shop", SHOP);
        let p = build(&f.state(), &Config::default());
        assert_eq!(
            p.cluster(&cell("frankfurt"), "madrid-prod").unwrap().role,
            ClusterRole::Retire { to: cell("madrid") }
        );
        takeover(&mut f, "madrid", "frankfurt");
        let p = build(&f.state(), &Config::default());
        assert_eq!(
            p.cluster(&cell("frankfurt"), "madrid-prod").unwrap().role,
            ClusterRole::Restore
        );
    }

    #[test]
    fn a_cell_with_external_s3_runs_no_seaweedfs_and_greptime_uses_it() {
        let mut f = comb(&["madrid"]);
        let first = f.keys.keys().next().unwrap().clone();
        f.write(
            &first,
            Author::Admin(AdminId::new("owner").unwrap()),
            Action::CellSetS3 {
                cell: cell("madrid"),
                s3: S3Choice::External {
                    endpoint: "https://s3.example".into(),
                    region: "eu-1".into(),
                    bucket_prefix: "acme-".into(),
                    secret_ref: "s3/madrid".into(),
                },
            },
        );
        deploy(&mut f, "shop", SHOP);
        let p = build(&f.state(), &Config::default());
        let s3 = &p.s3[&cell("madrid")];
        assert!(!s3.bundled);
        assert!(s3.servers.is_empty() && s3.volumes.is_empty());
        assert_eq!(
            p.greptime[&cell("madrid")].storage,
            GreptimeStore::ExternalS3
        );
    }

    #[test]
    fn turning_the_block_off_plans_nothing() {
        let mut f = comb(&["madrid"]);
        deploy(&mut f, "shop", SHOP);
        let cfg = Config {
            enabled: false,
            ..Config::default()
        };
        let p = build(&f.state(), &cfg);
        assert!(p.etcd.is_empty() && p.clusters.is_empty() && p.greptime.is_empty());
    }

    #[test]
    fn a_broken_manifest_is_reported_not_planned() {
        let mut f = comb(&["madrid"]);
        deploy(&mut f, "bad", "[app]\nname = 1\n");
        let p = build(&f.state(), &Config::default());
        assert_eq!(p.errors.len(), 1);
    }

    #[test]
    fn primaries_never_leave_their_cell_for_random_guardian_setups() {
        let names = ["madrid", "lisbon", "frankfurt", "paris"];
        let mut seed: u64 = 11;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed >> 33
        };
        for _ in 0..40 {
            let mut f = comb(&names);
            for c in names {
                let g = names[(next() % 4) as usize];
                if g != c {
                    let mode = if next() % 2 == 0 {
                        GuardianMode::Hot
                    } else {
                        GuardianMode::Cold
                    };
                    guard(&mut f, c, g, mode);
                }
            }
            deploy(&mut f, "shop", SHOP);
            if next() % 2 == 0 {
                let g = f.state().cells[&cell("madrid")]
                    .guardians
                    .first()
                    .map(|g| g.cell.to_string());
                if let Some(g) = g {
                    takeover(&mut f, "madrid", &g);
                }
            }
            let state = f.state();
            let p = build(&state, &Config::default());
            let serving = state.home_of(&cell("madrid"));
            let writers: Vec<&PgCluster> = p
                .clusters
                .iter()
                .filter(|c| matches!(c.role, ClusterRole::Primary | ClusterRole::Restore))
                .collect();
            assert_eq!(writers.len(), 1);
            assert_eq!(writers[0].host, serving);
            for c in &p.clusters {
                for m in &c.members {
                    assert_eq!(state.servers[m].cell, c.host);
                    assert!(state.servers[m].has(Role::Voter));
                }
            }
            for r in &p.remotes {
                assert_ne!(r.cell, serving);
            }
        }
    }
}
