use crate::certs::{CertRecord, covers, inspect_chain};
use crate::names::{PublicDomain, domain_cells, public_domains};
use celliary_cell::Placement;
use celliary_core::*;
use celliary_net::{
    BOOTSTRAP_FILE, CDS_FILE, Edge, EdgeSite, LDS_FILE, bootstrap_json, edge_cds_json,
    edge_lds_json, sds_file, sds_json,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub const EDGE_UNIT: &str = "celliary-secrets-edge";
pub const EDGE_DIR_INSIDE: &str = "/etc/celliary-edge";
pub const SITE_PREFIX: &str = "site-";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EdgeSettings {
    pub http_port: u16,
    pub https_port: u16,
    pub admin_port: u16,
    pub image: String,
}

impl Default for EdgeSettings {
    fn default() -> Self {
        Self {
            http_port: 80,
            https_port: 443,
            admin_port: 9902,
            image: "docker.io/envoyproxy/envoy:distroless-v1.39.6".into(),
        }
    }
}

pub fn site_name(domain: &str) -> String {
    format!(
        "{SITE_PREFIX}{}",
        domain.to_ascii_lowercase().replace('*', "_")
    )
}

pub fn wildcard_of(domain: &str) -> Option<String> {
    let (_, rest) = domain.split_once('.')?;
    rest.contains('.').then(|| format!("*.{rest}"))
}

pub fn cert_for<'a>(
    domain: &str,
    certs: &'a BTreeMap<String, CertRecord>,
    now_ms: u64,
) -> Option<&'a CertRecord> {
    let usable = |r: &&CertRecord| {
        r.not_after_ms > now_ms
            && inspect_chain(&r.chain_pem).is_ok_and(|i| covers(&i.names, domain))
    };
    certs
        .get(&domain.to_ascii_lowercase())
        .filter(usable)
        .or_else(|| {
            wildcard_of(domain)
                .and_then(|w| certs.get(&w))
                .filter(usable)
        })
}

pub fn upstreams(
    state: &CombState,
    me: &ServerInfo,
    reports: &BTreeMap<ServerId, ServerReport>,
    d: &PublicDomain,
) -> Vec<SocketAddr> {
    let book = celliary_net::book::port_book(state);
    let Some(port) = book
        .get(&celliary_net::book::book_key(
            &d.level,
            &d.app,
            &d.component,
            &d.port,
        ))
        .copied()
    else {
        return Vec::new();
    };
    let mut out: Vec<SocketAddr> = reports
        .iter()
        .filter(|(_, r)| {
            r.instances.iter().any(|i| {
                i.active && i.level == d.level && i.app == d.app && i.component == d.component
            })
        })
        .filter_map(|(server, _)| {
            let s = state.servers.get(server)?;
            if s.cell != me.cell || s.state == ServerState::Removed {
                return None;
            }
            if s.id == me.id {
                return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
            }
            celliary_net::server_ip(s)
                .ok()
                .map(|ip| SocketAddr::new(ip, port))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeFiles {
    pub edge: Edge,
    pub files: BTreeMap<String, String>,
}

impl EdgeFiles {
    pub fn sds_names(&self) -> Vec<String> {
        self.files
            .keys()
            .filter(|f| f.ends_with(".sds.json"))
            .cloned()
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn plan_edge(
    state: &CombState,
    placement: &Placement,
    me: &ServerInfo,
    reports: &BTreeMap<ServerId, ServerReport>,
    certs: &BTreeMap<String, CertRecord>,
    settings: &EdgeSettings,
    agent_port: u16,
    now_ms: u64,
) -> Result<Option<EdgeFiles>, String> {
    let domains = public_domains(state);
    let cells = domain_cells(state, placement, &domains);
    let mut sites = Vec::new();
    let mut files = BTreeMap::new();
    for d in &domains {
        if !cells.get(&d.domain).is_some_and(|c| c.contains(&me.cell)) {
            continue;
        }
        let name = site_name(&d.domain);
        let cert = cert_for(&d.domain, certs, now_ms);
        if let Some(c) = cert {
            files.insert(sds_file(&name), sds_json(&name, &c.chain_pem, &c.key_pem));
        }
        sites.push(EdgeSite {
            name,
            domains: vec![d.domain.clone()],
            upstreams: upstreams(state, me, reports, d),
            tls: cert.is_some(),
        });
    }
    if sites.is_empty() {
        return Ok(None);
    }
    let any = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    let edge = Edge {
        http: SocketAddr::new(any, settings.http_port),
        https: SocketAddr::new(any, settings.https_port),
        acme: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), agent_port),
        dir: EDGE_DIR_INSIDE.into(),
        sites,
    };
    files.insert(
        LDS_FILE.into(),
        edge_lds_json(&edge).map_err(|e| e.to_string())?,
    );
    files.insert(
        CDS_FILE.into(),
        edge_cds_json(&edge).map_err(|e| e.to_string())?,
    );
    files.insert(
        BOOTSTRAP_FILE.into(),
        bootstrap_json(
            &format!("{}-edge", me.id),
            "celliary-edge",
            EDGE_DIR_INSIDE,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), settings.admin_port),
        ),
    );
    Ok(Some(EdgeFiles { edge, files }))
}

pub fn edge_unit(image: &str, host_dir: &std::path::Path, stamp: &str) -> String {
    format!(
        "[Unit]\nDescription=Celliary edge Envoy\nAfter=network-online.target\n\n[Container]\nImage={image}\nContainerName={EDGE_UNIT}\nNetwork=host\nUser=0\nVolume={}:{EDGE_DIR_INSIDE}:ro,Z\nExec=-c {EDGE_DIR_INSIDE}/{BOOTSTRAP_FILE} --log-level warn\nLabel=celliary.system={}\nLabel=celliary.unit=edge\nLabel=celliary.config={stamp}\n\n[Service]\nRestart=always\n\n[Install]\nWantedBy=multi-user.target\n",
        host_dir.display(),
        crate::store::DUTY,
    )
}

pub fn write_files(dir: &std::path::Path, files: &EdgeFiles) -> Result<bool, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut changed = false;
    let mut order: Vec<&String> = files
        .sds_names()
        .iter()
        .filter_map(|n| files.files.get_key_value(n).map(|(k, _)| k))
        .collect();
    order.extend(
        [CDS_FILE, LDS_FILE, BOOTSTRAP_FILE]
            .iter()
            .filter_map(|n| files.files.get_key_value(*n).map(|(k, _)| k)),
    );
    for name in order {
        let content = &files.files[name];
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() == Some(content.as_str()) {
            continue;
        }
        celliary_net::write_atomic(dir, name, content).map_err(|e| format!("{name}: {e}"))?;
        changed = true;
    }
    if let Ok(list) = std::fs::read_dir(dir) {
        for entry in list.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".sds.json") && !files.files.contains_key(&name) {
                let _ = std::fs::remove_file(entry.path());
                changed = true;
            }
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::tests::comb;
    use crate::certs::issue_tls;
    use crate::names::placement_of;

    fn record(names: &[&str], days: u32) -> CertRecord {
        let tls = issue_tls(
            "edge",
            &names.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
            days,
        )
        .unwrap();
        let info = inspect_chain(&tls.cert_pem).unwrap();
        CertRecord {
            key_pem: tls.key_pem,
            chain_pem: tls.cert_pem,
            not_after_ms: info.not_after_ms,
            issued_ms: info.not_before_ms,
            fingerprint: info.fingerprint,
            issuer: info.issuer,
            source: "test".into(),
        }
    }

    #[test]
    fn the_edge_reaches_active_copies_on_every_server_of_its_cell() {
        let (f, mad, fra) = comb();
        let state = f.state();
        let me = state.servers[&mad[0]].clone();
        let d = public_domains(&state).into_iter().next().unwrap();
        let instance = |active: bool| celliary_core::InstanceReport {
            level: d.level.clone(),
            app: d.app.clone(),
            component: d.component.clone(),
            instance: "s0-a".into(),
            version: "1".into(),
            port: 20_000,
            healthy: true,
            active,
            cpu_percent: 0.0,
            memory_mb: 0,
            requests_per_s: 0.0,
            errors_per_s: 0.0,
            p95_ms: 0.0,
        };
        let report = |s: &ServerId, active: bool| {
            let cell = state.servers[s].cell.clone();
            let mut r = ServerReport::empty(s.clone(), cell, 0);
            r.instances.push(instance(active));
            (s.clone(), r)
        };
        let reports = BTreeMap::from([
            report(&mad[0], true),
            report(&mad[3], true),
            report(&mad[5], false),
            report(&fra[0], true),
        ]);
        let port = celliary_net::book::port_book(&state)["prod/shop/web/http"];
        let other = celliary_net::server_ip(&state.servers[&mad[3]]).unwrap();
        assert_eq!(
            upstreams(&state, &me, &reports, &d),
            vec![
                SocketAddr::new(other, port),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            ]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
        );
    }

    #[test]
    fn certificates_are_found_exactly_or_by_wildcard() {
        let exact = record(&["shop.example.org"], 30);
        let wild = record(&["*.example.org"], 30);
        let now = exact.issued_ms + 7_200_000;
        let mut certs = BTreeMap::from([("*.example.org".to_string(), wild.clone())]);
        assert_eq!(cert_for("shop.example.org", &certs, now), Some(&wild));
        assert_eq!(cert_for("a.b.example.org", &certs, now), None);
        certs.insert("shop.example.org".into(), exact.clone());
        assert_eq!(cert_for("shop.example.org", &certs, now), Some(&exact));
        let expired = exact.not_after_ms.max(wild.not_after_ms) + 1;
        assert_eq!(cert_for("shop.example.org", &certs, expired), None);
        assert_eq!(wildcard_of("example.org"), None);
    }

    #[test]
    fn entry_servers_of_the_app_cells_get_an_edge_with_tls_when_a_certificate_exists() {
        let (f, mad, fra) = comb();
        let state = f.state();
        let placement = placement_of(&state);
        let me = state.servers[&mad[0]].clone();
        let settings = EdgeSettings::default();
        let plain = plan_edge(
            &state,
            &placement,
            &me,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &settings,
            7401,
            0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(plain.edge.sites.len(), 1);
        assert!(!plain.edge.sites[0].tls);
        assert!(plain.sds_names().is_empty());
        assert!(plain.files[LDS_FILE].contains("/.well-known/acme-challenge/"));
        let cert = record(&["shop.example.org"], 30);
        let certs = BTreeMap::from([("shop.example.org".to_string(), cert.clone())]);
        let tls = plan_edge(
            &state,
            &placement,
            &me,
            &BTreeMap::new(),
            &certs,
            &settings,
            7401,
            cert.issued_ms + 7_200_000,
        )
        .unwrap()
        .unwrap();
        assert!(tls.edge.sites[0].tls);
        assert_eq!(tls.sds_names(), ["site-shop.example.org.sds.json"]);
        assert!(tls.files[LDS_FILE].contains("celliary-edge-https"));
        let other = state.servers[&fra[0]].clone();
        assert!(
            plan_edge(
                &state,
                &placement,
                &other,
                &BTreeMap::new(),
                &certs,
                &settings,
                7401,
                0
            )
            .unwrap()
            .is_none()
        );
        let dir = tempfile::tempdir().unwrap();
        assert!(write_files(dir.path(), &tls).unwrap());
        assert!(!write_files(dir.path(), &tls).unwrap());
        assert!(write_files(dir.path(), &plain).unwrap());
        assert!(!dir.path().join("site-shop.example.org.sds.json").exists());
        assert!(edge_unit("img", dir.path(), "x").contains("User=0"));
    }
}
