use crate::config::Config;
use crate::iggy;
use crate::naming::{self, env_key, path, scope};
use crate::plan::{CombPlan, ranked, voters};
use crate::rivet;
use celliary_core::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SecretRef {
    pub podman: String,
    pub target: String,
    pub store_path: String,
    pub field: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub cell: Option<CellId>,
    pub env: Vec<(String, String)>,
    pub secrets: Vec<SecretRef>,
    pub notes: Vec<String>,
}

impl Connection {
    pub fn lines(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .env
            .iter()
            .map(|(k, v)| format!("Environment={}", crate::quadlet::quote(&format!("{k}={v}"))))
            .collect();
        out.extend(
            self.secrets
                .iter()
                .map(|s| format!("Secret={},type=env,target={}", s.podman, s.target)),
        );
        out
    }

    fn set(&mut self, k: impl Into<String>, v: impl Into<String>) {
        self.env.push((k.into(), v.into()));
    }

    fn secret(&mut self, podman: &str, target: &str, store_path: &str, field: &str) {
        self.secrets.push(SecretRef {
            podman: podman.into(),
            target: target.into(),
            store_path: store_path.into(),
            field: field.into(),
        });
    }
}

pub fn db_secret(home: &CellId, level: &LevelId, app: &AppId, name: &str) -> String {
    naming::podman_secret(&["db", home.as_str(), level.as_str(), app.as_str(), name])
}

pub fn s3_secret(home: &CellId, level: &LevelId, app: &AppId, field: &str) -> String {
    naming::podman_secret(&["s3", home.as_str(), level.as_str(), app.as_str(), field])
}

pub fn queue_secret(home: &CellId, level: &LevelId, app: &AppId) -> String {
    naming::podman_secret(&["queue", home.as_str(), level.as_str(), app.as_str()])
}

fn addresses(state: &CombState, ids: &[ServerId]) -> Vec<String> {
    ids.iter()
        .filter_map(|s| state.servers.get(s).map(|x| x.address.clone()))
        .collect()
}

pub fn for_app(
    plan: &CombPlan,
    state: &CombState,
    cfg: &Config,
    cell: &CellId,
    level: &LevelId,
    app: &AppId,
) -> Connection {
    let mut c = Connection {
        cell: Some(cell.clone()),
        ..Connection::default()
    };
    let Some(info) = state.apps.get(level).and_then(|a| a.get(app)) else {
        c.notes.push(format!("{level}/{app} is not deployed"));
        return c;
    };
    let m = match celliary_manifest::parse(&info.manifest) {
        Ok(m) => m,
        Err(e) => {
            c.notes.push(format!("manifest: {e}"));
            return c;
        }
    };
    let homes: Vec<CellId> = m
        .app
        .cells
        .iter()
        .filter(|h| state.cells.contains_key(*h))
        .cloned()
        .collect();
    let Some(home) = homes
        .iter()
        .find(|h| state.home_of(h) == *cell)
        .or(homes.first())
        .cloned()
    else {
        c.notes.push("the app names no home cell".into());
        return c;
    };
    let serving = state.home_of(&home);
    let local = serving == *cell;
    let sc = scope(&home, level);
    let single = m.databases.len() == 1;
    for name in m.databases.keys() {
        let key = env_key(name);
        let ident = naming::pg_ident(app, name);
        let Some(cluster) = plan.cluster(&serving, &sc) else {
            c.notes
                .push(format!("database {name}: no cluster is planned"));
            continue;
        };
        let Some(port) = plan.pg_port(cfg, &sc) else {
            continue;
        };
        let hosts = addresses(state, &cluster.members);
        let url = format!(
            "postgresql://{ident}@{}/{ident}?target_session_attrs=read-write",
            hosts
                .iter()
                .map(|h| format!("{h}:{port}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let pre = format!("CELLIARY_DB_{key}_");
        c.set(format!("{pre}HOST"), hosts.join(","));
        c.set(format!("{pre}PORT"), port.to_string());
        c.set(format!("{pre}NAME"), ident.clone());
        c.set(format!("{pre}USER"), ident.clone());
        c.set(format!("{pre}URL"), url);
        let secret = db_secret(&home, level, app, name);
        let store = path::db(&home, level, app, name);
        c.secret(&secret, &format!("{pre}PASSWORD"), &store, "password");
        if !local {
            let read_hosts: Vec<String> = if let Some(standby) = plan.cluster(cell, &sc) {
                addresses(state, &standby.members)
            } else {
                plan.remotes
                    .iter()
                    .filter(|r| r.scope == sc && &r.cell == cell)
                    .filter_map(|r| state.servers.get(&r.server).map(|s| s.address.clone()))
                    .collect()
            };
            if !read_hosts.is_empty() {
                c.set(
                    format!("{pre}READ_URL"),
                    format!(
                        "postgresql://{ident}@{}/{ident}?target_session_attrs=any",
                        read_hosts
                            .iter()
                            .map(|h| format!("{h}:{port}"))
                            .collect::<Vec<_>>()
                            .join(",")
                    ),
                );
            }
        }
        if single {
            c.set("PGHOST", hosts.join(","));
            c.set("PGPORT", port.to_string());
            c.set("PGDATABASE", ident.clone());
            c.set("PGUSER", ident.clone());
            c.set("PGTARGETSESSIONATTRS", "read-write");
            c.secret(&secret, "PGPASSWORD", &store, "password");
        }
    }
    if !m.buckets.is_empty() {
        let choice = state.cells.get(&serving).map(|i| i.s3.clone());
        let (endpoint, region, prefix, creds_path) = match choice {
            Some(S3Choice::External {
                endpoint,
                region,
                bucket_prefix,
                secret_ref,
            }) => (endpoint, region, bucket_prefix, secret_ref),
            _ => {
                let v = voters(state, &serving);
                let pick = ranked(&v, &format!("{level}/{app}/{cell}"));
                let host = pick.first().map(|s| s.address.clone()).unwrap_or_default();
                (
                    format!("http://{host}:{}", cfg.ports.s3_http),
                    cfg.s3_region.clone(),
                    String::new(),
                    path::s3_app(&home, level, app),
                )
            }
        };
        c.set("CELLIARY_S3_ENDPOINT", endpoint.clone());
        c.set("CELLIARY_S3_REGION", region.clone());
        c.set("AWS_ENDPOINT_URL", endpoint.clone());
        c.set("AWS_ENDPOINT_URL_S3", endpoint);
        c.set("AWS_REGION", region);
        for name in m.buckets.keys() {
            c.set(
                format!("CELLIARY_BUCKET_{}", env_key(name)),
                format!("{prefix}{}", naming::bucket_name(&home, level, app, name)),
            );
        }
        let ak = s3_secret(&home, level, app, "access-key");
        let sk = s3_secret(&home, level, app, "secret-key");
        c.secret(&ak, "AWS_ACCESS_KEY_ID", &creds_path, "access_key");
        c.secret(&sk, "AWS_SECRET_ACCESS_KEY", &creds_path, "secret_key");
        c.secret(&ak, "CELLIARY_S3_ACCESS_KEY", &creds_path, "access_key");
        c.secret(&sk, "CELLIARY_S3_SECRET_KEY", &creds_path, "secret_key");
    }
    if !m.queues.is_empty() {
        let key = scope(&serving, level);
        match plan.queues.iter().find(|q| q.key == key) {
            Some(q) => {
                let slot = plan.level_slot(&key).unwrap_or(0);
                let p = iggy::ports(cfg, slot);
                let hosts = addresses(state, &q.members);
                let user = iggy::user_name(&home, app);
                let stream = naming::stream_name(&home, app);
                let secret = queue_secret(&home, level, app);
                let store = path::queue(&home, level, app);
                for name in m.queues.keys() {
                    let pre = format!("CELLIARY_QUEUE_{}_", env_key(name));
                    c.set(
                        format!("{pre}ADDRESS"),
                        hosts
                            .iter()
                            .map(|h| format!("{h}:{}", p.tcp))
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                    c.set(
                        format!("{pre}HTTP"),
                        hosts
                            .first()
                            .map(|h| format!("http://{h}:{}", p.http))
                            .unwrap_or_default(),
                    );
                    c.set(format!("{pre}STREAM"), stream.clone());
                    c.set(format!("{pre}TOPIC"), name.clone());
                    c.set(format!("{pre}USER"), user.clone());
                    c.secret(&secret, &format!("{pre}PASSWORD"), &store, "password");
                }
            }
            None => c.notes.push("queues: no Iggy cluster is planned".into()),
        }
    }
    if !m.caches.is_empty() {
        let key = scope(cell, level);
        let inst = plan.caches.iter().find(|x| x.key == key);
        match (&cfg.images.rivet, inst.and_then(|i| i.server.as_ref())) {
            (Some(_), Some(server)) => {
                let slot = plan.level_slot(&key).unwrap_or(0);
                let host = state
                    .servers
                    .get(server)
                    .map(|s| s.address.clone())
                    .unwrap_or_default();
                for name in m.caches.keys() {
                    c.set(
                        format!("CELLIARY_CACHE_{}_ADDRESS", env_key(name)),
                        format!("{host}:{}", rivet::port(cfg, slot)),
                    );
                }
            }
            (None, _) => c
                .notes
                .push("caches: RIVET is not available (images.rivet is not set)".into()),
            (_, None) => c.notes.push("caches: no voter to run RIVET".into()),
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::build;
    use crate::plan::tests::{SHOP, comb, deploy, guard};

    #[test]
    fn a_home_copy_gets_the_writer_hosts_and_secret_names_but_no_values() {
        let mut f = comb(&["madrid", "lisbon", "frankfurt"]);
        guard(&mut f, "madrid", "frankfurt", GuardianMode::Hot);
        deploy(&mut f, "shop", SHOP);
        let state = f.state();
        let cfg = Config::default();
        let plan = build(&state, &cfg);
        let level = LevelId::new("prod").unwrap();
        let app = AppId::new("shop").unwrap();
        let c = for_app(
            &plan,
            &state,
            &cfg,
            &CellId::new("madrid").unwrap(),
            &level,
            &app,
        );
        let env: std::collections::BTreeMap<_, _> = c.env.iter().cloned().collect();
        assert_eq!(env["CELLIARY_DB_MAIN_NAME"], "shop_main");
        assert_eq!(env["PGDATABASE"], "shop_main");
        assert_eq!(env["CELLIARY_DB_MAIN_HOST"].split(',').count(), 3);
        assert!(env["CELLIARY_DB_MAIN_URL"].contains("target_session_attrs=read-write"));
        assert!(!env.contains_key("CELLIARY_DB_MAIN_READ_URL"));
        assert_eq!(env["CELLIARY_BUCKET_FILES"], "madrid-prod-shop-files");
        assert!(env["CELLIARY_S3_ENDPOINT"].ends_with(":9360"));
        assert_eq!(env["CELLIARY_QUEUE_EVENTS_STREAM"], "madrid-shop");
        assert!(c.notes.iter().any(|n| n.contains("RIVET")));
        assert!(c.secrets.iter().any(|s| s.target == "PGPASSWORD"));
        let lines = c.lines();
        assert!(lines.iter().any(|l| l.starts_with("Secret=celliary-services-db-madrid-prod-shop-main,type=env,target=CELLIARY_DB_MAIN_PASSWORD")));
        assert!(!lines.iter().any(|l| l.contains("password=")));
    }

    #[test]
    fn a_local_read_copy_reads_from_its_own_cell_and_writes_home() {
        let mut f = comb(&["madrid", "lisbon"]);
        deploy(&mut f, "shop", SHOP);
        let state = f.state();
        let cfg = Config {
            images: crate::config::Images {
                rivet: Some("localhost/rivet:0.2.0".into()),
                ..Default::default()
            },
            ..Config::default()
        };
        let plan = build(&state, &cfg);
        let c = for_app(
            &plan,
            &state,
            &cfg,
            &CellId::new("lisbon").unwrap(),
            &LevelId::new("prod").unwrap(),
            &AppId::new("shop").unwrap(),
        );
        let env: std::collections::BTreeMap<_, _> = c.env.iter().cloned().collect();
        let remote = &plan.remotes[0];
        let addr = &state.servers[&remote.server].address;
        assert!(env["CELLIARY_DB_MAIN_READ_URL"].contains(addr.as_str()));
        assert!(!env["CELLIARY_DB_MAIN_URL"].contains(addr.as_str()));
        assert!(env.contains_key("CELLIARY_CACHE_SESSIONS_ADDRESS"));
        assert!(c.notes.is_empty(), "{:?}", c.notes);
    }
}
