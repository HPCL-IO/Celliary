use crate::genesis::{self, demo_plan};
use celliary_agent::config::{AgentConfig, RunnerKind, Timing};
use celliary_agent::runtime::{Extras, Started, start, write_key};
use celliary_agent::{MemoryRunner, Probe, Sample};
use celliary_core::action::Draft;
use celliary_core::crypto::KeyPair;
use celliary_core::hlc::{SystemTime, TimeSource};
use celliary_core::*;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;

pub struct DemoProbe {
    state: Mutex<(u64, f64, f64, f64)>,
}

impl DemoProbe {
    pub fn new(seed: u64, load: f64) -> Self {
        Self {
            state: Mutex::new((
                seed.wrapping_mul(2654435761).max(1),
                load,
                35.0 + load / 3.0,
                30.0 + (seed % 40) as f64,
            )),
        }
    }
}

fn next(x: &mut u64) -> f64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    (*x % 10_000) as f64 / 10_000.0 - 0.5
}

impl Probe for DemoProbe {
    fn sample(&self, _now_ms: u64) -> Sample {
        let mut s = self.state.lock();
        let (mut x, cpu, mem, disk) = *s;
        let cpu = (cpu + next(&mut x) * 8.0).clamp(3.0, 97.0);
        let mem = (mem + next(&mut x) * 2.0).clamp(10.0, 92.0);
        let disk = (disk + next(&mut x) * 0.2).clamp(5.0, 95.0);
        let net = ((cpu * 1_000_000.0) * (1.0 + next(&mut x))) as u64;
        *s = (x, cpu, mem, disk);
        Sample {
            observation: ServerObservation {
                up: true,
                clock_offset_ms: 0,
                cpu_percent: cpu as u8,
                memory_percent: mem as u8,
                disk_percent: disk as u8,
            },
            net_in_bps: net,
            net_out_bps: net / 2,
            top: vec![
                ProcessReport {
                    pid: 812,
                    name: "celliary".into(),
                    cpu_percent: 1.5,
                    memory_mb: 48,
                },
                ProcessReport {
                    pid: 1203,
                    name: "envoy".into(),
                    cpu_percent: (cpu / 4.0) as f32,
                    memory_mb: 96,
                },
                ProcessReport {
                    pid: 1544,
                    name: "conmon".into(),
                    cpu_percent: 0.2,
                    memory_mb: 4,
                },
            ],
        }
    }
}

pub const SHOP: &str = r#"[app]
name = "shop"
cells = ["madrid"]

[component.web]
image = "registry.example/shop-web@sha256:4be1c0de"
ports = { http = 8080 }
health = { http = "/ready" }
resources = { cpu = 1.0, memory = "1GiB" }
public = { domain = "shop.example.org", port = "http" }
drain = "10s"

[component.web.scale]
min = 2
max = 6
cpu_above = 0.75

[component.worker]
image = "registry.example/shop-worker@sha256:9ac2e11f"
resources = { cpu = 0.5, memory = "512MiB" }
"#;

pub const CRM: &str = r#"[app]
name = "crm"
cells = ["frankfurt"]

[component.api]
image = "registry.example/crm-api@sha256:77d0aa31"
ports = { http = 9000 }
health = { http = "/healthz" }
resources = { cpu = 0.5, memory = "512MiB" }

[component.api.scale]
min = 2
max = 4
"#;

fn random_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    KeyPair::generate()
        .seed()
        .iter()
        .take(18)
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect()
}

pub struct DemoOptions {
    pub cells: usize,
    pub panel_port: u16,
    pub agent_port: u16,
    pub ui_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub greptime: Option<String>,
}

pub async fn run(opts: DemoOptions) -> Result<(), String> {
    let time = SystemTime;
    let root = KeyPair::generate();
    let plan = demo_plan(opts.cells, opts.agent_port);
    let g = genesis::build(&plan, &root, time.now_ms())?;
    let dir = opts
        .data_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join(format!("celliary-demo-{}", time.now_ms())));
    if std::fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_some()) {
        return Err(format!(
            "{} is not empty: the demo starts a new comb every time, so give it an empty or new folder",
            dir.display()
        ));
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let first = plan.servers[0].address.clone();
    let mut started: Vec<Started> = Vec::new();
    let mut panels = Vec::new();
    for (i, s) in plan.servers.iter().enumerate() {
        let id = ServerId::new(s.id.clone()).map_err(|e| e.to_string())?;
        let node_dir = dir.join(&s.id);
        let key_file = node_dir.join("node.key");
        write_key(&key_file, &g.server_keys[&id])?;
        let cell_index = plan.cells.iter().position(|c| c.id == s.cell).unwrap_or(0);
        let first_voter = s.roles.iter().any(|r| r == "voter") && s.site.ends_with("-a");
        let panel_listen =
            first_voter.then(|| format!("127.0.0.1:{}", opts.panel_port + cell_index as u16));
        let cfg = AgentConfig {
            server: s.id.clone(),
            cell: s.cell.clone(),
            anchor: root.public_b64(),
            key_file,
            data_dir: node_dir,
            listen: s.address.clone(),
            panel_listen: panel_listen.clone(),
            ui_dir: opts.ui_dir.clone(),
            bootstrap: vec![first.clone()],
            etcd: Vec::new(),
            greptime: opts.greptime.clone(),
            runner: RunnerKind::Memory,
            unit_dir: PathBuf::from("units"),
            apply_firewall: false,
            repair_clock: false,
            timing: Timing {
                gossip_ms: 1_000,
                probe_ms: 2_000,
                control_ms: 2_000,
                apply_ms: 2_000,
                request_timeout_ms: 2_000,
            },
            ..AgentConfig::defaults()
        };
        std::fs::write(dir.join(&s.id).join("agent.toml"), cfg.to_toml())
            .map_err(|e| e.to_string())?;
        let load = 15.0
            + (i % 7) as f64 * 9.0
            + if s.cell == "frankfurt" && s.site.ends_with("-b") {
                55.0
            } else {
                0.0
            };
        let extras = Extras {
            time: Arc::new(SystemTime),
            probe: Some(Arc::new(DemoProbe::new(i as u64 + 7, load))),
            runner: Some(Arc::new(MemoryRunner::new())),
            transport: None,
            seed: g.entries.clone(),
            duties: None,
        };
        let st = start(&cfg, extras).await?;
        if let Some(addr) = st.panel_addr {
            panels.push((s.cell.clone(), addr));
        }
        started.push(st);
    }
    let owner = AdminId::new(plan.owner.clone()).map_err(|e| e.to_string())?;
    let password = random_password();
    let phc = celliary_trust::hash_password(&password).map_err(|e| e.to_string())?;
    let node = &started[0].node;
    let write = |action: Action| {
        node.journal
            .write(
                Draft::new(action),
                Author::Admin(owner.clone()),
                time.now_ms(),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    write(Action::AdminCredentials {
        admin: owner.clone(),
        public_key: None,
        password_phc: Some(phc),
        totp_sealed: None,
    })?;
    write(Action::LevelCreate {
        level: LevelId::new("prod").expect("valid level"),
        name: "Production".into(),
        kind: LevelKind::Production,
        priority: 10,
        servers: None,
        domain_prefix: None,
        resource_share: 100,
    })?;
    write(Action::AppDeploy {
        level: LevelId::new("prod").expect("valid level"),
        app: AppId::new("shop").expect("valid app"),
        manifest: SHOP.into(),
        version: "1.4.2".into(),
    })?;
    if plan.cells.iter().any(|c| c.id == "frankfurt") {
        write(Action::AppDeploy {
            level: LevelId::new("prod").expect("valid level"),
            app: AppId::new("crm").expect("valid app"),
            manifest: CRM.into(),
            version: "3.0.1".into(),
        })?;
    }
    if let Some(ui) = &opts.ui_dir
        && !ui.join("index.html").exists()
    {
        eprintln!(
            "warning: {} has no index.html; build the UI with crates/celliary-ui/build.sh",
            ui.display()
        );
    }
    println!(
        "Celliary demo comb: {} cells, {} servers, data in {}",
        plan.cells.len(),
        plan.servers.len(),
        dir.display()
    );
    for (cell, addr) in &panels {
        println!("  panel of {cell}: http://{addr}");
    }
    println!(
        "Sign in as {} with the generated demo password {password}",
        plan.owner
    );
    println!("Press Ctrl+C to stop.");
    tokio::signal::ctrl_c().await.map_err(|e| e.to_string())?;
    for s in started {
        for t in s.tasks {
            t.abort();
        }
    }
    Ok(())
}
