use crate::config::{Config, ExtraRepo};
use crate::naming::{self, access_key, path, random_token};
use crate::plan::{CombPlan, voters};
use crate::postgres::Repo;
use crate::s3;
use celliary_core::*;
use celliary_duty::{SecretStore, get_or_create};
use std::collections::BTreeMap;

pub type Data = BTreeMap<String, String>;

fn one(field: &str, value: String) -> Data {
    BTreeMap::from([(field.to_string(), value)])
}

fn keypair() -> Data {
    BTreeMap::from([
        ("access_key".to_string(), access_key()),
        ("secret_key".to_string(), random_token(40)),
    ])
}

pub async fn ensure(
    store: &dyn SecretStore,
    path: &str,
    make: impl FnOnce() -> Data + Send,
) -> Result<Data, String> {
    get_or_create(store, path, make).await
}

pub async fn ensure_cell(
    store: &dyn SecretStore,
    state: &CombState,
    plan: &CombPlan,
    cell: &CellId,
) -> Vec<String> {
    let mut errors = Vec::new();
    let mut want: Vec<(String, Box<dyn FnOnce() -> Data + Send>)> = Vec::new();
    want.push((
        path::backup_key(cell),
        Box::new(|| one("cipher_pass", random_token(48))),
    ));
    let mut levels: Vec<LevelId> = plan
        .clusters
        .iter()
        .filter(|c| &c.source == cell)
        .map(|c| c.level.clone())
        .collect();
    levels.sort();
    levels.dedup();
    for level in &levels {
        want.push((
            path::pg(cell, level),
            Box::new(|| {
                BTreeMap::from([
                    ("superuser".to_string(), random_token(32)),
                    ("replication".to_string(), random_token(32)),
                    ("rewind".to_string(), random_token(32)),
                ])
            }),
        ));
    }
    for db in plan.needs.databases.iter().filter(|d| &d.home == cell) {
        want.push((
            path::db(&db.home, &db.level, &db.app, &db.name),
            Box::new(|| one("password", random_token(32))),
        ));
    }
    let mut bucket_apps: Vec<(LevelId, AppId)> = plan
        .needs
        .buckets
        .iter()
        .filter(|b| &b.home == cell)
        .map(|b| (b.level.clone(), b.app.clone()))
        .collect();
    bucket_apps.dedup();
    for (level, app) in bucket_apps {
        want.push((path::s3_app(cell, &level, &app), Box::new(keypair)));
    }
    if let Some(s) = plan.s3.get(cell).filter(|s| s.bundled) {
        want.push((path::s3_admin(cell), Box::new(keypair)));
        for g in &s.guarded {
            want.push((path::s3_guard(cell, g), Box::new(keypair)));
        }
    }
    for q in plan.queues.iter().filter(|q| &q.cell == cell) {
        want.push((
            path::iggy(cell, &q.level),
            Box::new(|| {
                BTreeMap::from([
                    ("root_password".to_string(), random_token(32)),
                    ("cluster_secret".to_string(), random_token(48)),
                ])
            }),
        ));
    }
    let mut queue_apps: Vec<(LevelId, AppId)> = plan
        .needs
        .queues
        .iter()
        .filter(|q| &q.home == cell)
        .map(|q| (q.level.clone(), q.app.clone()))
        .collect();
    queue_apps.dedup();
    for (level, app) in queue_apps {
        want.push((
            path::queue(cell, &level, &app),
            Box::new(|| one("password", random_token(32))),
        ));
    }
    for (p, make) in want {
        if let Err(e) = get_or_create(store, &p, make).await {
            errors.push(format!("secret store {p}: {e}"));
        }
    }
    if let Some(s) = plan.s3.get(cell).filter(|s| s.bundled) {
        let mut sans: Vec<String> = s
            .servers
            .iter()
            .filter_map(|id| state.servers.get(id).map(|x| x.address.clone()))
            .collect();
        sans.sort();
        let joined = sans.join(",");
        let current = store.read(&path::s3_tls(cell)).await.ok().flatten();
        if current.as_ref().and_then(|c| c.get("sans")) != Some(&joined) {
            let keep_ca = current.as_ref().and_then(|c| c.get("ca").cloned());
            match s3::make_tls(cell, &sans) {
                Ok(t) => {
                    let mut d = BTreeMap::from([
                        ("ca".to_string(), t.ca_pem),
                        ("cert".to_string(), t.cert_pem),
                        ("key".to_string(), t.key_pem),
                        ("sans".to_string(), joined),
                    ]);
                    if keep_ca.is_some() {
                        d.insert("previous_ca".into(), keep_ca.unwrap_or_default());
                    }
                    if let Err(e) = store.write(&path::s3_tls(cell), &d).await {
                        errors.push(format!("secret store TLS: {e}"));
                    }
                }
                Err(e) => errors.push(format!("TLS for S3: {e}")),
            }
        }
    }
    errors
}

pub async fn subtree(
    store: &dyn SecretStore,
    cell: &CellId,
) -> Result<BTreeMap<String, Data>, String> {
    let mut out = BTreeMap::new();
    for p in store.list(&path::root(cell)).await? {
        if let Some(d) = store.read(&p).await? {
            out.insert(p, d);
        }
    }
    Ok(out)
}

pub async fn read(store: &dyn SecretStore, p: &str) -> Option<Data> {
    store.read(p).await.ok().flatten()
}

pub fn repo_from_record(id: &str, scope: &str, d: &Data, retention: u32) -> Option<Repo> {
    let kind = d.get("kind")?;
    let (host, port, verify) = if kind == "bundled" {
        let host = d.get("hosts")?.split(',').next()?.to_string();
        let port: u16 = d.get("https_port")?.parse().ok()?;
        (host, port, true)
    } else {
        let (h, p) = split_endpoint(d.get("endpoint")?);
        (h, p, true)
    };
    Some(Repo {
        id: id.to_string(),
        host,
        port,
        bucket: d.get("bucket")?.clone(),
        region: d
            .get("region")
            .cloned()
            .unwrap_or_else(|| "us-east-1".into()),
        path: format!("/pgbackrest/{scope}"),
        access_key: d.get("access_key")?.clone(),
        secret_key: d.get("secret_key")?.clone(),
        ca_pem: d.get("ca_pem").filter(|c| !c.is_empty()).cloned(),
        verify_tls: verify,
        path_style: kind == "bundled" || d.get("path_style").is_some_and(|v| v == "true"),
        retention_full: retention,
    })
}

pub fn split_endpoint(endpoint: &str) -> (String, u16) {
    let https = !endpoint.starts_with("http://");
    let rest = endpoint
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or_default();
    match rest.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_string(), p.parse().unwrap_or(443)),
        _ => (rest.to_string(), if https { 443 } else { 80 }),
    }
}

pub async fn extra_repo(
    store: &dyn SecretStore,
    r: &ExtraRepo,
    scope: &str,
) -> Result<Repo, String> {
    let d = read(store, &r.secret_ref)
        .await
        .ok_or_else(|| format!("extra repository {}: no secret at {}", r.name, r.secret_ref))?;
    let (host, port) = split_endpoint(&r.endpoint);
    Ok(Repo {
        id: format!("extra-{}", r.name),
        host,
        port,
        bucket: r.bucket.clone(),
        region: r.region.clone(),
        path: format!("/pgbackrest/{scope}"),
        access_key: d
            .get("access_key")
            .cloned()
            .ok_or_else(|| format!("extra repository {}: no access_key", r.name))?,
        secret_key: d
            .get("secret_key")
            .cloned()
            .ok_or_else(|| format!("extra repository {}: no secret_key", r.name))?,
        ca_pem: None,
        verify_tls: r.verify_tls,
        path_style: r.path_style,
        retention_full: r.retention_full,
    })
}

pub async fn guardian_record(
    store: &dyn SecretStore,
    state: &CombState,
    cfg: &Config,
    me: &CellId,
    source: &CellId,
) -> Result<Data, String> {
    let info = state
        .cells
        .get(me)
        .ok_or_else(|| format!("unknown cell {me}"))?;
    let bucket = naming::backup_bucket(source);
    match &info.s3 {
        S3Choice::Bundled => {
            let creds = get_or_create(store, &path::s3_guard(me, source), keypair).await?;
            let tls = read(store, &path::s3_tls(me)).await;
            let hosts: Vec<String> = voters(state, me).into_iter().map(|v| v.address).collect();
            Ok(BTreeMap::from([
                ("kind".into(), "bundled".into()),
                ("hosts".into(), hosts.join(",")),
                ("https_port".into(), cfg.ports.s3_https.to_string()),
                ("http_port".into(), cfg.ports.s3_http.to_string()),
                ("bucket".into(), bucket),
                ("region".into(), cfg.s3_region.clone()),
                (
                    "access_key".into(),
                    creds.get("access_key").cloned().unwrap_or_default(),
                ),
                (
                    "secret_key".into(),
                    creds.get("secret_key").cloned().unwrap_or_default(),
                ),
                (
                    "ca_pem".into(),
                    tls.and_then(|t| t.get("ca").cloned()).unwrap_or_default(),
                ),
            ]))
        }
        S3Choice::External {
            endpoint,
            region,
            bucket_prefix,
            secret_ref,
        } => {
            let creds = read(store, secret_ref)
                .await
                .ok_or_else(|| format!("external S3 of {me}: no secret at {secret_ref}"))?;
            Ok(BTreeMap::from([
                ("kind".into(), "external".into()),
                ("endpoint".into(), endpoint.clone()),
                ("bucket".into(), format!("{bucket_prefix}{bucket}")),
                ("region".into(), region.clone()),
                (
                    "access_key".into(),
                    creds.get("access_key").cloned().unwrap_or_default(),
                ),
                (
                    "secret_key".into(),
                    creds.get("secret_key").cloned().unwrap_or_default(),
                ),
                ("path_style".into(), "true".into()),
            ]))
        }
    }
}

pub fn s3_endpoint_of(d: &Data, https: bool) -> Option<String> {
    if d.get("kind")? == "bundled" {
        let host = d.get("hosts")?.split(',').next()?.to_string();
        let port = if https {
            d.get("https_port")?
        } else {
            d.get("http_port")?
        };
        Some(format!(
            "{}://{host}:{port}",
            if https { "https" } else { "http" }
        ))
    } else {
        d.get("endpoint").cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::build;
    use crate::plan::tests::{SHOP, comb, deploy, guard};
    use celliary_duty::MemorySecretStore;

    #[tokio::test]
    async fn the_controller_creates_every_credential_once_and_keeps_them() {
        let mut f = comb(&["madrid", "frankfurt"]);
        guard(&mut f, "madrid", "frankfurt", GuardianMode::Hot);
        deploy(&mut f, "shop", SHOP);
        let state = f.state();
        let cfg = Config::default();
        let plan = build(&state, &cfg);
        let store = MemorySecretStore::new();
        let madrid = CellId::new("madrid").unwrap();
        assert!(ensure_cell(&store, &state, &plan, &madrid).await.is_empty());
        let first = subtree(&store, &madrid).await.unwrap();
        for p in [
            "services/madrid/backup",
            "services/madrid/pg/prod",
            "services/madrid/db/prod/shop/main",
            "services/madrid/s3/app/prod/shop",
            "services/madrid/s3/admin",
            "services/madrid/s3/tls",
            "services/madrid/iggy/prod",
            "services/madrid/queue/prod/shop",
        ] {
            assert!(first.contains_key(p), "{p} missing: {:?}", first.keys());
        }
        assert!(ensure_cell(&store, &state, &plan, &madrid).await.is_empty());
        assert_eq!(subtree(&store, &madrid).await.unwrap(), first);
        let fra = CellId::new("frankfurt").unwrap();
        assert!(ensure_cell(&store, &state, &plan, &fra).await.is_empty());
        assert!(
            read(&store, "services/frankfurt/s3/guard/madrid")
                .await
                .is_some()
        );
        let rec = guardian_record(&store, &state, &cfg, &fra, &madrid)
            .await
            .unwrap();
        assert_eq!(rec["bucket"], "celliary-backup-madrid");
        assert!(rec["ca_pem"].contains("BEGIN CERTIFICATE"));
        let repo = repo_from_record("frankfurt", "madrid-prod", &rec, 4).unwrap();
        assert_eq!(repo.port, 9361);
        assert!(repo.path_style);
        assert_eq!(repo.path, "/pgbackrest/madrid-prod");
    }

    #[test]
    fn endpoints_split_into_host_and_port() {
        assert_eq!(
            split_endpoint("https://s3.example.com"),
            ("s3.example.com".into(), 443)
        );
        assert_eq!(
            split_endpoint("http://10.0.0.1:9000/"),
            ("10.0.0.1".into(), 9000)
        );
        assert_eq!(split_endpoint("minio:9000"), ("minio".into(), 9000));
    }
}
