use celliary_core::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Demand {
    pub level: LevelId,
    pub app: AppId,
    pub component: String,
    pub cells: Vec<CellId>,
    pub extra_cells: Vec<CellId>,
    pub min: u32,
    pub max: u32,
    pub cpu: f64,
    pub memory_mb: u64,
    pub public: bool,
    pub cpu_above: Option<f64>,
}

impl Demand {
    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.level, self.app, self.component)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Assignment {
    pub level: LevelId,
    pub app: AppId,
    pub component: String,
    pub cell: CellId,
    pub server: ServerId,
    pub slot: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub assignments: Vec<Assignment>,
    pub unplaced: Vec<Unplaced>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Unplaced {
    pub level: LevelId,
    pub app: AppId,
    pub component: String,
    pub cell: CellId,
    pub missing: u32,
}

impl Placement {
    pub fn on_server<'a>(
        &'a self,
        server: &'a ServerId,
    ) -> impl Iterator<Item = &'a Assignment> + 'a {
        self.assignments.iter().filter(move |a| &a.server == server)
    }

    pub fn servers_for(
        &self,
        level: &LevelId,
        app: &AppId,
        component: &str,
        cell: &CellId,
    ) -> Vec<ServerId> {
        let mut out: Vec<ServerId> = self
            .assignments
            .iter()
            .filter(|a| {
                &a.level == level && &a.app == app && a.component == component && &a.cell == cell
            })
            .map(|a| a.server.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    pub fn app_servers(&self, level: &LevelId, app: &AppId, cell: &CellId) -> Vec<ServerId> {
        let set: BTreeSet<ServerId> = self
            .assignments
            .iter()
            .filter(|a| &a.level == level && &a.app == app && &a.cell == cell)
            .map(|a| a.server.clone())
            .collect();
        set.into_iter().collect()
    }
}

#[derive(Default, Clone)]
struct Load {
    cpu: f64,
    memory_mb: u64,
    count: u32,
}

pub fn replicas(state: &CombState, d: &Demand, cell: &CellId) -> u32 {
    let home = d.cells.iter().any(|c| &state.home_of(c) == cell);
    let floor = if home { d.min.min(d.max) } else { 0 };
    state
        .scales
        .get(&scale_key(&d.level, &d.app, &d.component, cell))
        .copied()
        .unwrap_or(floor)
        .clamp(floor, d.max.max(d.min))
}

pub fn eligible(state: &CombState, level: &LevelId, cell: &CellId) -> Vec<ServerInfo> {
    let allowed = state.levels.get(level).and_then(|l| l.servers.clone());
    let mut out: Vec<ServerInfo> = state
        .cell_servers(cell)
        .filter(|s| s.state == ServerState::Active)
        .filter(|s| s.has(Role::Worker) && !s.has(Role::Spare))
        .filter(|s| allowed.as_ref().is_none_or(|a| a.contains(&s.id)))
        .cloned()
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn rendezvous(demand: &str, cell: &CellId, server: &ServerId) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in demand
        .bytes()
        .chain(*b"|")
        .chain(cell.as_str().bytes())
        .chain(*b"|")
        .chain(server.as_str().bytes())
    {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h
}

pub fn place(state: &CombState, demands: &[Demand]) -> Placement {
    let mut ordered: Vec<&Demand> = demands.iter().collect();
    ordered.sort_by(|a, b| {
        let pa = state.levels.get(&a.level).map(|l| l.priority).unwrap_or(0);
        let pb = state.levels.get(&b.level).map(|l| l.priority).unwrap_or(0);
        pb.cmp(&pa).then_with(|| a.key().cmp(&b.key()))
    });
    let mut load: BTreeMap<ServerId, Load> = BTreeMap::new();
    let mut out = Placement::default();
    for d in ordered {
        let mut cells: Vec<CellId> = Vec::new();
        for c in d.cells.iter().chain(d.extra_cells.iter()) {
            let home = state.home_of(c);
            if !cells.contains(&home) {
                cells.push(home);
            }
        }
        for cell in &cells {
            if !state.cells.contains_key(cell) {
                continue;
            }
            let servers = eligible(state, &d.level, cell);
            let want = replicas(state, d, cell);
            let mut per_site: BTreeMap<SiteId, u32> = BTreeMap::new();
            let mut per_server: BTreeMap<ServerId, u32> = BTreeMap::new();
            let mut placed = 0;
            for slot in 0..want {
                let pick = servers
                    .iter()
                    .filter(|s| {
                        let l = load.get(&s.id).cloned().unwrap_or_default();
                        l.cpu + d.cpu <= s.cpu as f64 + 1e-9
                            && l.memory_mb + d.memory_mb <= s.memory_mb
                    })
                    .min_by(|a, b| {
                        let key = |s: &ServerInfo| {
                            (
                                per_server.get(&s.id).copied().unwrap_or(0),
                                per_site.get(&s.site).copied().unwrap_or(0),
                                u64::MAX - rendezvous(&d.key(), cell, &s.id),
                            )
                        };
                        key(a).cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
                    })
                    .cloned();
                let Some(s) = pick else { break };
                let l = load.entry(s.id.clone()).or_default();
                l.cpu += d.cpu;
                l.memory_mb += d.memory_mb;
                l.count += 1;
                *per_site.entry(s.site.clone()).or_default() += 1;
                *per_server.entry(s.id.clone()).or_default() += 1;
                out.assignments.push(Assignment {
                    level: d.level.clone(),
                    app: d.app.clone(),
                    component: d.component.clone(),
                    cell: cell.clone(),
                    server: s.id.clone(),
                    slot,
                });
                placed += 1;
            }
            if placed < want {
                out.unplaced.push(Unplaced {
                    level: d.level.clone(),
                    app: d.app.clone(),
                    component: d.component.clone(),
                    cell: cell.clone(),
                    missing: want - placed,
                });
            }
        }
    }
    out.assignments.sort();
    out
}

pub fn headroom(
    state: &CombState,
    cell: &CellId,
    placement: &Placement,
    demands: &[Demand],
) -> (f64, f64) {
    let by_key: BTreeMap<String, &Demand> = demands.iter().map(|d| (d.key(), d)).collect();
    let mut cpu_total = 0.0;
    let mut mem_total = 0.0;
    for s in state
        .cell_servers(cell)
        .filter(|s| s.state == ServerState::Active && s.has(Role::Worker))
    {
        cpu_total += s.cpu as f64;
        mem_total += s.memory_mb as f64;
    }
    let mut cpu_used = 0.0;
    let mut mem_used = 0.0;
    for a in placement.assignments.iter().filter(|a| &a.cell == cell) {
        if let Some(d) = by_key.get(&format!("{}/{}/{}", a.level, a.app, a.component)) {
            cpu_used += d.cpu;
            mem_used += d.memory_mb as f64;
        }
    }
    let frac = |u: f64, t: f64| if t <= 0.0 { 1.0 } else { u / t };
    (frac(cpu_used, cpu_total), frac(mem_used, mem_total))
}
