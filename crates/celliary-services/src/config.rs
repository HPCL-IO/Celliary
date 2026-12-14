use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub every_ms: u64,
    pub etcd: bool,
    pub greptime: GreptimeConfig,
    pub data_root: String,
    pub images: Images,
    pub ports: Ports,
    pub backup: BackupPolicy,
    pub extra_repos: Vec<ExtraRepo>,
    pub max_slot_wal_keep_size: String,
    pub s3_region: String,
    pub rivet_container_port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            every_ms: 15_000,
            etcd: true,
            greptime: GreptimeConfig::default(),
            data_root: "/var/lib/celliary/services".into(),
            images: Images::default(),
            ports: Ports::default(),
            backup: BackupPolicy::default(),
            extra_repos: Vec::new(),
            max_slot_wal_keep_size: "8GB".into(),
            s3_region: "celliary".into(),
            rivet_container_port: 6379,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GreptimeStorage {
    #[default]
    Auto,
    Local,
    S3,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GreptimeConfig {
    pub enabled: bool,
    pub storage: GreptimeStorage,
    pub export_every_ms: u64,
    pub database: String,
}

impl Default for GreptimeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            storage: GreptimeStorage::Auto,
            export_every_ms: 24 * 3_600_000,
            database: "celliary".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Images {
    pub etcd: String,
    pub postgres: String,
    pub seaweedfs: String,
    pub iggy: String,
    pub greptime: String,
    pub rivet: Option<String>,
}

impl Default for Images {
    fn default() -> Self {
        Self {
            etcd: "quay.io/coreos/etcd:v3.6.5".into(),
            postgres: "localhost/celliary-postgres-patroni:19".into(),
            seaweedfs: "docker.io/chrislusf/seaweedfs:4.57".into(),
            iggy: "docker.io/apache/iggy:0.10.0".into(),
            greptime: "docker.io/greptime/greptimedb:v1.3.2".into(),
            rivet: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ports {
    pub etcd_client: u16,
    pub etcd_peer: u16,
    pub slots: u16,
    pub postgres: u16,
    pub patroni: u16,
    pub iggy_tcp: u16,
    pub iggy_http: u16,
    pub iggy_replica: u16,
    pub rivet: u16,
    pub s3_master: u16,
    pub s3_volume: u16,
    pub s3_filer: u16,
    pub s3_http: u16,
    pub s3_https: u16,
    pub greptime_http: u16,
    pub greptime_grpc: u16,
    pub greptime_mysql: u16,
    pub greptime_postgres: u16,
    pub greptime_meta_grpc: u16,
    pub greptime_meta_http: u16,
    pub greptime_data_grpc: u16,
    pub greptime_data_http: u16,
    pub greptime_flow_grpc: u16,
    pub greptime_flow_http: u16,
}

impl Default for Ports {
    fn default() -> Self {
        Self {
            etcd_client: 2379,
            etcd_peer: 2380,
            slots: 500,
            postgres: 15_000,
            patroni: 15_500,
            iggy_tcp: 16_000,
            iggy_http: 16_500,
            iggy_replica: 17_000,
            rivet: 17_500,
            s3_master: 9333,
            s3_volume: 9340,
            s3_filer: 9350,
            s3_http: 9360,
            s3_https: 9361,
            greptime_http: 4000,
            greptime_grpc: 4001,
            greptime_mysql: 4002,
            greptime_postgres: 4003,
            greptime_meta_grpc: 3002,
            greptime_meta_http: 4010,
            greptime_data_grpc: 3001,
            greptime_data_http: 4011,
            greptime_flow_grpc: 3003,
            greptime_flow_http: 4012,
        }
    }
}

impl Ports {
    pub fn tunnel_classes(&self) -> Vec<(&'static str, u16, u16)> {
        let top = |base: u16| base.saturating_add(self.slots.saturating_sub(1));
        vec![
            (
                "etcd",
                self.etcd_client.min(self.etcd_peer),
                self.etcd_client.max(self.etcd_peer),
            ),
            ("postgres_sync", self.postgres, top(self.postgres)),
            ("postgres_sync", self.patroni, top(self.patroni)),
            ("iggy", self.iggy_tcp, top(self.iggy_tcp)),
            ("iggy", self.iggy_http, top(self.iggy_http)),
            ("iggy", self.iggy_replica, top(self.iggy_replica)),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupPolicy {
    pub full_every_ms: u64,
    pub diff_every_ms: u64,
    pub incr_every_ms: u64,
    pub restore_check_every_ms: u64,
    pub guardian_retention_full: u32,
    pub escrow_every_ms: u64,
}

impl Default for BackupPolicy {
    fn default() -> Self {
        Self {
            full_every_ms: 7 * 24 * 3_600_000,
            diff_every_ms: 24 * 3_600_000,
            incr_every_ms: 3_600_000,
            restore_check_every_ms: 7 * 24 * 3_600_000,
            guardian_retention_full: 4,
            escrow_every_ms: 600_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraRepo {
    pub name: String,
    pub endpoint: String,
    #[serde(default = "default_region")]
    pub region: String,
    pub bucket: String,
    pub secret_ref: String,
    #[serde(default = "default_retention")]
    pub retention_full: u32,
    #[serde(default = "default_true")]
    pub verify_tls: bool,
    #[serde(default)]
    pub path_style: bool,
}

fn default_region() -> String {
    "us-east-1".into()
}

fn default_retention() -> u32 {
    4
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_section_gives_the_defaults() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c, Config::default());
        assert!(c.images.rivet.is_none());
        assert!(c.enabled && c.etcd && c.greptime.enabled);
    }

    #[test]
    fn unknown_keys_are_ignored() {
        assert_eq!(
            serde_json::from_str::<Config>(r#"{"nope": 1}"#).unwrap(),
            Config::default()
        );
    }

    #[test]
    fn port_ranges_do_not_overlap_the_application_ports() {
        let p = Ports::default();
        for base in [
            p.postgres,
            p.patroni,
            p.iggy_tcp,
            p.iggy_http,
            p.iggy_replica,
            p.rivet,
        ] {
            let end = base + p.slots - 1;
            assert!(end < 20_000 || base > 29_999, "{base}..{end}");
        }
        let mut bases = [
            p.postgres,
            p.patroni,
            p.iggy_tcp,
            p.iggy_http,
            p.iggy_replica,
            p.rivet,
        ];
        bases.sort();
        for w in bases.windows(2) {
            assert!(w[1] - w[0] >= p.slots);
        }
    }
}
