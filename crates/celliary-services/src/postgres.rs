use crate::config::Config;
use crate::naming;
use crate::quadlet::Unit;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use celliary_core::*;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const DATA: &str = "/var/lib/postgresql/data";
pub const PGDATA: &str = "/var/lib/postgresql/data/pgdata";
pub const CONF_DIR: &str = "/etc/celliary";
pub const PG_UID: &str = "999";

pub fn unit_name(scope: &str) -> String {
    format!("pg-{scope}")
}

pub fn container(scope: &str) -> String {
    naming::container(&[&unit_name(scope)])
}

pub fn host_dir(cfg: &Config, scope: &str) -> String {
    format!("{}/pg/{scope}", cfg.data_root)
}

pub fn config_path() -> String {
    format!("{CONF_DIR}/pgbackrest.conf")
}

pub fn slot_name(cell: &CellId) -> String {
    format!("follow_{}", cell.as_str().replace('-', "_"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandbyTarget {
    pub hosts: Vec<String>,
    pub port: u16,
    pub slot: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Bootstrap {
    Init,
    Standby(StandbyTarget),
    Restore,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub scope: String,
    pub name: ServerId,
    pub address: String,
    pub dcs: Vec<String>,
    pub port: u16,
    pub rest_port: u16,
    pub nofailover: bool,
    pub nosync: bool,
    pub bootstrap: Bootstrap,
    pub archive: bool,
    pub dynamic: Value,
}

pub fn archive_command(scope: &str, archive: bool) -> String {
    if archive {
        format!(
            "pgbackrest --config={} --stanza={scope} archive-push %p",
            config_path()
        )
    } else {
        "/bin/true".into()
    }
}

pub fn restore_command(scope: &str) -> String {
    format!(
        "pgbackrest --config={} --stanza={scope} archive-get %f \"%p\"",
        config_path()
    )
}

pub fn dynamic(
    cfg: &Config,
    scope: &str,
    archive: bool,
    standby: Option<&StandbyTarget>,
    slots: &[String],
) -> Value {
    let mut permanent = serde_json::Map::new();
    for s in slots {
        permanent.insert(s.clone(), json!({ "type": "physical" }));
    }
    let standby = match standby {
        Some(t) => json!({
            "host": t.hosts.join(","),
            "port": t.port,
            "primary_slot_name": t.slot,
            "create_replica_methods": ["basebackup"],
        }),
        None => Value::Null,
    };
    json!({
        "ttl": 30,
        "loop_wait": 10,
        "retry_timeout": 10,
        "maximum_lag_on_failover": 1_048_576,
        "synchronous_mode": true,
        "synchronous_mode_strict": true,
        "synchronous_node_count": 1,
        "failsafe_mode": true,
        "postgresql": {
            "use_pg_rewind": true,
            "use_slots": true,
            "parameters": {
                "wal_level": "replica",
                "hot_standby": "on",
                "wal_log_hints": "on",
                "max_wal_senders": 16,
                "max_replication_slots": 16,
                "max_slot_wal_keep_size": cfg.max_slot_wal_keep_size,
                "archive_mode": "on",
                "archive_command": archive_command(scope, archive),
                "archive_timeout": 300,
                "password_encryption": "scram-sha-256",
            },
        },
        "slots": Value::Object(permanent),
        "standby_cluster": standby,
    })
}

pub fn patroni_config(m: &Member, superuser: &str, replication: &str, rewind: &str) -> String {
    let mut bootstrap = json!({
        "dcs": m.dynamic.clone(),
        "initdb": [{ "encoding": "UTF8" }, { "locale": "C.UTF-8" }, "data-checksums"],
    });
    if let Bootstrap::Standby(t) = &m.bootstrap {
        bootstrap["dcs"]["standby_cluster"] = json!({
            "host": t.hosts.join(","),
            "port": t.port,
            "primary_slot_name": t.slot,
            "create_replica_methods": ["basebackup"],
        });
    }
    if m.bootstrap == Bootstrap::Restore {
        bootstrap["dcs"]["standby_cluster"] = Value::Null;
        bootstrap["method"] = json!("pgbackrest");
        bootstrap["pgbackrest"] = json!({
            "command": format!(
                "sh -c 'i=0; while [ ! -s {conf} ] && [ $i -lt 300 ]; do sleep 2; i=$((i+1)); done; exec pgbackrest --config={conf} --stanza={scope} --pg1-path={PGDATA} --type=default restore'",
                conf = config_path(),
                scope = m.scope
            ),
            "keep_existing_recovery_conf": false,
            "no_params": true,
            "recovery_conf": {
                "recovery_target_action": "promote",
                "recovery_target_timeline": "latest",
                "restore_command": restore_command(&m.scope),
            },
        });
    }
    let methods: Vec<&str> = if m.archive {
        vec!["pgbackrest", "basebackup"]
    } else {
        vec!["basebackup"]
    };
    let doc = json!({
        "scope": m.scope,
        "namespace": "/celliary/patroni/",
        "name": m.name,
        "log": { "level": "INFO" },
        "restapi": {
            "listen": format!("0.0.0.0:{}", m.rest_port),
            "connect_address": format!("{}:{}", m.address, m.rest_port),
        },
        "etcd3": { "hosts": m.dcs },
        "bootstrap": bootstrap,
        "postgresql": {
            "listen": format!("0.0.0.0:{}", m.port),
            "connect_address": format!("{}:{}", m.address, m.port),
            "data_dir": PGDATA,
            "pgpass": "/tmp/pgpass0",
            "use_unix_socket": true,
            "use_unix_socket_repl": false,
            "authentication": {
                "superuser": { "username": "postgres", "password": superuser },
                "replication": { "username": "replicator", "password": replication },
                "rewind": { "username": "rewinder", "password": rewind },
            },
            "parameters": {
                "unix_socket_directories": "/var/run/postgresql",
                "password_encryption": "scram-sha-256",
            },
            "pg_hba": [
                "local all all trust",
                "host replication replicator 0.0.0.0/0 scram-sha-256",
                "host replication replicator ::/0 scram-sha-256",
                "host all all 0.0.0.0/0 scram-sha-256",
                "host all all ::/0 scram-sha-256",
            ],
            "create_replica_methods": methods,
            "pgbackrest": {
                "command": format!("pgbackrest --config={} --stanza={} --delta restore", config_path(), m.scope),
                "keep_data": true,
                "no_params": true,
            },
            "basebackup": [{ "checkpoint": "fast" }],
            "remove_data_directory_on_rewind_failure": true,
            "remove_data_directory_on_diverged_timelines": true,
        },
        "tags": {
            "nofailover": m.nofailover,
            "nosync": m.nosync,
            "noloadbalance": false,
            "clonefrom": false,
        },
    });
    serde_json::to_string_pretty(&doc).expect("config serialises")
}

pub fn unit(cfg: &Config, m: &Member) -> Unit {
    Unit {
        name: container(&m.scope),
        unit: unit_name(&m.scope),
        description: format!("Celliary PostgreSQL {}", m.scope),
        image: cfg.images.postgres.clone(),
        host_network: true,
        exec: vec![format!("{CONF_DIR}/patroni.yml")],
        env: vec![("PGBACKREST_CONFIG".into(), config_path())],
        volumes: vec![
            format!("{}:{DATA}", container(&m.scope)),
            format!("{}:{CONF_DIR}:ro,Z", host_dir(cfg, &m.scope)),
        ],
        extra: vec!["ShmSize=256m".into()],
        stop_timeout_s: 120,
        ..Unit::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub bucket: String,
    pub region: String,
    pub path: String,
    pub access_key: String,
    pub secret_key: String,
    pub ca_pem: Option<String>,
    pub verify_tls: bool,
    pub path_style: bool,
    pub retention_full: u32,
}

pub fn ca_file(index: usize) -> String {
    format!("{CONF_DIR}/repo{index}-ca.pem")
}

pub fn pgbackrest_conf(scope: &str, port: u16, repos: &[Repo], cipher: &str) -> String {
    let mut g = vec![
        "[global]".to_string(),
        "start-fast=y".into(),
        "process-max=2".into(),
        "compress-type=zst".into(),
        "log-level-console=warn".into(),
        "log-level-file=info".into(),
        "log-path=/var/log/pgbackrest".into(),
        "lock-path=/tmp/pgbackrest".into(),
        "spool-path=/var/spool/pgbackrest".into(),
        "archive-async=y".into(),
        "archive-push-queue-max=4GiB".into(),
        "archive-get-queue-max=256MiB".into(),
    ];
    for (i, r) in repos.iter().enumerate() {
        let n = i + 1;
        g.push(format!("repo{n}-type=s3"));
        g.push(format!("repo{n}-path={}", r.path));
        g.push(format!("repo{n}-s3-bucket={}", r.bucket));
        g.push(format!("repo{n}-s3-endpoint={}", r.host));
        g.push(format!("repo{n}-storage-port={}", r.port));
        g.push(format!("repo{n}-s3-region={}", r.region));
        g.push(format!("repo{n}-s3-key={}", r.access_key));
        g.push(format!("repo{n}-s3-key-secret={}", r.secret_key));
        if r.path_style {
            g.push(format!("repo{n}-s3-uri-style=path"));
        }
        if r.ca_pem.is_some() {
            g.push(format!("repo{n}-storage-ca-file={}", ca_file(n)));
        }
        if !r.verify_tls {
            g.push(format!("repo{n}-storage-verify-tls=n"));
        }
        g.push(format!("repo{n}-cipher-type=aes-256-cbc"));
        g.push(format!("repo{n}-cipher-pass={cipher}"));
        g.push(format!(
            "repo{n}-retention-full={}",
            r.retention_full.max(1)
        ));
        g.push(format!("repo{n}-retention-full-type=count"));
    }
    g.push(String::new());
    g.push(format!("[{scope}]"));
    g.push(format!("pg1-path={PGDATA}"));
    g.push(format!("pg1-port={port}"));
    g.push("pg1-socket-path=/var/run/postgresql".into());
    g.push("pg1-user=postgres".into());
    g.push(String::new());
    g.join("\n")
}

pub fn scram_verifier(password: &str, salt: &[u8], iterations: u32) -> String {
    let salted = pbkdf2_sha256(password.as_bytes(), salt, iterations);
    let client_key = hmac(&salted, b"Client Key");
    let stored_key = Sha256::digest(client_key);
    let server_key = hmac(&salted, b"Server Key");
    format!(
        "SCRAM-SHA-256${iterations}:{}${}:{}",
        B64.encode(salt),
        B64.encode(stored_key),
        B64.encode(server_key)
    )
}

fn hmac(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes keys of any length");
    m.update(msg);
    m.finalize().into_bytes().to_vec()
}

fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> Vec<u8> {
    let mut first = salt.to_vec();
    first.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac(password, &first);
    let mut out = u.clone();
    for _ in 1..iterations {
        u = hmac(password, &u);
        for (o, x) in out.iter_mut().zip(u.iter()) {
            *o ^= x;
        }
    }
    out
}

pub fn quote_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

pub fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

pub fn role_sql(role: &str, verifier: &str) -> String {
    format!(
        "DO $$BEGIN IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = {lit}) THEN CREATE ROLE {id} LOGIN; END IF; END$$; ALTER ROLE {id} WITH LOGIN PASSWORD {pw}",
        lit = quote_literal(role),
        id = quote_ident(role),
        pw = quote_literal(verifier)
    )
}

pub fn database_exists_sql(db: &str) -> String {
    format!(
        "SELECT 1 FROM pg_database WHERE datname = {}",
        quote_literal(db)
    )
}

pub fn create_database_sql(db: &str, owner: &str) -> String {
    format!(
        "CREATE DATABASE {} OWNER {} ENCODING 'UTF8' TEMPLATE template0",
        quote_ident(db),
        quote_ident(owner)
    )
}

pub fn lock_database_sql(db: &str, owner: &str) -> String {
    format!(
        "REVOKE CONNECT, TEMPORARY ON DATABASE {db} FROM PUBLIC; GRANT CONNECT, TEMPORARY ON DATABASE {db} TO {owner}",
        db = quote_ident(db),
        owner = quote_ident(owner)
    )
}

pub fn psql(scope: &str, db: &str, sql: &str) -> Vec<String> {
    vec![
        "exec".into(),
        "-u".into(),
        "postgres".into(),
        container(scope),
        "psql".into(),
        "-h".into(),
        "/var/run/postgresql".into(),
        "-p".into(),
        "PORT".into(),
        "-d".into(),
        db.into(),
        "-v".into(),
        "ON_ERROR_STOP=1".into(),
        "-Atc".into(),
        sql.into(),
    ]
}

pub fn psql_at(scope: &str, port: u16, db: &str, sql: &str) -> Vec<String> {
    psql(scope, db, sql)
        .into_iter()
        .map(|a| if a == "PORT" { port.to_string() } else { a })
        .collect()
}

pub fn pgbackrest(scope: &str, args: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = vec![
        "exec".into(),
        "-u".into(),
        "postgres".into(),
        container(scope),
        "pgbackrest".into(),
        format!("--config={}", config_path()),
        format!("--stanza={scope}"),
    ];
    v.extend(args.iter().map(|s| s.to_string()));
    v
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberStatus {
    pub role: String,
    pub state: String,
    pub timeline: Option<u64>,
    pub lag_bytes: Option<u64>,
    pub sync_standby: bool,
}

impl MemberStatus {
    pub fn is_writer(&self) -> bool {
        matches!(self.role.as_str(), "primary" | "master")
    }

    pub fn is_leader(&self) -> bool {
        self.is_writer() || self.role == "standby_leader"
    }
}

pub fn parse_patroni(v: &Value) -> MemberStatus {
    MemberStatus {
        role: v["role"].as_str().unwrap_or_default().to_string(),
        state: v["state"].as_str().unwrap_or_default().to_string(),
        timeline: v["timeline"].as_u64(),
        lag_bytes: None,
        sync_standby: v["sync_standby"].as_bool().unwrap_or(false),
    }
}

pub fn config_diff(current: &Value, desired: &Value) -> Option<Value> {
    let mut patch = serde_json::Map::new();
    let keys = [
        "synchronous_mode",
        "synchronous_mode_strict",
        "synchronous_node_count",
        "failsafe_mode",
        "slots",
        "standby_cluster",
    ];
    for k in keys {
        let want = desired.get(k).cloned().unwrap_or(Value::Null);
        let have = current.get(k).cloned().unwrap_or(Value::Null);
        let same = match (&want, &have) {
            (Value::Object(w), Value::Object(h)) if k == "slots" => {
                w.keys().all(|x| h.contains_key(x)) && h.keys().all(|x| w.contains_key(x))
            }
            (Value::Object(w), Value::Object(h)) => w.iter().all(|(x, v)| h.get(x) == Some(v)),
            (Value::Null, Value::Object(h)) => h.is_empty(),
            (w, h) => w == h,
        };
        if !same {
            if k == "slots"
                && let (Some(w), Some(h)) = (want.as_object(), have.as_object())
            {
                let mut s = w.clone();
                for x in h.keys() {
                    if !w.contains_key(x) {
                        s.insert(x.clone(), Value::Null);
                    }
                }
                patch.insert(k.into(), Value::Object(s));
                continue;
            }
            patch.insert(k.into(), want);
        }
    }
    let want_params = &desired["postgresql"]["parameters"];
    let have_params = &current["postgresql"]["parameters"];
    let mut params = serde_json::Map::new();
    for k in ["max_slot_wal_keep_size", "archive_command", "archive_mode"] {
        let w = &want_params[k];
        let h = &have_params[k];
        if !w.is_null() && w.to_string().trim_matches('"') != h.to_string().trim_matches('"') {
            params.insert(k.into(), w.clone());
        }
    }
    if !params.is_empty() {
        patch.insert("postgresql".into(), json!({ "parameters": params }));
    }
    (!patch.is_empty()).then_some(Value::Object(patch))
}

pub fn restore_check_script(scope: &str, repo: usize, databases: &[String]) -> String {
    let dbs = databases
        .iter()
        .map(|d| quote_literal(d))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        r#"set -eu
D=$(mktemp -d /tmp/restore.XXXXXX)
chmod 700 "$D"
pgbackrest --config={conf} --stanza={scope} --repo={repo} --pg1-path="$D" --log-level-console=info --type=immediate --target-action=promote --archive-mode=off restore >/tmp/restore.log 2>&1 || {{ tail -5 /tmp/restore.log; exit 3; }}
echo "label=$(sed -n 's/^.*backup set \([0-9A-Z_-]*\).*$/\1/p' /tmp/restore.log | head -1)"
printf 'local all all trust\n' > "$D/pg_hba.conf"
: > "$D/pg_ident.conf"
pg_ctl -D "$D" -l /tmp/restore-pg.log -w -t 1800 -o "-c listen_addresses='' -c port=5999 -c unix_socket_directories=/tmp -c archive_mode=off -c hba_file=$D/pg_hba.conf -c ident_file=$D/pg_ident.conf" start >/dev/null || {{ tail -20 /tmp/restore-pg.log; exit 4; }}
echo "databases=$(psql -h /tmp -p 5999 -d postgres -Atc "select count(*) from pg_database where not datistemplate")"
for db in {dbs}; do
  n=$(psql -h /tmp -p 5999 -d "$db" -Atc "select count(*) from information_schema.tables where table_schema not in ('pg_catalog','information_schema')" 2>/dev/null || echo missing)
  echo "db:$db=$n"
done
pg_ctl -D "$D" -m fast -w stop >/dev/null
rm -rf "$D"
"#,
        conf = config_path()
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreResult {
    pub label: String,
    pub databases: u64,
    pub tables: Vec<(String, String)>,
}

pub fn parse_restore_output(out: &str) -> RestoreResult {
    let mut r = RestoreResult::default();
    for line in out.lines() {
        if let Some(v) = line.strip_prefix("label=") {
            r.label = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("databases=") {
            r.databases = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("db:")
            && let Some((db, n)) = v.split_once('=')
        {
            r.tables.push((db.to_string(), n.trim().to_string()));
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(bootstrap: Bootstrap) -> Member {
        let cfg = Config::default();
        Member {
            scope: "madrid-prod".into(),
            name: ServerId::new("madrid-a-1").unwrap(),
            address: "10.0.0.1".into(),
            dcs: vec!["10.0.0.1:2379".into(), "10.0.0.2:2379".into()],
            port: 15_001,
            rest_port: 15_501,
            nofailover: false,
            nosync: false,
            bootstrap,
            archive: true,
            dynamic: dynamic(
                &cfg,
                "madrid-prod",
                true,
                None,
                &["follow_frankfurt".into()],
            ),
        }
    }

    #[test]
    fn the_patroni_config_asks_for_strict_synchronous_replication_in_the_cell_etcd() {
        let text = patroni_config(&member(Bootstrap::Init), "su", "rep", "rw");
        let v: Value = serde_json::from_str(&text).unwrap();
        let dcs = &v["bootstrap"]["dcs"];
        assert_eq!(dcs["synchronous_mode"], true);
        assert_eq!(dcs["synchronous_mode_strict"], true);
        assert_eq!(dcs["slots"]["follow_frankfurt"]["type"], "physical");
        assert_eq!(
            dcs["postgresql"]["parameters"]["max_slot_wal_keep_size"],
            "8GB"
        );
        assert_eq!(v["etcd3"]["hosts"][1], "10.0.0.2:2379");
        assert_eq!(v["postgresql"]["connect_address"], "10.0.0.1:15001");
        assert!(dcs["standby_cluster"].is_null());
        assert!(v["bootstrap"]["method"].is_null());
    }

    #[test]
    fn standby_and_restore_bootstraps_differ() {
        let t = StandbyTarget {
            hosts: vec!["10.1.0.1".into(), "10.1.0.2".into()],
            port: 15_001,
            slot: "follow_madrid".into(),
        };
        let v: Value = serde_json::from_str(&patroni_config(
            &member(Bootstrap::Standby(t)),
            "a",
            "b",
            "c",
        ))
        .unwrap();
        assert_eq!(
            v["bootstrap"]["dcs"]["standby_cluster"]["host"],
            "10.1.0.1,10.1.0.2"
        );
        let v: Value =
            serde_json::from_str(&patroni_config(&member(Bootstrap::Restore), "a", "b", "c"))
                .unwrap();
        assert_eq!(v["bootstrap"]["method"], "pgbackrest");
        assert_eq!(
            v["bootstrap"]["pgbackrest"]["recovery_conf"]["recovery_target_action"],
            "promote"
        );
    }

    #[test]
    fn scram_verifiers_match_the_rfc_7677_example() {
        let salt = B64.decode("W22ZaJ0SNY7soEsUEjb6gQ==").unwrap();
        let v = scram_verifier("pencil", &salt, 4096);
        assert_eq!(
            v,
            "SCRAM-SHA-256$4096:W22ZaJ0SNY7soEsUEjb6gQ==$WG5d8oPm3OtcPnkdi4Uo7BkeZkBFzpcXkuLmtbsT4qY=:wfPLwcE6nTWhTAmQ7tl2KeoiWGPlZqQxSrmfPwDl2dU="
        );
    }

    #[test]
    fn sql_quotes_names_and_literals() {
        let s = role_sql("shop_main", "SCRAM-SHA-256$x");
        assert!(s.contains("CREATE ROLE \"shop_main\" LOGIN"));
        assert!(s.contains("PASSWORD 'SCRAM-SHA-256$x'"));
        assert_eq!(quote_literal("a'b"), "'a''b'");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn pgbackrest_gets_one_encrypted_repository_per_target() {
        let repo = |id: &str| Repo {
            id: id.into(),
            host: "s3.frankfurt".into(),
            port: 9361,
            bucket: "celliary-backup-madrid".into(),
            region: "celliary".into(),
            path: "/pgbackrest/madrid-prod".into(),
            access_key: "AK".into(),
            secret_key: "SK".into(),
            ca_pem: Some("pem".into()),
            verify_tls: true,
            path_style: true,
            retention_full: 4,
        };
        let c = pgbackrest_conf(
            "madrid-prod",
            15_001,
            &[repo("frankfurt"), repo("extra")],
            "cipher",
        );
        assert!(c.contains("repo2-s3-bucket=celliary-backup-madrid"));
        assert!(c.contains("repo1-cipher-type=aes-256-cbc"));
        assert!(c.contains("repo2-storage-ca-file=/etc/celliary/repo2-ca.pem"));
        assert!(
            c.contains("[madrid-prod]\npg1-path=/var/lib/postgresql/data/pgdata\npg1-port=15001")
        );
    }

    #[test]
    fn config_diffs_cover_promotion_slots_and_parameters() {
        let cfg = Config::default();
        let t = StandbyTarget {
            hosts: vec!["h".into()],
            port: 1,
            slot: "s".into(),
        };
        let standby = dynamic(&cfg, "x", true, Some(&t), &[]);
        let primary = dynamic(&cfg, "x", true, None, &["follow_a".into()]);
        assert_eq!(config_diff(&primary, &primary), None);
        let p = config_diff(&standby, &primary).unwrap();
        assert!(p["standby_cluster"].is_null());
        assert_eq!(p["slots"]["follow_a"]["type"], "physical");
        let back = config_diff(&primary, &standby).unwrap();
        assert_eq!(back["standby_cluster"]["host"], "h");
        assert!(back["slots"]["follow_a"].is_null());
        let mut cur = primary.clone();
        cur["postgresql"]["parameters"]["archive_command"] = json!("/bin/true");
        let p = config_diff(&cur, &primary).unwrap();
        assert!(
            p["postgresql"]["parameters"]["archive_command"]
                .as_str()
                .unwrap()
                .contains("archive-push")
        );
    }

    #[test]
    fn restore_output_parses() {
        let r = parse_restore_output("label=20261210-101010F\ndatabases=3\ndb:shop_main=12\n");
        assert_eq!(r.label, "20261210-101010F");
        assert_eq!(r.databases, 3);
        assert_eq!(r.tables, vec![("shop_main".to_string(), "12".to_string())]);
        assert!(restore_check_script("madrid-prod", 1, &["shop_main".into()]).contains("--repo=1"));
    }
}
