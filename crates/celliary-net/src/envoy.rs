use crate::NetError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;

pub const LDS_FILE: &str = "lds.json";
pub const CDS_FILE: &str = "cds.json";
pub const BOOTSTRAP_FILE: &str = "envoy.json";
const LISTENER: &str = "type.googleapis.com/envoy.config.listener.v3.Listener";
const CLUSTER: &str = "type.googleapis.com/envoy.config.cluster.v3.Cluster";
const HCM: &str = "type.googleapis.com/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager";
const ROUTER: &str = "type.googleapis.com/envoy.extensions.filters.http.router.v3.Router";
const TCP_PROXY: &str =
    "type.googleapis.com/envoy.extensions.filters.network.tcp_proxy.v3.TcpProxy";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvoyProtocol {
    Http,
    Tcp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upstream {
    pub instance: String,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvoyRoute {
    pub name: String,
    pub listen: SocketAddr,
    pub protocol: EnvoyProtocol,
    pub active: Upstream,
    pub health_path: Option<String>,
    pub drain_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switch {
    pub route: EnvoyRoute,
    pub retired: Upstream,
    pub stop_at_ms: u64,
}

impl EnvoyRoute {
    pub fn switch_to(&self, next: Upstream, now_ms: u64) -> Switch {
        let mut route = self.clone();
        let retired = std::mem::replace(&mut route.active, next);
        Switch {
            route,
            retired,
            stop_at_ms: now_ms.saturating_add(self.drain_ms),
        }
    }

    fn listener(&self) -> Value {
        let filter = match self.protocol {
            EnvoyProtocol::Http => json!({
                "name": "envoy.filters.network.http_connection_manager",
                "typed_config": {
                    "@type": HCM,
                    "stat_prefix": self.name,
                    "codec_type": "AUTO",
                    "drain_timeout": duration(self.drain_ms),
                    "upgrade_configs": [{ "upgrade_type": "websocket" }],
                    "route_config": {
                        "name": self.name,
                        "validate_clusters": false,
                        "virtual_hosts": [{
                            "name": self.name,
                            "domains": ["*"],
                            "routes": [{ "match": { "prefix": "/" }, "route": { "cluster": self.name, "timeout": "0s" } }],
                        }],
                    },
                    "http_filters": [{ "name": "envoy.filters.http.router", "typed_config": { "@type": ROUTER } }],
                },
            }),
            EnvoyProtocol::Tcp => json!({
                "name": "envoy.filters.network.tcp_proxy",
                "typed_config": { "@type": TCP_PROXY, "stat_prefix": self.name, "cluster": self.name },
            }),
        };
        json!({
            "@type": LISTENER,
            "name": self.name,
            "address": socket(self.listen.ip(), self.listen.port()),
            "filter_chains": [{ "filters": [filter] }],
        })
    }

    fn cluster(&self) -> Value {
        let mut cluster = json!({
            "@type": CLUSTER,
            "name": self.name,
            "type": "STATIC",
            "connect_timeout": "1s",
            "lb_policy": "ROUND_ROBIN",
            "load_assignment": {
                "cluster_name": self.name,
                "endpoints": [{
                    "lb_endpoints": [{
                        "endpoint": { "address": socket(IpAddr::V4(Ipv4Addr::LOCALHOST), self.active.port) },
                        "metadata": { "filter_metadata": { "celliary": { "instance": self.active.instance } } },
                    }],
                }],
            },
        });
        if let Some(path) = &self.health_path {
            cluster["health_checks"] = json!([{
                "timeout": "1s",
                "interval": "5s",
                "unhealthy_threshold": 2,
                "healthy_threshold": 1,
                "http_health_check": { "path": path },
            }]);
        }
        cluster
    }
}

pub fn lds_json(routes: &[EnvoyRoute]) -> Result<String, NetError> {
    Ok(discovery(
        sorted(routes)?
            .into_iter()
            .map(EnvoyRoute::listener)
            .collect(),
    ))
}

pub fn cds_json(routes: &[EnvoyRoute]) -> Result<String, NetError> {
    Ok(discovery(
        sorted(routes)?
            .into_iter()
            .map(EnvoyRoute::cluster)
            .collect(),
    ))
}

pub fn bootstrap_json(node: &str, cluster: &str, dir: &str, admin: SocketAddr) -> String {
    let dir = dir.trim_end_matches('/');
    let source = |file: &str| {
        json!({
            "resource_api_version": "V3",
            "path_config_source": { "path": format!("{dir}/{file}"), "watched_directory": { "path": dir } },
        })
    };
    pretty(&json!({
        "node": { "id": node, "cluster": cluster },
        "dynamic_resources": { "lds_config": source(LDS_FILE), "cds_config": source(CDS_FILE) },
        "admin": { "address": socket(admin.ip(), admin.port()) },
        "overload_manager": {
            "resource_monitors": [{
                "name": "envoy.resource_monitors.global_downstream_max_connections",
                "typed_config": {
                    "@type": "type.googleapis.com/envoy.extensions.resource_monitors.downstream_connections.v3.DownstreamConnectionsConfig",
                    "max_active_downstream_connections": 50000,
                },
            }],
        },
    }))
}

pub fn write_atomic(dir: &Path, name: &str, content: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name:?} is not a plain file name"),
        ));
    }
    let mut file = tempfile::Builder::new()
        .prefix(".celliary-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name)).map_err(|e| e.error)?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub const EDGE_HTTP_LISTENER: &str = "celliary-edge-http";
pub const EDGE_HTTPS_LISTENER: &str = "celliary-edge-https";
pub const EDGE_ACME_CLUSTER: &str = "celliary-edge-acme";
pub const ACME_CHALLENGE_PREFIX: &str = "/.well-known/acme-challenge/";
const DOWNSTREAM_TLS: &str =
    "type.googleapis.com/envoy.extensions.transport_sockets.tls.v3.DownstreamTlsContext";
const TLS_SECRET: &str = "type.googleapis.com/envoy.extensions.transport_sockets.tls.v3.Secret";
const TLS_INSPECTOR: &str =
    "type.googleapis.com/envoy.extensions.filters.listener.tls_inspector.v3.TlsInspector";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeSite {
    pub name: String,
    pub domains: Vec<String>,
    pub upstreams: Vec<SocketAddr>,
    pub tls: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub http: SocketAddr,
    pub https: SocketAddr,
    pub acme: SocketAddr,
    pub dir: String,
    pub sites: Vec<EdgeSite>,
}

pub fn sds_file(site: &str) -> String {
    format!("{site}.sds.json")
}

pub fn sds_json(site: &str, chain_pem: &str, key_pem: &str) -> String {
    discovery(vec![json!({
        "@type": TLS_SECRET,
        "name": site,
        "tls_certificate": {
            "certificate_chain": { "inline_string": chain_pem },
            "private_key": { "inline_string": key_pem },
        },
    })])
}

impl Edge {
    fn checked(&self) -> Result<Vec<&EdgeSite>, NetError> {
        let (mut names, mut domains) = (BTreeSet::new(), BTreeSet::new());
        for s in &self.sites {
            let bad = |reason: String| {
                Err(NetError::InvalidRoute {
                    name: s.name.clone(),
                    reason,
                })
            };
            if s.name.is_empty()
                || !s
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
            {
                return bad("use only letters, digits, '.', '_' and '-'".into());
            }
            if s.name.starts_with("celliary-edge") || !names.insert(&s.name) {
                return bad("the site name is reserved or used twice".into());
            }
            if s.domains.is_empty() {
                return bad("a site needs at least one domain".into());
            }
            for d in &s.domains {
                if !valid_domain(d) {
                    return bad(format!("{d:?} is not a domain name"));
                }
                if !domains.insert(d.to_ascii_lowercase()) {
                    return bad(format!("domain {d} is served twice"));
                }
            }
            if s.upstreams.iter().any(|u| u.port() == 0) {
                return bad("an upstream has port 0".into());
            }
        }
        if self.http.port() == 0 || self.https.port() == 0 || self.acme.port() == 0 {
            return Err(NetError::InvalidRoute {
                name: EDGE_HTTP_LISTENER.into(),
                reason: "edge ports must not be 0".into(),
            });
        }
        if self.http == self.https {
            return Err(NetError::InvalidRoute {
                name: EDGE_HTTP_LISTENER.into(),
                reason: "HTTP and HTTPS listen on the same address".into(),
            });
        }
        let mut list: Vec<&EdgeSite> = self.sites.iter().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(list)
    }

    fn acme_route() -> Value {
        json!({ "match": { "prefix": ACME_CHALLENGE_PREFIX }, "route": { "cluster": EDGE_ACME_CLUSTER, "timeout": "10s" } })
    }

    fn http_listener(&self, sites: &[&EdgeSite]) -> Value {
        let mut hosts: Vec<Value> = sites
            .iter()
            .map(|s| {
                let rest = if s.tls {
                    json!({ "match": { "prefix": "/" }, "redirect": { "https_redirect": true, "response_code": "MOVED_PERMANENTLY" } })
                } else {
                    json!({ "match": { "prefix": "/" }, "route": { "cluster": s.name, "timeout": "0s" } })
                };
                json!({
                    "name": s.name,
                    "domains": s.domains,
                    "routes": [Self::acme_route(), rest],
                })
            })
            .collect();
        hosts.push(json!({
            "name": "celliary-edge-default",
            "domains": ["*"],
            "routes": [
                Self::acme_route(),
                { "match": { "prefix": "/" }, "direct_response": { "status": 404 } },
            ],
        }));
        json!({
            "@type": LISTENER,
            "name": EDGE_HTTP_LISTENER,
            "address": socket(self.http.ip(), self.http.port()),
            "filter_chains": [{ "filters": [http_manager(EDGE_HTTP_LISTENER, hosts)] }],
        })
    }

    fn https_listener(&self, sites: &[&EdgeSite]) -> Option<Value> {
        let chains: Vec<Value> = sites
            .iter()
            .filter(|s| s.tls)
            .map(|s| {
                let host = json!({
                    "name": s.name,
                    "domains": s.domains,
                    "routes": [{ "match": { "prefix": "/" }, "route": { "cluster": s.name, "timeout": "0s" } }],
                });
                json!({
                    "filter_chain_match": { "server_names": s.domains },
                    "transport_socket": {
                        "name": "envoy.transport_sockets.tls",
                        "typed_config": {
                            "@type": DOWNSTREAM_TLS,
                            "common_tls_context": {
                                "alpn_protocols": ["h2", "http/1.1"],
                                "tls_certificate_sds_secret_configs": [{
                                    "name": s.name,
                                    "sds_config": {
                                        "resource_api_version": "V3",
                                        "path_config_source": {
                                            "path": format!("{}/{}", self.dir.trim_end_matches('/'), sds_file(&s.name)),
                                            "watched_directory": { "path": self.dir.trim_end_matches('/') },
                                        },
                                    },
                                }],
                            },
                        },
                    },
                    "filters": [http_manager(&format!("{EDGE_HTTPS_LISTENER}-{}", s.name), vec![host])],
                })
            })
            .collect();
        if chains.is_empty() {
            return None;
        }
        Some(json!({
            "@type": LISTENER,
            "name": EDGE_HTTPS_LISTENER,
            "address": socket(self.https.ip(), self.https.port()),
            "listener_filters": [{ "name": "envoy.filters.listener.tls_inspector", "typed_config": { "@type": TLS_INSPECTOR } }],
            "filter_chains": chains,
        }))
    }
}

pub fn edge_lds_json(edge: &Edge) -> Result<String, NetError> {
    let sites = edge.checked()?;
    let mut listeners = vec![edge.http_listener(&sites)];
    listeners.extend(edge.https_listener(&sites));
    Ok(discovery(listeners))
}

pub fn edge_cds_json(edge: &Edge) -> Result<String, NetError> {
    let sites = edge.checked()?;
    let cluster = |name: &str, upstreams: &[SocketAddr]| {
        json!({
            "@type": CLUSTER,
            "name": name,
            "type": "STATIC",
            "connect_timeout": "2s",
            "lb_policy": "ROUND_ROBIN",
            "load_assignment": {
                "cluster_name": name,
                "endpoints": [{
                    "lb_endpoints": upstreams
                        .iter()
                        .map(|u| json!({ "endpoint": { "address": socket(u.ip(), u.port()) } }))
                        .collect::<Vec<_>>(),
                }],
            },
        })
    };
    let mut clusters = vec![cluster(EDGE_ACME_CLUSTER, &[edge.acme])];
    clusters.extend(sites.iter().map(|s| cluster(&s.name, &s.upstreams)));
    Ok(discovery(clusters))
}

pub fn valid_domain(d: &str) -> bool {
    let body = d.strip_prefix("*.").unwrap_or(d);
    !body.is_empty()
        && body.len() <= 253
        && body.split('.').count() >= 2
        && body.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

fn http_manager(stat: &str, virtual_hosts: Vec<Value>) -> Value {
    json!({
        "name": "envoy.filters.network.http_connection_manager",
        "typed_config": {
            "@type": HCM,
            "stat_prefix": stat,
            "codec_type": "AUTO",
            "strip_any_host_port": true,
            "upgrade_configs": [{ "upgrade_type": "websocket" }],
            "route_config": { "name": stat, "validate_clusters": false, "virtual_hosts": virtual_hosts },
            "http_filters": [{ "name": "envoy.filters.http.router", "typed_config": { "@type": ROUTER } }],
        },
    })
}

fn sorted(routes: &[EnvoyRoute]) -> Result<Vec<&EnvoyRoute>, NetError> {
    let (mut names, mut listens) = (BTreeSet::new(), BTreeSet::new());
    for r in routes {
        let bad = |reason: &str| {
            Err(NetError::InvalidRoute {
                name: r.name.clone(),
                reason: reason.into(),
            })
        };
        if r.name.is_empty()
            || !r
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        {
            return bad("use only letters, digits, '.', '_' and '-'");
        }
        if !names.insert(&r.name) {
            return bad("the name is used twice");
        }
        if r.listen.port() == 0 || !listens.insert(r.listen) {
            return bad("the listen address is taken or has port 0");
        }
        if r.active.port == 0 {
            return bad("the upstream port is 0");
        }
        if r.health_path.as_ref().is_some_and(|p| !p.starts_with('/')) {
            return bad("the health path must start with '/'");
        }
    }
    let mut list: Vec<&EnvoyRoute> = routes.iter().collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(list)
}

fn discovery(resources: Vec<Value>) -> String {
    let digest = Sha256::digest(serde_json::to_vec(&resources).expect("JSON values serialize"));
    let version: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    pretty(&json!({ "version_info": version, "resources": resources }))
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("JSON values serialize")
}

fn socket(ip: IpAddr, port: u16) -> Value {
    json!({ "socket_address": { "address": ip.to_string(), "port_value": port } })
}

fn duration(ms: u64) -> String {
    format!("{}.{:03}s", ms / 1000, ms % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn web(instance: &str, port: u16) -> EnvoyRoute {
        EnvoyRoute {
            name: "production.crm.web".into(),
            listen: "0.0.0.0:8080".parse().unwrap(),
            protocol: EnvoyProtocol::Http,
            active: Upstream {
                instance: instance.into(),
                port,
            },
            health_path: Some("/readyz".into()),
            drain_ms: 30_000,
        }
    }

    fn db() -> EnvoyRoute {
        EnvoyRoute {
            name: "production.crm.db".into(),
            listen: "[::1]:6432".parse().unwrap(),
            protocol: EnvoyProtocol::Tcp,
            active: Upstream {
                instance: "pg-1".into(),
                port: 15432,
            },
            health_path: None,
            drain_ms: 1500,
        }
    }

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn listeners_route_http_and_tcp() {
        let lds = parse(&lds_json(&[web("blue", 18080), db()]).unwrap());
        assert_eq!(lds["version_info"].as_str().unwrap().len(), 16);
        let resources = lds["resources"].as_array().unwrap();
        assert_eq!(resources.len(), 2);
        assert!(resources.iter().all(|r| r["@type"] == LISTENER));
        let (db, web) = (&resources[0], &resources[1]);
        assert_eq!(db["name"], "production.crm.db");
        assert_eq!(
            db["address"]["socket_address"],
            json!({ "address": "::1", "port_value": 6432 })
        );
        let tcp = &db["filter_chains"][0]["filters"][0];
        assert_eq!(tcp["name"], "envoy.filters.network.tcp_proxy");
        assert_eq!(tcp["typed_config"]["@type"], TCP_PROXY);
        assert_eq!(tcp["typed_config"]["cluster"], "production.crm.db");
        let hcm = &web["filter_chains"][0]["filters"][0]["typed_config"];
        assert_eq!(hcm["@type"], HCM);
        assert_eq!(hcm["drain_timeout"], "30.000s");
        assert_eq!(hcm["route_config"]["validate_clusters"], false);
        assert_eq!(
            hcm["route_config"]["virtual_hosts"][0]["routes"][0]["route"]["cluster"],
            "production.crm.web"
        );
        assert_eq!(hcm["http_filters"][0]["typed_config"]["@type"], ROUTER);
    }

    #[test]
    fn clusters_point_at_the_active_instance() {
        let cds = parse(&cds_json(&[web("blue", 18080), db()]).unwrap());
        let resources = cds["resources"].as_array().unwrap();
        assert!(
            resources
                .iter()
                .all(|r| r["@type"] == CLUSTER && r["type"] == "STATIC")
        );
        let (db, web) = (&resources[0], &resources[1]);
        let endpoint = &web["load_assignment"]["endpoints"][0]["lb_endpoints"][0];
        assert_eq!(
            endpoint["endpoint"]["address"]["socket_address"],
            json!({ "address": "127.0.0.1", "port_value": 18080 })
        );
        assert_eq!(
            endpoint["metadata"]["filter_metadata"]["celliary"]["instance"],
            "blue"
        );
        assert_eq!(
            web["health_checks"][0]["http_health_check"]["path"],
            "/readyz"
        );
        assert_eq!(web["connect_timeout"], "1s");
        assert!(db.get("health_checks").is_none());
        assert_eq!(
            db["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"]["address"]["socket_address"]
                ["port_value"],
            15432
        );
    }

    #[test]
    fn switching_blue_to_green_changes_only_the_cluster_endpoint() {
        let blue = web("blue", 18080);
        let switch = blue.switch_to(
            Upstream {
                instance: "green".into(),
                port: 18081,
            },
            1_000,
        );
        assert_eq!(switch.retired, blue.active);
        assert_eq!(switch.stop_at_ms, 31_000);
        let green = switch.route;
        assert_eq!(
            lds_json(&[blue.clone(), db()]).unwrap(),
            lds_json(&[green.clone(), db()]).unwrap()
        );
        let before = parse(&cds_json(&[blue, db()]).unwrap());
        let after = parse(&cds_json(&[green, db()]).unwrap());
        assert_ne!(before["version_info"], after["version_info"]);
        assert_eq!(before["resources"][0], after["resources"][0]);
        let strip = |mut cluster: Value| {
            let endpoints = cluster["load_assignment"]["endpoints"].take();
            (cluster, endpoints)
        };
        let (rest_before, endpoints_before) = strip(before["resources"][1].clone());
        let (rest_after, endpoints_after) = strip(after["resources"][1].clone());
        assert_eq!(rest_before, rest_after);
        assert_ne!(endpoints_before, endpoints_after);
        let lb = &endpoints_after[0]["lb_endpoints"][0];
        assert_eq!(
            lb["endpoint"]["address"]["socket_address"]["port_value"],
            18081
        );
        assert_eq!(
            lb["metadata"]["filter_metadata"]["celliary"]["instance"],
            "green"
        );
    }

    #[test]
    fn bootstrap_watches_the_config_directory() {
        let text = bootstrap_json(
            "mad-a-1",
            "mad",
            "/etc/celliary/envoy/",
            "127.0.0.1:9901".parse().unwrap(),
        );
        let boot = parse(&text);
        assert_eq!(boot["node"], json!({ "id": "mad-a-1", "cluster": "mad" }));
        for (key, file) in [("lds_config", LDS_FILE), ("cds_config", CDS_FILE)] {
            let source = &boot["dynamic_resources"][key];
            assert_eq!(source["resource_api_version"], "V3");
            assert_eq!(
                source["path_config_source"]["path"],
                format!("/etc/celliary/envoy/{file}")
            );
            assert_eq!(
                source["path_config_source"]["watched_directory"]["path"],
                "/etc/celliary/envoy"
            );
        }
        assert_eq!(
            boot["admin"]["address"]["socket_address"]["port_value"],
            9901
        );
    }

    #[test]
    fn rejects_inconsistent_routes() {
        let invalid =
            |routes: &[EnvoyRoute]| matches!(lds_json(routes), Err(NetError::InvalidRoute { .. }));
        assert!(invalid(&[web("blue", 18080), web("green", 18081)]));
        assert!(invalid(&[
            web("blue", 18080),
            EnvoyRoute {
                name: "other".into(),
                ..web("blue", 18081)
            }
        ]));
        assert!(invalid(&[EnvoyRoute {
            health_path: Some("readyz".into()),
            ..web("blue", 1)
        }]));
        assert!(invalid(&[EnvoyRoute {
            name: "bad name".into(),
            ..web("blue", 1)
        }]));
        assert!(invalid(&[web("blue", 0)]));
        assert!(cds_json(&[]).is_ok());
    }

    #[test]
    fn writes_files_atomically() {
        let dir = tempfile::tempdir().unwrap();
        write_atomic(dir.path(), CDS_FILE, "first").unwrap();
        write_atomic(dir.path(), CDS_FILE, "second").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join(CDS_FILE)).unwrap(),
            "second"
        );
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [CDS_FILE]);
        for bad in ["", "..", "a/b", "a\\b"] {
            assert_eq!(
                write_atomic(dir.path(), bad, "x").unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert!(write_atomic(&dir.path().join("missing"), CDS_FILE, "x").is_err());
    }

    fn edge(sites: Vec<EdgeSite>) -> Edge {
        Edge {
            http: "0.0.0.0:80".parse().unwrap(),
            https: "0.0.0.0:443".parse().unwrap(),
            acme: "10.0.0.5:7401".parse().unwrap(),
            dir: "/etc/celliary-edge/".into(),
            sites,
        }
    }

    fn site(name: &str, domain: &str, tls: bool) -> EdgeSite {
        EdgeSite {
            name: name.into(),
            domains: vec![domain.into()],
            upstreams: vec!["127.0.0.1:20001".parse().unwrap()],
            tls,
        }
    }

    #[test]
    fn edge_redirects_to_https_and_routes_acme_challenges_to_the_agent() {
        let e = edge(vec![
            site("crm.example.org", "crm.example.org", true),
            site("new.example.org", "new.example.org", false),
        ]);
        let lds = parse(&edge_lds_json(&e).unwrap());
        let listeners = lds["resources"].as_array().unwrap();
        assert_eq!(listeners.len(), 2);
        let http = &listeners[0];
        assert_eq!(http["name"], EDGE_HTTP_LISTENER);
        assert_eq!(http["address"]["socket_address"]["port_value"], 80);
        let hosts =
            http["filter_chains"][0]["filters"][0]["typed_config"]["route_config"]["virtual_hosts"]
                .as_array()
                .unwrap();
        assert_eq!(hosts.len(), 3);
        for host in hosts {
            assert_eq!(host["routes"][0]["match"]["prefix"], ACME_CHALLENGE_PREFIX);
            assert_eq!(host["routes"][0]["route"]["cluster"], EDGE_ACME_CLUSTER);
        }
        assert_eq!(hosts[0]["routes"][1]["redirect"]["https_redirect"], true);
        assert_eq!(hosts[1]["routes"][1]["route"]["cluster"], "new.example.org");
        assert_eq!(hosts[2]["domains"], json!(["*"]));
        assert_eq!(hosts[2]["routes"][1]["direct_response"]["status"], 404);
        let https = &listeners[1];
        assert_eq!(https["name"], EDGE_HTTPS_LISTENER);
        let chains = https["filter_chains"].as_array().unwrap();
        assert_eq!(chains.len(), 1);
        assert_eq!(
            chains[0]["filter_chain_match"]["server_names"],
            json!(["crm.example.org"])
        );
        let sds = &chains[0]["transport_socket"]["typed_config"]["common_tls_context"]["tls_certificate_sds_secret_configs"]
            [0];
        assert_eq!(sds["name"], "crm.example.org");
        assert_eq!(
            sds["sds_config"]["path_config_source"]["path"],
            "/etc/celliary-edge/crm.example.org.sds.json"
        );
        assert_eq!(
            https["listener_filters"][0]["typed_config"]["@type"],
            TLS_INSPECTOR
        );
    }

    #[test]
    fn edge_without_certificates_has_no_https_listener() {
        let e = edge(vec![site("a.example.org", "a.example.org", false)]);
        let lds = parse(&edge_lds_json(&e).unwrap());
        assert_eq!(lds["resources"].as_array().unwrap().len(), 1);
        let cds = parse(&edge_cds_json(&e).unwrap());
        let clusters = cds["resources"].as_array().unwrap();
        assert_eq!(clusters[0]["name"], EDGE_ACME_CLUSTER);
        assert_eq!(
            clusters[0]["load_assignment"]["endpoints"][0]["lb_endpoints"][0]["endpoint"]["address"]
                ["socket_address"]["port_value"],
            7401
        );
        assert_eq!(clusters[1]["name"], "a.example.org");
    }

    #[test]
    fn sds_files_carry_the_chain_and_key() {
        let sds = parse(&sds_json("crm.example.org", "CHAIN", "KEY"));
        let secret = &sds["resources"][0];
        assert_eq!(secret["@type"], TLS_SECRET);
        assert_eq!(secret["name"], "crm.example.org");
        assert_eq!(
            secret["tls_certificate"]["certificate_chain"]["inline_string"],
            "CHAIN"
        );
        assert_eq!(
            secret["tls_certificate"]["private_key"]["inline_string"],
            "KEY"
        );
        assert_eq!(sds_file("x"), "x.sds.json");
    }

    #[test]
    fn edge_rejects_bad_sites() {
        let bad = |sites: Vec<EdgeSite>| edge_lds_json(&edge(sites)).is_err();
        assert!(bad(vec![
            site("a", "a.example.org", true),
            site("a", "b.example.org", true)
        ]));
        assert!(bad(vec![
            site("a", "x.example.org", true),
            site("b", "X.example.org", true)
        ]));
        assert!(bad(vec![site("a", "not a domain", true)]));
        assert!(bad(vec![site("celliary-edge-x", "a.example.org", true)]));
        assert!(bad(vec![EdgeSite {
            domains: vec![],
            ..site("a", "a.example.org", true)
        }]));
        assert!(!bad(vec![site("w", "*.example.org", true)]));
        assert!(
            valid_domain("*.example.org") && !valid_domain("example") && !valid_domain("-a.org")
        );
    }
}
