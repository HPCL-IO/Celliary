use crate::config::Config;
use crate::naming;
use crate::quadlet::Unit;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use celliary_core::*;
use serde_json::{Value, json};
use std::time::Duration;

pub const ROOT: &str = "iggy";

pub fn unit_name(key: &str) -> String {
    format!("iggy-{key}")
}

pub fn container(key: &str) -> String {
    naming::container(&[&unit_name(key)])
}

pub fn secrets_file(cfg: &Config, key: &str) -> String {
    format!("{}/iggy/{key}/secrets.env", cfg.data_root)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IggyPorts {
    pub tcp: u16,
    pub http: u16,
    pub replica: u16,
}

pub fn ports(cfg: &Config, slot: u16) -> IggyPorts {
    IggyPorts {
        tcp: cfg.ports.iggy_tcp + slot,
        http: cfg.ports.iggy_http + slot,
        replica: cfg.ports.iggy_replica + slot,
    }
}

pub fn env(
    key: &str,
    me: &ServerInfo,
    members: &[ServerInfo],
    p: IggyPorts,
) -> Vec<(String, String)> {
    let mut e: Vec<(String, String)> = vec![
        ("IGGY_PATH".into(), "/data".into()),
        ("IGGY_TCP_ADDRESS".into(), format!("0.0.0.0:{}", p.tcp)),
        ("IGGY_HTTP_ADDRESS".into(), format!("0.0.0.0:{}", p.http)),
        ("IGGY_QUIC_ENABLED".into(), "false".into()),
        ("IGGY_WEBSOCKET_ENABLED".into(), "false".into()),
        ("IGGY_NODE_ADVERTISED_ADDRESS".into(), me.address.clone()),
        ("IGGY_ROOT_USERNAME".into(), ROOT.into()),
    ];
    if members.len() > 1 {
        e.push(("IGGY_CLUSTER_ENABLED".into(), "true".into()));
        e.push(("IGGY_CLUSTER_NAME".into(), key.into()));
        e.push(("IGGY_CLUSTER_AUTH_ENABLED".into(), "true".into()));
        for (i, m) in members.iter().enumerate() {
            let pre = format!("IGGY_CLUSTER_NODES_{i}_");
            e.push((format!("{pre}NAME"), m.id.to_string()));
            e.push((format!("{pre}IP"), m.address.clone()));
            e.push((format!("{pre}REPLICA_ID"), i.to_string()));
            e.push((format!("{pre}PORTS_TCP"), p.tcp.to_string()));
            e.push((format!("{pre}PORTS_HTTP"), p.http.to_string()));
            e.push((format!("{pre}PORTS_TCP_REPLICA"), p.replica.to_string()));
        }
    }
    e
}

pub fn unit(
    cfg: &Config,
    key: &str,
    me: &ServerInfo,
    members: &[ServerInfo],
    p: IggyPorts,
) -> Unit {
    let index = members.iter().position(|m| m.id == me.id).unwrap_or(0);
    Unit {
        name: container(key),
        unit: unit_name(key),
        description: format!("Celliary Apache Iggy {key}"),
        image: cfg.images.iggy.clone(),
        host_network: true,
        exec: if members.len() > 1 {
            vec!["--replica-id".into(), index.to_string()]
        } else {
            Vec::new()
        },
        env: env(key, me, members, p),
        env_files: vec![secrets_file(cfg, key)],
        volumes: vec![format!("{}:/data", container(key))],
        extra: vec!["SeccompProfile=unconfined".into()],
        stop_timeout_s: 60,
        ..Unit::default()
    }
}

pub fn secrets_env(root_password: &str, cluster_secret: &str) -> String {
    format!(
        "IGGY_ROOT_PASSWORD={root_password}\nIGGY_CLUSTER_AUTH_SHARED_SECRET={cluster_secret}\nIGGY_HTTP_JWT_ENCODING_SECRET={cluster_secret}\nIGGY_HTTP_JWT_DECODING_SECRET={cluster_secret}\n"
    )
}

pub fn user_name(cell: &CellId, app: &AppId) -> String {
    let n = format!("{cell}-{app}");
    if n.len() <= 50 {
        n
    } else {
        format!("{}-{}", &n[..41], naming::short_hash(&n))
    }
}

pub struct Client {
    pub base: String,
    http: reqwest::Client,
    token: Option<String>,
}

impl Client {
    pub fn new(base: &str) -> Result<Self, String> {
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .map_err(|e| e.to_string())?,
            token: None,
        })
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(u16, Value), String> {
        let mut r = self.http.request(method, format!("{}{path}", self.base));
        if let Some(t) = &self.token {
            r = r.bearer_auth(t);
        }
        if let Some(b) = body {
            r = r.json(&b);
        }
        let resp = r
            .send()
            .await
            .map_err(|e| format!("iggy {}: {e}", self.base))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        let v = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok((status, v))
    }

    pub async fn login(&mut self, user: &str, password: &str) -> Result<(), String> {
        let (st, v) = self
            .call(
                reqwest::Method::POST,
                "/users/login",
                Some(json!({ "username": user, "password": password })),
            )
            .await?;
        if st != 200 {
            return Err(format!("iggy login: HTTP {st}: {v}"));
        }
        self.token = v["access_token"]["token"].as_str().map(String::from);
        self.token
            .as_ref()
            .map(|_| ())
            .ok_or_else(|| format!("iggy login: no token in {v}"))
    }

    pub async fn ensure_stream(&self, name: &str) -> Result<(), String> {
        let (st, _) = self
            .call(reqwest::Method::GET, &format!("/streams/{name}"), None)
            .await?;
        if st == 200 {
            return Ok(());
        }
        let (st, v) = self
            .call(
                reqwest::Method::POST,
                "/streams",
                Some(json!({ "name": name })),
            )
            .await?;
        if (200..300).contains(&st) {
            Ok(())
        } else {
            Err(format!("iggy stream {name}: HTTP {st}: {v}"))
        }
    }

    pub async fn ensure_topic(
        &self,
        stream: &str,
        topic: &str,
        partitions: u32,
    ) -> Result<(), String> {
        let (st, _) = self
            .call(
                reqwest::Method::GET,
                &format!("/streams/{stream}/topics/{topic}"),
                None,
            )
            .await?;
        if st == 200 {
            return Ok(());
        }
        let (st, v) = self
            .call(
                reqwest::Method::POST,
                &format!("/streams/{stream}/topics"),
                Some(json!({
                    "name": topic,
                    "partitions_count": partitions.max(1),
                })),
            )
            .await?;
        if (200..300).contains(&st) {
            Ok(())
        } else {
            Err(format!("iggy topic {stream}/{topic}: HTTP {st}: {v}"))
        }
    }

    pub async fn ensure_user(
        &self,
        user: &str,
        password: &str,
        stream: &str,
    ) -> Result<(), String> {
        let (st, _) = self
            .call(reqwest::Method::GET, &format!("/users/{user}"), None)
            .await?;
        if st != 200 {
            let (st, v) = self
                .call(
                    reqwest::Method::POST,
                    "/users",
                    Some(json!({
                        "username": user,
                        "password": password,
                        "status": "active",
                        "permissions": {
                            "global": {
                                "manage_servers": false,
                                "read_servers": false,
                                "manage_users": false,
                                "read_users": false,
                                "manage_streams": false,
                                "read_streams": false,
                                "manage_topics": false,
                                "read_topics": false,
                                "poll_messages": false,
                                "send_messages": false,
                            },
                            "streams": null,
                        },
                    })),
                )
                .await?;
            if !(200..300).contains(&st) {
                return Err(format!("iggy user {user}: HTTP {st}: {v}"));
            }
        }
        let stream_id = self.stream_id(stream).await?;
        let mut streams = serde_json::Map::new();
        streams.insert(
            stream_id.to_string(),
            json!({
                "manage_stream": false,
                "read_stream": true,
                "manage_topics": false,
                "read_topics": true,
                "poll_messages": true,
                "send_messages": true,
                "topics": null,
            }),
        );
        let (st, v) = self
            .call(
                reqwest::Method::PUT,
                &format!("/users/{user}/permissions"),
                Some(json!({ "permissions": {
                    "global": {
                        "manage_servers": false, "read_servers": false, "manage_users": false,
                        "read_users": false, "manage_streams": false, "read_streams": false,
                        "manage_topics": false, "read_topics": false, "poll_messages": false,
                        "send_messages": false,
                    },
                    "streams": Value::Object(streams),
                }})),
            )
            .await?;
        if (200..300).contains(&st) {
            Ok(())
        } else {
            Err(format!("iggy permissions {user}: HTTP {st}: {v}"))
        }
    }

    pub async fn stream_id(&self, name: &str) -> Result<u64, String> {
        let (st, v) = self
            .call(reqwest::Method::GET, &format!("/streams/{name}"), None)
            .await?;
        if st != 200 {
            return Err(format!("iggy stream {name}: HTTP {st}: {v}"));
        }
        v["id"]
            .as_u64()
            .ok_or_else(|| format!("iggy stream {name}: no id in {v}"))
    }

    pub async fn send(&self, stream: &str, topic: &str, payload: &[u8]) -> Result<(), String> {
        let (st, v) = self
            .call(
                reqwest::Method::POST,
                &format!("/streams/{stream}/topics/{topic}/messages"),
                Some(json!({
                    "partitioning": { "kind": "balanced", "value": "" },
                    "messages": [{ "id": 0, "payload": B64.encode(payload) }],
                })),
            )
            .await?;
        if (200..300).contains(&st) {
            Ok(())
        } else {
            Err(format!("iggy send: HTTP {st}: {v}"))
        }
    }

    pub async fn poll(&self, stream: &str, topic: &str) -> Result<Vec<Vec<u8>>, String> {
        let (st, v) = self
            .call(
                reqwest::Method::GET,
                &format!(
                    "/streams/{stream}/topics/{topic}/messages?consumer_id=1&partition_id=0&kind=offset&value=0&count=100&auto_commit=false"
                ),
                None,
            )
            .await?;
        if st != 200 {
            return Err(format!("iggy poll: HTTP {st}: {v}"));
        }
        Ok(v["messages"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m["payload"].as_str())
                    .filter_map(|p| B64.decode(p).ok())
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn ping(&self) -> Result<u16, String> {
        Ok(self.call(reqwest::Method::GET, "/ping", None).await?.0)
    }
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
    fn three_replicas_form_a_cluster_and_one_runs_alone() {
        let cfg = Config::default();
        let m = vec![
            server("a", "10.0.0.1"),
            server("b", "10.0.0.2"),
            server("c", "10.0.0.3"),
        ];
        let p = ports(&cfg, 7);
        let u = unit(&cfg, "madrid-prod", &m[1], &m, p).render();
        assert!(u.unit.contains("Exec=--replica-id 1"));
        assert!(u.unit.contains("IGGY_CLUSTER_NODES_2_IP=10.0.0.3"));
        assert!(u.unit.contains("IGGY_TCP_ADDRESS=0.0.0.0:16007"));
        assert!(!u.unit.contains("IGGY_ROOT_PASSWORD"));
        let single = unit(&cfg, "madrid-prod", &m[0], &m[..1], p).render();
        assert!(!single.unit.contains("CLUSTER_ENABLED"));
        assert!(!single.unit.contains("Exec="));
    }

    #[test]
    fn user_names_are_bounded() {
        let long = AppId::new("a".repeat(60)).unwrap();
        assert!(user_name(&CellId::new("madrid").unwrap(), &long).len() <= 50);
    }
}
