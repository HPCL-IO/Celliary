use crate::cluster::ControllerSeat;
use celliary_core::{CellId, ServerId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const CONTROLLER_UNIT: &str = "celliary-net-ziti-controller";
pub const ROUTER_UNIT: &str = "celliary-net-ziti-router";
pub const TUNNEL_UNIT: &str = "celliary-net-ziti-tunnel";
pub const ROUTER_FILE: &str = "router";
pub const TUNNEL_IDENTITY: &str = "server";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZitiPorts {
    pub controller: u16,
    pub edge: u16,
    pub link: u16,
}

impl Default for ZitiPorts {
    fn default() -> Self {
        Self {
            controller: 1280,
            edge: 3022,
            link: 10080,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZitiDirs {
    root: String,
}

impl ZitiDirs {
    pub fn new(data_dir: &Path) -> Self {
        let base = data_dir.to_string_lossy();
        Self {
            root: format!("{}/net/ziti", base.trim_end_matches(['/', '\\'])),
        }
    }

    fn at(&self, rel: &str) -> PathBuf {
        PathBuf::from(format!("{}/{rel}", self.root))
    }

    pub fn root(&self) -> PathBuf {
        PathBuf::from(&self.root)
    }

    pub fn controller(&self) -> PathBuf {
        self.at("controller")
    }

    pub fn controller_env(&self) -> PathBuf {
        self.at("controller.env")
    }

    pub fn controller_ca(&self) -> PathBuf {
        self.at("controller/pki/root/certs/root.cert")
    }

    pub fn controller_ca_key(&self) -> PathBuf {
        self.at("controller/pki/root/keys/root.key")
    }

    pub fn join_pki(&self) -> PathBuf {
        self.at("controller/join")
    }

    pub fn mode_file(&self) -> PathBuf {
        self.at("controller/celliary-mode")
    }

    pub fn router(&self) -> PathBuf {
        self.at("router")
    }

    pub fn router_config(&self) -> PathBuf {
        self.at("router/config.yml")
    }

    pub fn router_cert(&self) -> PathBuf {
        self.at(&format!("router/{ROUTER_FILE}.cert"))
    }

    pub fn tunnel(&self) -> PathBuf {
        self.at("tunnel")
    }

    pub fn tunnel_identity(&self) -> PathBuf {
        self.at(&format!("tunnel/{TUNNEL_IDENTITY}.json"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControllerMode {
    Bootstrap,
    Join,
}

impl ControllerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ControllerMode::Bootstrap => "bootstrap",
            ControllerMode::Join => "join",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "bootstrap" => Some(ControllerMode::Bootstrap),
            "join" => Some(ControllerMode::Join),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Images {
    pub controller: String,
    pub router: String,
    pub tunnel: String,
}

impl Default for Images {
    fn default() -> Self {
        Self {
            controller: "docker.io/openziti/ziti-controller:2.0.9".into(),
            router: "docker.io/openziti/ziti-router:2.0.9".into(),
            tunnel: "docker.io/openziti/ziti-edge-tunnel:1.23.3".into(),
        }
    }
}

fn labels(unit: &str, extra: &[(&str, &str)]) -> String {
    let mut out = format!("Label=celliary.system=net\nLabel=celliary.unit={unit}\n");
    for (k, v) in extra {
        out.push_str(&format!("Label=celliary.{k}={v}\n"));
    }
    out
}

fn wrap(description: &str, container: &str) -> String {
    format!(
        "[Unit]\nDescription={description}\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Container]\n{container}\n[Service]\nRestart=always\nRestartSec=5\n\n[Install]\nWantedBy=multi-user.target\n"
    )
}

pub fn controller_unit(
    images: &Images,
    dirs: &ZitiDirs,
    seat: &ControllerSeat,
    mode: ControllerMode,
    trust_domain: &str,
    ports: &ZitiPorts,
) -> String {
    let mut c = format!(
        "ContainerName={CONTROLLER_UNIT}\nImage={}\nNetwork=host\nVolume={}:/ziti-controller:Z,U\n",
        images.controller,
        dirs.controller().display()
    );
    let mut env = vec![
        ("ZITI_BOOTSTRAP", "true".to_string()),
        ("ZITI_BOOTSTRAP_PKI", "true".into()),
        ("ZITI_BOOTSTRAP_CONFIG", "true".into()),
        ("ZITI_BOOTSTRAP_DATABASE", "true".into()),
        ("ZITI_AUTO_RENEW_CERTS", "true".into()),
        ("ZITI_BOOTSTRAP_CONSOLE", "false".into()),
        ("ZITI_CTRL_ADVERTISED_ADDRESS", seat.host.clone()),
        ("ZITI_CTRL_ADVERTISED_PORT", ports.controller.to_string()),
        ("ZITI_CLUSTER_NODE_NAME", seat.node.clone()),
        ("ZITI_CLUSTER_TRUST_DOMAIN", trust_domain.to_string()),
    ];
    match mode {
        ControllerMode::Bootstrap => {
            env.push(("ZITI_BOOTSTRAP_CLUSTER", "true".into()));
            c.push_str(&format!(
                "EnvironmentFile={}\n",
                dirs.controller_env().display()
            ));
        }
        ControllerMode::Join => {
            env.push(("ZITI_BOOTSTRAP_CLUSTER", "false".into()));
            env.push(("ZITI_CLUSTER_NODE_PKI", "/ziti-controller/join".into()));
        }
    }
    for (k, v) in env {
        c.push_str(&format!("Environment={k}={v}\n"));
    }
    c.push_str("Exec=run config.yml\nHealthCmd=ziti agent stats\nHealthInterval=30s\n");
    c.push_str(&labels("ziti-controller", &[("mode", mode.as_str())]));
    wrap("Celliary OpenZiti controller", &c)
}

pub fn router_unit(images: &Images, dirs: &ZitiDirs, config: &str) -> String {
    let c = format!(
        "ContainerName={ROUTER_UNIT}\nImage={}\nNetwork=host\nVolume={}:/ziti-router:Z,U\n\
         Exec=run /ziti-router/config.yml\nHealthCmd=ziti agent stats\nHealthInterval=30s\n{}",
        images.router,
        dirs.router().display(),
        labels("ziti-router", &[("config", &digest(config))])
    );
    wrap("Celliary OpenZiti router", &c)
}

pub fn tunnel_unit(images: &Images, dirs: &ZitiDirs, mode: &str) -> String {
    let mut c = format!(
        "ContainerName={TUNNEL_UNIT}\nImage={}\nNetwork=host\nVolume={}:/ziti-edge-tunnel:Z\n\
         Environment=ZITI_IDENTITY_BASENAME={TUNNEL_IDENTITY}\n",
        images.tunnel,
        dirs.tunnel().display()
    );
    if mode == "run" {
        c.push_str(
            "AddCapability=NET_ADMIN\nAddDevice=/dev/net/tun\n\
             Volume=/var/run/dbus/system_bus_socket:/var/run/dbus/system_bus_socket\n",
        );
        c.push_str(&format!(
            "Exec={mode} --dns-ip-range {}\n",
            crate::overlay::TUNNELER_DNS_RANGE
        ));
    } else {
        c.push_str(&format!("Exec={mode}\n"));
    }
    c.push_str(&labels("ziti-tunnel", &[]));
    wrap("Celliary OpenZiti tunneler", &c)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterConfig {
    pub server: ServerId,
    pub cell: CellId,
    pub host: String,
    pub controllers: Vec<String>,
    pub faces: BTreeSet<CellId>,
    pub ports: ZitiPorts,
}

pub fn hostport(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn link_group(cell: &CellId) -> String {
    format!("cell-{cell}")
}

pub fn router_config(cfg: &RouterConfig) -> String {
    let file = |ext: &str| format!("\"/ziti-router/{ROUTER_FILE}.{ext}\"");
    let mut dial: BTreeSet<String> = cfg.faces.iter().map(link_group).collect();
    dial.insert(link_group(&cfg.cell));
    let endpoints: String = cfg
        .controllers
        .iter()
        .map(|c| format!("    - tls:{c}\n"))
        .collect();
    let groups = |items: &BTreeSet<String>| {
        items
            .iter()
            .map(|g| format!("        - {g}\n"))
            .collect::<String>()
    };
    let ip_sans = if cfg.host.parse::<std::net::IpAddr>().is_ok() {
        format!("        - \"127.0.0.1\"\n        - \"{}\"\n", cfg.host)
    } else {
        "        - \"127.0.0.1\"\n".to_string()
    };
    let dns_sans = if cfg.host.parse::<std::net::IpAddr>().is_ok() {
        "        - localhost\n".to_string()
    } else {
        format!("        - localhost\n        - {}\n", cfg.host)
    };
    format!(
        "v: 3\n\
         identity:\n  cert: {}\n  server_cert: {}\n  key: {}\n  ca: {}\n\
         ctrl:\n  endpoints:\n{endpoints}  endpointsFile: /ziti-router/endpoints.yml\n\
         link:\n  dialers:\n    - binding: transport\n      groups:\n{}  listeners:\n    - binding: transport\n      bind: tls:0.0.0.0:{link}\n      advertise: tls:{link_at}\n      groups:\n{}      options:\n        outQueueSize: 4\n\
         listeners:\n  - binding: edge\n    address: tls:0.0.0.0:{edge}\n    options:\n      advertise: {edge_at}\n      connectTimeoutMs: 5000\n      getSessionTimeout: 60\n\
         edge:\n  csr:\n    organization: Celliary\n    organizationalUnit: {server}\n    sans:\n      dns:\n{dns_sans}      ip:\n{ip_sans}\
         forwarder:\n  latencyProbeInterval: 10000\n  xgressDialQueueLength: 1000\n  xgressDialWorkerCount: 128\n  linkDialQueueLength: 1000\n  linkDialWorkerCount: 32\n\
         healthChecks:\n  ctrlPingCheck:\n    interval: 30s\n    timeout: 15s\n    initialDelay: 15s\n\
         metrics:\n  reportInterval: 1m\n  messageQueueSize: 120\n",
        file("cert"),
        file("server.chain.cert"),
        file("key"),
        file("cas"),
        groups(&dial),
        groups(&BTreeSet::from([link_group(&cfg.cell)])),
        link = cfg.ports.link,
        edge = cfg.ports.edge,
        link_at = hostport(&cfg.host, cfg.ports.link),
        edge_at = hostport(&cfg.host, cfg.ports.edge),
        server = cfg.server,
    )
}

pub fn digest(text: &str) -> String {
    Sha256::digest(text.as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seat() -> ControllerSeat {
        ControllerSeat {
            cell: CellId::new("mad").unwrap(),
            server: ServerId::new("mad-a-1").unwrap(),
            node: "ctrl-mad-a-1".into(),
            host: "10.0.0.10".into(),
        }
    }

    fn router() -> RouterConfig {
        RouterConfig {
            server: ServerId::new("mad-a-2").unwrap(),
            cell: CellId::new("mad").unwrap(),
            host: "10.0.0.11".into(),
            controllers: vec!["10.0.0.10:1280".into(), "10.0.1.10:1280".into()],
            faces: BTreeSet::from([CellId::new("lis").unwrap(), CellId::new("par").unwrap()]),
            ports: ZitiPorts::default(),
        }
    }

    #[test]
    #[ignore = "writes sample units to CELLIARY_NET_QUADLET_DIR; check them with QUADLET_UNIT_DIRS=<dir> /usr/libexec/podman/quadlet -dryrun"]
    fn write_sample_units() {
        let Some(dir) = std::env::var_os("CELLIARY_NET_QUADLET_DIR").map(PathBuf::from) else {
            return;
        };
        std::fs::create_dir_all(&dir).unwrap();
        let dirs = ZitiDirs::new(Path::new("/var/lib/celliary"));
        let images = Images::default();
        for (name, mode) in [
            ("boot", ControllerMode::Bootstrap),
            ("join", ControllerMode::Join),
        ] {
            let unit = controller_unit(
                &images,
                &dirs,
                &seat(),
                mode,
                "celliary-acme",
                &ZitiPorts::default(),
            );
            std::fs::write(
                dir.join(format!("{CONTROLLER_UNIT}-{name}.container")),
                unit,
            )
            .unwrap();
        }
        std::fs::write(
            dir.join(format!("{ROUTER_UNIT}.container")),
            router_unit(&images, &dirs, &router_config(&router())),
        )
        .unwrap();
        for mode in ["run", "run-host"] {
            std::fs::write(
                dir.join(format!("{TUNNEL_UNIT}-{mode}.container")),
                tunnel_unit(&images, &dirs, mode),
            )
            .unwrap();
        }
    }

    #[test]
    fn controller_units_bootstrap_or_join() {
        let dirs = ZitiDirs::new(Path::new("/var/lib/celliary"));
        let ports = ZitiPorts::default();
        let boot = controller_unit(
            &Images::default(),
            &dirs,
            &seat(),
            ControllerMode::Bootstrap,
            "celliary-acme",
            &ports,
        );
        for line in [
            "ContainerName=celliary-net-ziti-controller\n",
            "Image=docker.io/openziti/ziti-controller:2.0.9\n",
            "Network=host\n",
            "Environment=ZITI_BOOTSTRAP_CLUSTER=true\n",
            "Environment=ZITI_CTRL_ADVERTISED_ADDRESS=10.0.0.10\n",
            "Environment=ZITI_CLUSTER_NODE_NAME=ctrl-mad-a-1\n",
            "Environment=ZITI_CLUSTER_TRUST_DOMAIN=celliary-acme\n",
            "Label=celliary.system=net\n",
            "Label=celliary.unit=ziti-controller\n",
            "Exec=run config.yml\n",
        ] {
            assert!(boot.contains(line), "{line} in {boot}");
        }
        assert!(boot.contains("EnvironmentFile=/var/lib/celliary/net/ziti/controller.env\n"));
        assert!(!boot.contains("ZITI_PWD"));
        let join = controller_unit(
            &Images::default(),
            &dirs,
            &seat(),
            ControllerMode::Join,
            "celliary-acme",
            &ports,
        );
        assert!(join.contains("Environment=ZITI_BOOTSTRAP_CLUSTER=false\n"));
        assert!(join.contains("Environment=ZITI_CLUSTER_NODE_PKI=/ziti-controller/join\n"));
        assert!(!join.contains("EnvironmentFile"));
    }

    #[test]
    fn router_links_follow_faces() {
        let text = router_config(&router());
        assert!(text.contains(
            "  dialers:\n    - binding: transport\n      groups:\n        - cell-lis\n        - cell-mad\n        - cell-par\n"
        ));
        assert!(
            text.contains(
                "      advertise: tls:10.0.0.11:10080\n      groups:\n        - cell-mad\n"
            )
        );
        assert!(
            text.contains("  endpoints:\n    - tls:10.0.0.10:1280\n    - tls:10.0.1.10:1280\n")
        );
        assert!(text.contains("      advertise: 10.0.0.11:3022\n"));
        assert!(text.contains("        - \"10.0.0.11\"\n"));
        let unit = router_unit(&Images::default(), &ZitiDirs::new(Path::new("/d")), &text);
        let mut moved = router();
        moved.faces.remove(&CellId::new("par").unwrap());
        let unit2 = router_unit(
            &Images::default(),
            &ZitiDirs::new(Path::new("/d")),
            &router_config(&moved),
        );
        assert_ne!(unit, unit2);
        assert!(unit.contains("Volume=/d/net/ziti/router:/ziti-router:Z,U\n"));
    }

    #[test]
    fn tunnel_mode_adds_privileges_only_when_intercepting() {
        let dirs = ZitiDirs::new(Path::new("/d"));
        let run = tunnel_unit(&Images::default(), &dirs, "run");
        assert!(run.contains("AddCapability=NET_ADMIN\n"));
        assert!(run.contains(&format!(
            "Exec=run --dns-ip-range {}\n",
            crate::overlay::TUNNELER_DNS_RANGE
        )));
        let host = tunnel_unit(&Images::default(), &dirs, "run-host");
        assert!(!host.contains("NET_ADMIN") && host.contains("Exec=run-host\n"));
        assert!(host.contains("Environment=ZITI_IDENTITY_BASENAME=server\n"));
    }
}
