use crate::runner::{Running, UnitSpec};
use celliary_cell::plan::app_cells;
use celliary_cell::{Demand, Placement, ReleasePolicy, version_for};
use celliary_core::*;
use celliary_manifest::{
    AppManifest, HealthCheck, InstanceSpec, Protocol, instance_ports, quadlet_unit,
};
use celliary_net::{EnvoyProtocol, EnvoyRoute, Upstream};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub const HOST_PORTS: (u16, u16) = (20_000, 29_999);
pub const LISTEN_PORTS: (u16, u16) = (30_000, 39_999);
pub const PORT_BLOCK: u16 = 16;
pub const DEFAULT_DRAIN_MS: u64 = 10_000;
pub const RESTART_BACKOFF_MS: u64 = 30_000;

#[derive(Clone, Debug)]
pub struct Desired {
    pub level: LevelId,
    pub app: AppId,
    pub component: String,
    pub slot: u32,
    pub version: String,
    pub manifest: AppManifest,
}

impl Desired {
    pub fn key(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.level, self.app, self.component, self.slot
        )
    }

    pub fn instance(&self, color: char) -> String {
        format!("s{}-{color}", self.slot)
    }

    pub fn name(&self, color: char) -> String {
        format!(
            "celliary-{}-{}-{}-{}",
            self.level,
            self.app,
            self.component,
            self.instance(color)
        )
    }

    fn drain_ms(&self) -> u64 {
        self.manifest
            .components
            .get(&self.component)
            .and_then(|c| c.drain)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(DEFAULT_DRAIN_MS)
    }

    fn health_path(&self) -> Option<String> {
        match &self
            .manifest
            .components
            .get(&self.component)?
            .health
            .as_ref()?
            .check
        {
            HealthCheck::Http { path, .. } => Some(path.clone()),
            _ => None,
        }
    }
}

pub fn desired(
    state: &CombState,
    server: &ServerId,
    cell: &CellId,
    placement: &Placement,
    demands: &[Demand],
    policy: &ReleasePolicy,
) -> (Vec<Desired>, Vec<String>) {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for a in placement.on_server(server) {
        let cells = app_cells(demands, &a.level, &a.app);
        let Some((version, text)) = version_for(
            state,
            &a.level,
            &a.app,
            (cell, server),
            &cells,
            placement,
            policy,
        ) else {
            continue;
        };
        match celliary_manifest::parse(&text) {
            Ok(manifest) => out.push(Desired {
                level: a.level.clone(),
                app: a.app.clone(),
                component: a.component.clone(),
                slot: a.slot,
                version,
                manifest,
            }),
            Err(e) => errors.push(format!(
                "{}/{}: manifest of version {version} does not parse: {e}",
                a.level, a.app
            )),
        }
    }
    (out, errors)
}

pub fn without_limits(unit: &str) -> String {
    unit.lines()
        .filter_map(|line| match line.strip_prefix("PodmanArgs=") {
            Some(args) => {
                let kept: Vec<&str> = args
                    .split_whitespace()
                    .filter(|a| !a.starts_with("--cpus") && !a.starts_with("--memory"))
                    .collect();
                (!kept.is_empty()).then(|| format!("PodmanArgs={}", kept.join(" ")))
            }
            None => Some(line.to_string()),
        })
        .collect::<Vec<_>>()
        .join(
            "
",
        )
        + "
"
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Allocations {
    pub host: BTreeMap<String, u16>,
    pub listen: BTreeMap<String, u16>,
}

fn allocate(
    map: &mut BTreeMap<String, u16>,
    key: &str,
    range: (u16, u16),
    block: u16,
) -> Option<u16> {
    if let Some(p) = map.get(key) {
        return Some(*p);
    }
    let used: BTreeSet<u16> = map.values().copied().collect();
    let mut p = range.0;
    while p.checked_add(block - 1)? <= range.1 {
        if !used.contains(&p) {
            map.insert(key.to_string(), p);
            return Some(p);
        }
        p = p.checked_add(block)?;
    }
    None
}

#[derive(Default)]
pub struct Workloads {
    pub alloc: Allocations,
    started: BTreeMap<String, u64>,
    retiring: BTreeMap<String, u64>,
    active: BTreeMap<String, String>,
    pub listen_ip: Option<IpAddr>,
    pub extras: BTreeMap<String, Vec<String>>,
    pub no_limits: bool,
    pub book: BTreeMap<String, u16>,
}

#[derive(Debug, Default)]
pub struct Ops {
    pub start: Vec<UnitSpec>,
    pub stop: Vec<String>,
    pub instances: Vec<InstanceReport>,
    pub routes: Vec<EnvoyRoute>,
    pub errors: Vec<String>,
}

fn healthy(r: &Running, probes: &BTreeMap<String, bool>) -> bool {
    r.up && r
        .healthy
        .or_else(|| probes.get(&r.name).copied())
        .unwrap_or(true)
}

impl Workloads {
    pub fn new(alloc: Allocations) -> Self {
        Self {
            alloc,
            ..Self::default()
        }
    }

    pub fn host_base(&self, name: &str) -> Option<u16> {
        self.alloc.host.get(name).copied()
    }

    pub fn health_targets(&self, desired: &[Desired]) -> Vec<(String, u16, Option<String>)> {
        let mut out = Vec::new();
        for d in desired {
            let Some(c) = d.manifest.components.get(&d.component) else {
                continue;
            };
            let Some((port_name, _)) = c.health_port() else {
                continue;
            };
            let index = c.ports.keys().position(|k| k == port_name).unwrap_or(0) as u16;
            for color in ['a', 'b'] {
                let name = d.name(color);
                if let Some(base) = self.host_base(&name) {
                    out.push((name, base + index, d.health_path()));
                }
            }
        }
        out
    }

    fn spec(&mut self, d: &Desired, color: char) -> Result<UnitSpec, String> {
        let name = d.name(color);
        let base = allocate(&mut self.alloc.host, &name, HOST_PORTS, PORT_BLOCK)
            .ok_or("no free host ports left")?;
        let instance = InstanceSpec {
            level: d.level.to_string(),
            instance: d.instance(color),
            version: d.version.clone(),
            host_port_base: base,
            env_file: None,
            network: None,
        };
        let mut unit =
            quadlet_unit(&d.manifest, &d.component, &instance).map_err(|e| e.to_string())?;
        if self.no_limits {
            unit = without_limits(&unit);
        }
        if let Some(lines) = self.extras.get(&d.key()).filter(|l| !l.is_empty()) {
            unit = unit.replacen(
                "[Container]\n",
                &format!("[Container]\n{}\n", lines.join("\n")),
                1,
            );
        }
        let labels = BTreeMap::from([
            ("celliary.level".to_string(), d.level.to_string()),
            ("celliary.app".to_string(), d.app.to_string()),
            ("celliary.component".to_string(), d.component.clone()),
            ("celliary.instance".to_string(), d.instance(color)),
            ("celliary.version".to_string(), d.version.clone()),
        ]);
        Ok(UnitSpec { name, unit, labels })
    }

    pub fn reconcile(
        &mut self,
        desired: &[Desired],
        running: &[Running],
        probes: &BTreeMap<String, bool>,
        ready_timeout_ms: u64,
        now_ms: u64,
    ) -> Ops {
        let mut ops = Ops::default();
        let mut listening: BTreeSet<u16> = BTreeSet::new();
        let by_name: BTreeMap<&str, &Running> =
            running.iter().map(|r| (r.name.as_str(), r)).collect();
        let mut wanted: BTreeSet<String> = BTreeSet::new();
        for d in desired {
            let key = d.key();
            let names = [d.name('a'), d.name('b')];
            wanted.extend(names.iter().cloned());
            let present: Vec<(char, &Running)> = ['a', 'b']
                .into_iter()
                .zip(names.iter())
                .filter_map(|(c, n)| by_name.get(n.as_str()).map(|r| (c, *r)))
                .collect();
            let current = present
                .iter()
                .find(|(_, r)| r.label("version") == Some(d.version.as_str()))
                .copied();
            let previous_active = self.active.get(&key).cloned();
            match current {
                None => {
                    let free = ['a', 'b']
                        .into_iter()
                        .find(|c| !present.iter().any(|(x, _)| x == c));
                    match free {
                        Some(color) => match self.spec(d, color) {
                            Ok(spec) => {
                                self.started.insert(spec.name.clone(), now_ms);
                                ops.start.push(spec);
                            }
                            Err(e) => ops.errors.push(format!("{key}: {e}")),
                        },
                        None => {
                            let keep = previous_active.clone().unwrap_or_else(|| names[0].clone());
                            for (_, r) in &present {
                                if r.name != keep {
                                    ops.stop.push(r.name.clone());
                                }
                            }
                        }
                    }
                }
                Some((color, r)) => {
                    let ok = healthy(r, probes);
                    let started = *self.started.entry(r.name.clone()).or_insert(now_ms);
                    if ok {
                        self.active.insert(key.clone(), r.name.clone());
                        self.retiring.remove(&r.name);
                    } else if !r.up && now_ms.saturating_sub(started) >= RESTART_BACKOFF_MS {
                        match self.spec(d, color) {
                            Ok(spec) => {
                                self.started.insert(spec.name.clone(), now_ms);
                                ops.stop.push(r.name.clone());
                                ops.start.push(spec);
                            }
                            Err(e) => ops.errors.push(format!("{key}: {e}")),
                        }
                    } else if now_ms.saturating_sub(started) > ready_timeout_ms {
                        ops.errors.push(format!(
                            "{key}: version {} did not become healthy in {} s",
                            d.version,
                            ready_timeout_ms / 1000
                        ));
                    }
                }
            }
            let active = self
                .active
                .get(&key)
                .cloned()
                .filter(|n| by_name.get(n.as_str()).is_some_and(|r| healthy(r, probes)));
            for (_, r) in &present {
                let is_active = active.as_deref() == Some(r.name.as_str());
                if !is_active && current.is_some_and(|(_, c)| c.name == r.name) {
                    continue;
                }
                if !is_active && active.is_some() {
                    let stop_at = *self
                        .retiring
                        .entry(r.name.clone())
                        .or_insert(now_ms + d.drain_ms());
                    if now_ms >= stop_at {
                        ops.stop.push(r.name.clone());
                    }
                }
            }
            for (_, r) in &present {
                let base = self.host_base(&r.name).unwrap_or(0);
                ops.instances.push(InstanceReport {
                    level: d.level.clone(),
                    app: d.app.clone(),
                    component: d.component.clone(),
                    instance: r.label("instance").unwrap_or_default().to_string(),
                    version: r.label("version").unwrap_or_default().to_string(),
                    port: base,
                    healthy: healthy(r, probes),
                    active: active.as_deref() == Some(r.name.as_str()),
                    cpu_percent: 0.0,
                    memory_mb: 0,
                    requests_per_s: 0.0,
                    errors_per_s: 0.0,
                    p95_ms: 0.0,
                });
            }
            if let Some(active) = &active
                && let Some(base) = self.host_base(active)
            {
                for (port_name, host, _, protocol) in
                    instance_ports(&d.manifest, &d.component, base)
                {
                    let route = format!(
                        "{}-{}-{}-s{}-{port_name}",
                        d.level, d.app, d.component, d.slot
                    );
                    if protocol == Protocol::Udp {
                        continue;
                    }
                    let booked =
                        celliary_net::book::book_key(&d.level, &d.app, &d.component, &port_name);
                    let Some(listen) = self.book.get(&booked).copied() else {
                        ops.errors
                            .push(format!("{key}: port {port_name} has no booked port"));
                        continue;
                    };
                    if !listening.insert(listen) {
                        continue;
                    }
                    ops.routes.push(EnvoyRoute {
                        name: route,
                        listen: SocketAddr::new(
                            self.listen_ip.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
                            listen,
                        ),
                        protocol: if protocol == Protocol::Http {
                            EnvoyProtocol::Http
                        } else {
                            EnvoyProtocol::Tcp
                        },
                        active: Upstream {
                            instance: active.clone(),
                            port: host,
                        },
                        health_path: if protocol == Protocol::Http {
                            d.health_path()
                        } else {
                            None
                        },
                        drain_ms: d.drain_ms(),
                    });
                }
            }
        }
        for r in running {
            if r.label("app").is_some() && !wanted.contains(&r.name) {
                let stop_at = *self
                    .retiring
                    .entry(r.name.clone())
                    .or_insert(now_ms + DEFAULT_DRAIN_MS);
                if now_ms >= stop_at {
                    ops.stop.push(r.name.clone());
                }
            }
        }
        for name in &ops.stop {
            self.started.remove(name);
            self.retiring.remove(name);
            if !wanted.contains(name) {
                self.alloc.host.remove(name);
            }
        }
        self.active
            .retain(|k, _| desired.iter().any(|d| &d.key() == k));
        ops.stop.sort();
        ops.stop.dedup();
        ops
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_can_be_left_out_for_servers_without_cgroup_controllers() {
        let unit = "[Container]
Image=x
PodmanArgs=--cpus=0.2 --memory=67108864 --pids-limit=0

[Service]
Restart=always
";
        assert_eq!(
            without_limits(unit),
            "[Container]
Image=x
PodmanArgs=--pids-limit=0

[Service]
Restart=always
"
        );
        assert!(
            !without_limits(
                "[Container]
PodmanArgs=--cpus=1
"
            )
            .contains("PodmanArgs")
        );
    }

    const MANIFEST: &str = r#"
[app]
name = "shop"
cells = ["madrid"]

[component.web]
image = "registry.example/shop@sha256:01"
ports = { http = 8080 }
drain = "5s"
health = { http = "/ready" }
"#;

    fn want(version: &str) -> Desired {
        Desired {
            level: LevelId::new("prod").unwrap(),
            app: AppId::new("shop").unwrap(),
            component: "web".into(),
            slot: 0,
            version: version.into(),
            manifest: celliary_manifest::parse(MANIFEST).unwrap(),
        }
    }

    fn booked() -> Workloads {
        Workloads {
            book: BTreeMap::from([("prod/shop/web/http".to_string(), 30080)]),
            ..Workloads::default()
        }
    }

    fn up(spec: &UnitSpec, healthy: bool) -> Running {
        Running {
            name: spec.name.clone(),
            labels: spec.labels.clone(),
            up: true,
            healthy: Some(healthy),
        }
    }

    #[test]
    fn blue_green_switches_only_when_the_new_copy_is_healthy() {
        let mut w = booked();
        let none = BTreeMap::new();
        let ops = w.reconcile(&[want("1")], &[], &none, 60_000, 0);
        assert_eq!(ops.start.len(), 1);
        let v1 = ops.start[0].clone();
        assert!(v1.unit.contains("celliary.version=1"));
        let ops = w.reconcile(&[want("1")], &[up(&v1, true)], &none, 60_000, 1_000);
        assert!(ops.start.is_empty() && ops.stop.is_empty());
        assert_eq!(ops.routes.len(), 1);
        assert_eq!(ops.routes[0].active.instance, v1.name);
        assert_eq!(ops.routes[0].health_path.as_deref(), Some("/ready"));
        let listen = ops.routes[0].listen;

        let ops = w.reconcile(&[want("2")], &[up(&v1, true)], &none, 60_000, 2_000);
        assert_eq!(ops.start.len(), 1);
        let v2 = ops.start[0].clone();
        assert_ne!(v2.name, v1.name);
        assert_ne!(w.host_base(&v2.name), w.host_base(&v1.name));

        let ops = w.reconcile(
            &[want("2")],
            &[up(&v1, true), up(&v2, false)],
            &none,
            60_000,
            3_000,
        );
        assert_eq!(ops.routes[0].active.instance, v1.name);
        assert!(ops.stop.is_empty());
        assert!(
            ops.instances
                .iter()
                .any(|i| i.version == "2" && !i.healthy && !i.active)
        );

        let ops = w.reconcile(
            &[want("2")],
            &[up(&v1, true), up(&v2, true)],
            &none,
            60_000,
            4_000,
        );
        assert_eq!(ops.routes[0].active.instance, v2.name);
        assert_eq!(ops.routes[0].listen, listen);
        assert!(ops.stop.is_empty());
        let ops = w.reconcile(
            &[want("2")],
            &[up(&v1, true), up(&v2, true)],
            &none,
            60_000,
            9_000,
        );
        assert_eq!(ops.stop, vec![v1.name.clone()]);
    }

    #[test]
    fn a_copy_that_never_gets_healthy_is_reported() {
        let mut w = Workloads::default();
        let none = BTreeMap::new();
        let v1 = w.reconcile(&[want("1")], &[], &none, 10_000, 0).start[0].clone();
        let ops = w.reconcile(&[want("1")], &[up(&v1, false)], &none, 10_000, 20_000);
        assert!(
            ops.errors[0].contains("did not become healthy"),
            "{:?}",
            ops.errors
        );
        assert!(ops.routes.is_empty());
    }

    #[test]
    fn copies_no_longer_wanted_are_stopped_after_drain() {
        let mut w = Workloads::default();
        let none = BTreeMap::new();
        let v1 = w.reconcile(&[want("1")], &[], &none, 10_000, 0).start[0].clone();
        w.reconcile(&[want("1")], &[up(&v1, true)], &none, 10_000, 1_000);
        assert!(
            w.reconcile(&[], &[up(&v1, true)], &none, 10_000, 2_000)
                .stop
                .is_empty()
        );
        assert_eq!(
            w.reconcile(
                &[],
                &[up(&v1, true)],
                &none,
                10_000,
                2_000 + DEFAULT_DRAIN_MS
            )
            .stop,
            vec![v1.name.clone()]
        );
        assert!(w.host_base(&v1.name).is_none());
    }

    #[test]
    fn ports_are_allocated_in_blocks_and_reused() {
        let mut m = BTreeMap::new();
        assert_eq!(allocate(&mut m, "a", (100, 131), 16), Some(100));
        assert_eq!(allocate(&mut m, "b", (100, 131), 16), Some(116));
        assert_eq!(allocate(&mut m, "c", (100, 131), 16), None);
        assert_eq!(allocate(&mut m, "a", (100, 131), 16), Some(100));
        m.remove("a");
        assert_eq!(allocate(&mut m, "c", (100, 131), 16), Some(100));
    }
}
