use crate::config::{AgentConfig, DEFAULT_AGENT_PORT, RunnerKind, Timing};
use crate::node::{Node, NodeParts, NodeRemote, NodeSettings, Telemetry};
use crate::obs::{GreptimeObservability, GreptimeTelemetry};
use crate::probe::{Probe, SysProbe};
use crate::runner::{MemoryRunner, PodmanRunner, Runner};
use crate::transport::{HttpTransport, Transport};
use celliary_cell::{EtcdLease, Lease, demands_from_state};
use celliary_core::crypto::KeyPair;
use celliary_core::hlc::{HlcClock, SystemTime, TimeSource};
use celliary_core::*;
use celliary_duty::Duty;
use celliary_journal::{Identity, Journal, JournalConfig, Store};
use celliary_manifest::{
    AppManifest, from_compose, from_quadlet, release_check, to_toml, validate,
};
use celliary_obs::{GreptimeClient, Queries};
use celliary_panel::{ManifestTools, Panel};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;

pub const GREPTIME_DATABASE: &str = "celliary";

pub fn read_key(path: &Path) -> Result<KeyPair, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read key file {}: {e}", path.display()))?;
    KeyPair::from_secret_b64(text.trim())
        .map_err(|e| format!("key file {} is not a node key: {e}", path.display()))
}

pub fn write_key(path: &Path, key: &KeyPair) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, format!("{}\n", key.secret_b64().as_str()))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn net_config(cfg: &AgentConfig) -> celliary_net::duty::Config {
    let mut net = cfg.net.clone();
    if net.class_ports.is_none() {
        let mut ports: std::collections::BTreeMap<String, Vec<celliary_net::tunnels::PortRange>> =
            Default::default();
        for (class, low, high) in cfg.services.ports.tunnel_classes() {
            ports
                .entry(class.to_string())
                .or_default()
                .push(celliary_net::tunnels::PortRange::new(low, high));
        }
        net.class_ports = Some(ports);
    }
    net
}

pub fn duties_from(cfg: &AgentConfig) -> Vec<Arc<dyn Duty>> {
    let mut out = Vec::new();
    out.extend(celliary_net::duty::duties(&net_config(cfg)));
    out.extend(celliary_secrets::duties(&cfg.secrets));
    out.extend(celliary_services::duties(&cfg.services));
    out.extend(celliary_ops::duties(&cfg.ops));
    out.extend(celliary_sdk::duty::duties(&cfg.sdk));
    out
}

pub struct ManifestCheck;

fn quadlet_files(name: &str, text: &str) -> Vec<(String, String)> {
    let parts: Vec<&str> = text
        .split("\n---\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let single = parts.len() == 1;
    parts
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let ext = if p.contains("[Network]") {
                "network"
            } else if p.contains("[Volume]") {
                "volume"
            } else {
                "container"
            };
            let file = if single {
                format!("{name}.{ext}")
            } else {
                format!("{name}-part{i}.{ext}")
            };
            (file, p.to_string())
        })
        .collect()
}

pub fn check_manifest(format: &str, name: &str, text: &str) -> Value {
    let imported: Result<(AppManifest, Vec<String>), String> = match format {
        "toml" => celliary_manifest::parse(text)
            .map(|m| (m, Vec::new()))
            .map_err(|e| e.to_string()),
        "compose" => from_compose(text, name)
            .map(|i| (i.manifest, i.notes))
            .map_err(|e| e.to_string()),
        "quadlet" => from_quadlet(&quadlet_files(name, text))
            .map(|i| (i.manifest, i.notes))
            .map_err(|e| e.to_string()),
        other => Err(format!(
            "unknown format {other:?}; use toml, compose or quadlet"
        )),
    };
    match imported {
        Ok((mut manifest, notes)) => {
            if format == "quadlet"
                && let Ok(app) = AppId::new(name)
            {
                manifest.app.name = app;
            }
            let report = validate(&manifest);
            let releasable = release_check(&manifest).is_ok();
            json!({
                "ok": report.errors.is_empty(),
                "releasable": releasable,
                "app": manifest.app.name,
                "components": manifest.components.keys().collect::<Vec<_>>(),
                "errors": report.errors,
                "warnings": report.warnings,
                "notes": notes,
                "manifest": to_toml(&manifest),
            })
        }
        Err(e) => {
            json!({ "ok": false, "releasable": false, "errors": [e], "warnings": [], "notes": [] })
        }
    }
}

impl ManifestTools for ManifestCheck {
    fn validate(&self, format: &str, name: &str, text: &str) -> Value {
        check_manifest(format, name, text)
    }
}

pub struct Started {
    pub node: Arc<Node>,
    pub panel: Option<Panel>,
    pub agent_addr: SocketAddr,
    pub panel_addr: Option<SocketAddr>,
    pub tasks: Vec<JoinHandle<()>>,
}

pub struct Extras {
    pub time: Arc<dyn TimeSource>,
    pub probe: Option<Arc<dyn Probe>>,
    pub runner: Option<Arc<dyn Runner>>,
    pub transport: Option<Arc<dyn Transport>>,
    pub seed: Vec<Entry>,
    pub duties: Option<Vec<Arc<dyn Duty>>>,
}

impl Default for Extras {
    fn default() -> Self {
        Self {
            time: Arc::new(SystemTime),
            probe: None,
            runner: None,
            transport: None,
            seed: Vec::new(),
            duties: None,
        }
    }
}

pub fn spawn_loops(node: Arc<Node>, timing: Timing) -> Vec<JoinHandle<()>> {
    fn every<F, Fut>(node: Arc<Node>, ms: u64, f: F) -> JoinHandle<()>
    where
        F: Fn(Arc<Node>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(ms.max(100)));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                f(node.clone()).await;
            }
        })
    }
    vec![
        every(node.clone(), timing.gossip_ms, |n| async move {
            n.gossip().await;
        }),
        every(node.clone(), timing.probe_ms, |n| async move {
            n.probe().await;
        }),
        every(node.clone(), timing.control_ms, |n| async move {
            n.control().await;
        }),
        every(node, timing.apply_ms, |n| async move {
            n.apply().await;
        }),
    ]
}

pub async fn start(cfg: &AgentConfig, extras: Extras) -> Result<Started, String> {
    let server = ServerId::new(cfg.server.clone()).map_err(|e| format!("server: {e}"))?;
    let cell = CellId::new(cfg.cell.clone()).map_err(|e| format!("cell: {e}"))?;
    let key = read_key(&cfg.key_file)?;
    std::fs::create_dir_all(&cfg.data_dir)
        .map_err(|e| format!("cannot create {}: {e}", cfg.data_dir.display()))?;
    let store = Store::open(cfg.data_dir.join("journal.redb"))
        .map_err(|e| format!("cannot open the journal: {e}"))?;
    let journal = Arc::new(
        Journal::open(
            store,
            Arc::new(HlcClock::new(extras.time.clone())),
            JournalConfig::new(cfg.anchor.clone()),
            Some(Identity {
                server,
                cell,
                key: key.clone(),
            }),
        )
        .map_err(|e| format!("cannot open the journal: {e}"))?,
    );
    if !extras.seed.is_empty() {
        journal
            .ingest(extras.seed.clone(), extras.time.now_ms())
            .map_err(|e| e.to_string())?;
    }
    let transport: Arc<dyn Transport> = extras.transport.unwrap_or_else(|| {
        Arc::new(HttpTransport::new(
            DEFAULT_AGENT_PORT,
            Duration::from_millis(cfg.timing.request_timeout_ms),
        ))
    });
    let probe: Arc<dyn Probe> = match extras.probe {
        Some(p) => p,
        None => Arc::new(SysProbe::new()?),
    };
    let runner: Arc<dyn Runner> = match extras.runner {
        Some(r) => r,
        None => match cfg.runner {
            RunnerKind::Podman => Arc::new(PodmanRunner::new(cfg.unit_dir.clone())),
            RunnerKind::Memory => Arc::new(MemoryRunner::new()),
        },
    };
    let lease: Option<Arc<dyn Lease>> = if cfg.etcd.is_empty() {
        None
    } else {
        Some(Arc::new(EtcdLease::new(cfg.etcd.clone(), &cfg.cell, 15)))
    };
    let greptime = match &cfg.greptime {
        Some(url) => Some(
            GreptimeClient::new(url, GREPTIME_DATABASE, None)
                .map_err(|e| format!("greptime: {e}"))?,
        ),
        None => None,
    };
    if let Some(client) = &greptime {
        let client = client.clone();
        tokio::spawn(async move {
            let queries = Queries::default();
            loop {
                match client.ensure_database().await {
                    Ok(()) => match client.apply_schema(&queries).await {
                        Ok(report) if report.traces => break,
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "cannot apply the GreptimeDB schema"),
                    },
                    Err(e) => tracing::warn!(error = %e, "cannot create the GreptimeDB database"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });
    }
    let telemetry: Option<Arc<dyn Telemetry>> = greptime
        .clone()
        .map(|client| Arc::new(GreptimeTelemetry { client }) as Arc<dyn Telemetry>);
    let listen_ip = cfg
        .listen
        .parse::<SocketAddr>()
        .ok()
        .map(|a| a.ip())
        .filter(|ip| !ip.is_unspecified());
    let settings = NodeSettings {
        bootstrap: cfg.bootstrap.clone(),
        data_dir: Some(cfg.data_dir.clone()),
        apply_firewall: cfg.apply_firewall,
        repair_clock: cfg.repair_clock,
        probe_health: cfg.runner == RunnerKind::Podman,
        simulated: cfg.runner == RunnerKind::Memory,
        no_resource_limits: cfg.no_resource_limits,
        listen_ip,
        overlay: cfg.net.enabled && cfg.runner == RunnerKind::Podman,
        ..NodeSettings::default()
    };
    let duties = extras.duties.unwrap_or_else(|| duties_from(cfg));
    let node = Node::new(NodeParts {
        duties,
        journal: journal.clone(),
        key: key.clone(),
        transport,
        probe,
        runner,
        lease,
        telemetry,
        settings,
    })?;
    let agent_listener = tokio::net::TcpListener::bind(&cfg.listen)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", cfg.listen))?;
    let agent_addr = agent_listener.local_addr().map_err(|e| e.to_string())?;
    let mut tasks = vec![tokio::spawn({
        let mut router = crate::http::router(node.clone());
        for extra in node.duty_routes() {
            router = router.merge(extra);
        }
        async move {
            if let Err(e) = axum::serve(agent_listener, router).await {
                tracing::error!(error = %e, "agent API stopped");
            }
        }
    })];
    let (panel, panel_addr) = match &cfg.panel_listen {
        Some(addr) => {
            let n = node.clone();
            let mut panel = Panel::new(
                journal,
                key,
                node.reports.clone(),
                Arc::new(demands_from_state),
                Arc::new(move || n.now()),
            );
            panel.remote = Some(Arc::new(NodeRemote(node.clone())));
            panel.manifests = Some(Arc::new(ManifestCheck));
            panel.tools = Some(Arc::new(crate::node::NodeToolsOf(node.clone())));
            panel.obs = greptime.map(|client| {
                Arc::new(GreptimeObservability {
                    client,
                    queries: Queries::default(),
                }) as Arc<dyn celliary_panel::Observability>
            });
            panel.ui_dir = cfg.ui_dir.clone();
            panel.passkeys = cfg.passkeys.clone();
            let listener = tokio::net::TcpListener::bind(addr)
                .await
                .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
            let bound = listener.local_addr().map_err(|e| e.to_string())?;
            let router = celliary_panel::router(panel.clone());
            tasks.push(tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, router).await {
                    tracing::error!(error = %e, "panel stopped");
                }
            }));
            (Some(panel), Some(bound))
        }
        None => (None, None),
    };
    tasks.extend(spawn_loops(node.clone(), cfg.timing));
    Ok(Started {
        node,
        panel,
        agent_addr,
        panel_addr,
        tasks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests_in_three_formats_are_checked() {
        let toml = check_manifest(
            "toml",
            "shop",
            "[app]\nname = \"shop\"\ncells = [\"madrid\"]\n\n[component.web]\nimage = \"r.example/shop@sha256:01\"\n",
        );
        assert_eq!(toml["ok"], true, "{toml}");
        let compose = check_manifest(
            "compose",
            "shop",
            "services:\n  web:\n    image: nginx:1.27\n    ports: [\"8080:80\"]\n",
        );
        assert_eq!(compose["app"], "shop", "{compose}");
        assert!(
            compose["manifest"]
                .as_str()
                .unwrap()
                .contains("[component.web]")
        );
        let quadlet = check_manifest(
            "quadlet",
            "shop",
            "[Container]\nImage=docker.io/library/nginx:1.27\nPublishPort=8080:80\n",
        );
        assert_eq!(quadlet["app"], "shop", "{quadlet}");
        let bad = check_manifest("toml", "shop", "[app]\nnam = 1\n");
        assert_eq!(bad["ok"], false);
        assert_eq!(check_manifest("yaml", "x", "")["ok"], false);
    }

    #[test]
    fn key_files_round_trip() {
        let dir = std::env::temp_dir().join(format!("celliary-key-{}", std::process::id()));
        let key = KeyPair::generate();
        write_key(&dir.join("node.key"), &key).unwrap();
        assert_eq!(
            read_key(&dir.join("node.key")).unwrap().public_b64(),
            key.public_b64()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
