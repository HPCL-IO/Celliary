use crate::config::Config;
use crate::naming;
use crate::quadlet::Unit;
use celliary_core::*;
use std::time::Duration;

pub fn container(part: &str) -> String {
    naming::container(&["greptime", part])
}

pub fn secrets_file(cfg: &Config) -> String {
    format!("{}/greptime/secrets.env", cfg.data_root)
}

fn addrs(list: &[ServerInfo], port: u16) -> Vec<String> {
    list.iter()
        .map(|s| format!("{}:{port}", s.address))
        .collect()
}

pub fn units(
    cfg: &Config,
    cell: &CellId,
    me: &ServerInfo,
    nodes: &[ServerInfo],
    etcd: &[String],
    s3_env: bool,
) -> Vec<Unit> {
    let p = cfg.ports;
    let metas = addrs(nodes, p.greptime_meta_grpc);
    let node_id = nodes.iter().position(|n| n.id == me.id).unwrap_or(0) + 1;
    let image = cfg.images.greptime.clone();
    let meta = Unit {
        name: container("meta"),
        unit: "greptime-meta".into(),
        description: format!("Celliary GreptimeDB metasrv of cell {cell}"),
        image: image.clone(),
        host_network: true,
        exec: vec![
            "metasrv".into(),
            "start".into(),
            format!("--grpc-bind-addr=0.0.0.0:{}", p.greptime_meta_grpc),
            format!("--grpc-server-addr={}:{}", me.address, p.greptime_meta_grpc),
            format!("--http-addr=0.0.0.0:{}", p.greptime_meta_http),
            "--backend=etcd-store".into(),
            format!("--store-key-prefix=/celliary/greptime/{cell}"),
            "--data-home=/data".into(),
            "--store-addrs".into(),
        ]
        .into_iter()
        .chain(etcd.iter().cloned())
        .collect(),
        volumes: vec![format!("{}:/data", container("meta"))],
        stop_timeout_s: 30,
        ..Unit::default()
    };
    let data = Unit {
        name: container("data"),
        unit: "greptime-data".into(),
        description: format!("Celliary GreptimeDB datanode of cell {cell}"),
        image: image.clone(),
        host_network: true,
        exec: vec![
            "datanode".into(),
            "start".into(),
            format!("--node-id={node_id}"),
            format!("--grpc-bind-addr=0.0.0.0:{}", p.greptime_data_grpc),
            format!("--grpc-server-addr={}:{}", me.address, p.greptime_data_grpc),
            format!("--http-addr=0.0.0.0:{}", p.greptime_data_http),
            "--data-home=/data".into(),
            "--metasrv-addrs".into(),
        ]
        .into_iter()
        .chain(metas.iter().cloned())
        .collect(),
        env_files: if s3_env {
            vec![secrets_file(cfg)]
        } else {
            Vec::new()
        },
        volumes: vec![format!("{}:/data", container("data"))],
        stop_timeout_s: 60,
        ..Unit::default()
    };
    let flow = Unit {
        name: container("flow"),
        unit: "greptime-flow".into(),
        description: format!("Celliary GreptimeDB flownode of cell {cell}"),
        image: image.clone(),
        host_network: true,
        exec: vec![
            "flownode".into(),
            "start".into(),
            format!("--node-id={node_id}"),
            format!("--grpc-bind-addr=0.0.0.0:{}", p.greptime_flow_grpc),
            format!("--grpc-server-addr={}:{}", me.address, p.greptime_flow_grpc),
            format!("--http-addr=0.0.0.0:{}", p.greptime_flow_http),
            "--metasrv-addrs".into(),
        ]
        .into_iter()
        .chain(metas.iter().cloned())
        .collect(),
        stop_timeout_s: 30,
        ..Unit::default()
    };
    let front = Unit {
        name: container("front"),
        unit: "greptime-front".into(),
        description: format!("Celliary GreptimeDB frontend of cell {cell}"),
        image,
        host_network: true,
        exec: vec![
            "frontend".into(),
            "start".into(),
            format!("--http-addr=0.0.0.0:{}", p.greptime_http),
            format!("--grpc-bind-addr=0.0.0.0:{}", p.greptime_grpc),
            format!("--grpc-server-addr={}:{}", me.address, p.greptime_grpc),
            format!("--mysql-addr=0.0.0.0:{}", p.greptime_mysql),
            format!("--postgres-addr=0.0.0.0:{}", p.greptime_postgres),
            "--metasrv-addrs".into(),
        ]
        .into_iter()
        .chain(metas.iter().cloned())
        .collect(),
        stop_timeout_s: 30,
        ..Unit::default()
    };
    vec![meta, data, front, flow]
}

pub fn s3_env(
    bucket: &str,
    root: &str,
    endpoint: &str,
    region: &str,
    ak: &str,
    sk: &str,
) -> String {
    let pre = "GREPTIMEDB_DATANODE__STORAGE__";
    format!(
        "{pre}TYPE=S3\n{pre}BUCKET={bucket}\n{pre}ROOT={root}\n{pre}ENDPOINT={endpoint}\n{pre}REGION={region}\n{pre}ACCESS_KEY_ID={ak}\n{pre}SECRET_ACCESS_KEY={sk}\n"
    )
}

fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[allow(clippy::too_many_arguments)]
pub fn export_sql(
    database: &str,
    bucket: &str,
    prefix: &str,
    from_ms: u64,
    to_ms: u64,
    endpoint: &str,
    region: &str,
    ak: &str,
    sk: &str,
) -> String {
    format!(
        "COPY DATABASE \"{database}\" TO {} WITH (FORMAT = 'parquet', START_TIME = {}, END_TIME = {}) CONNECTION (ENDPOINT = {}, REGION = {}, ACCESS_KEY_ID = {}, SECRET_ACCESS_KEY = {})",
        lit(&format!("s3://{bucket}/{prefix}/")),
        lit(&crate::s3::iso_date(from_ms)),
        lit(&crate::s3::iso_date(to_ms)),
        lit(endpoint),
        lit(region),
        lit(ak),
        lit(sk)
    )
}

pub async fn sql(base: &str, database: &str, sql: &str) -> Result<serde_json::Value, String> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = http
        .post(format!(
            "{}/v1/sql?db={}",
            base.trim_end_matches('/'),
            form_encode(database)
        ))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("sql={}", form_encode(sql)))
        .send()
        .await
        .map_err(|e| format!("greptime {base}: {e}"))?;
    let status = resp.status();
    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    if status.is_success() && v.get("error").is_none() {
        Ok(v)
    } else {
        Err(format!(
            "greptime: HTTP {status}: {}",
            v.get("error").cloned().unwrap_or(v.clone())
        ))
    }
}

fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || "-_.~".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn server(id: &str, addr: &str) -> ServerInfo {
        ServerInfo {
            id: ServerId::new(id).unwrap(),
            cell: CellId::new("madrid").unwrap(),
            site: SiteId::new("madrid-a").unwrap(),
            address: addr.into(),
            roles: BTreeSet::from([Role::Voter]),
            public_key: String::new(),
            os: String::new(),
            cpu: 4,
            memory_mb: 8192,
            disk_gb: 100,
            price: None,
            state: ServerState::Active,
            joined: Hlc::new(0, 0),
            ziti: None,
            wg_public: None,
            overlay: false,
        }
    }

    #[test]
    fn two_voters_run_metasrv_datanode_and_frontend_on_the_cell_etcd() {
        let cfg = Config::default();
        let nodes = vec![server("a", "10.0.0.1"), server("b", "10.0.0.2")];
        let u = units(
            &cfg,
            &CellId::new("madrid").unwrap(),
            &nodes[1],
            &nodes,
            &["10.0.0.1:2379".into()],
            false,
        );
        assert_eq!(u.len(), 4);
        let flow = u[3].render().unit;
        assert!(flow.contains("flownode start --node-id=2"));
        assert!(flow.contains("--grpc-server-addr=10.0.0.2:3003"));
        assert!(flow.contains("--metasrv-addrs 10.0.0.1:3002 10.0.0.2:3002"));
        let meta = u[0].render().unit;
        assert!(meta.contains("--store-addrs 10.0.0.1:2379"));
        assert!(meta.contains("--backend=etcd-store"));
        let data = u[1].render().unit;
        assert!(data.contains("--node-id=2"));
        assert!(data.contains("--metasrv-addrs 10.0.0.1:3002 10.0.0.2:3002"));
        assert!(!data.contains("EnvironmentFile"));
    }

    #[test]
    fn the_export_copies_one_window_to_the_guardian_bucket() {
        let s = export_sql(
            "celliary",
            "celliary-backup-madrid",
            "greptime/2026-12-10",
            1_797_000_000_000,
            1_797_086_400_000,
            "http://10.1.0.1:9360",
            "celliary",
            "AK",
            "S'K",
        );
        assert!(s.starts_with(
            "COPY DATABASE \"celliary\" TO 's3://celliary-backup-madrid/greptime/2026-12-10/'"
        ));
        assert!(s.contains("SECRET_ACCESS_KEY = 'S''K'"));
        assert!(s.contains("FORMAT = 'parquet'"));
    }
}
