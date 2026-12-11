use crate::placement::{Demand, Placement, replicas};
use crate::rollout::{self, InstanceHealth, ReleasePolicy, latest_release};
use celliary_core::action::Draft;
use celliary_core::status::{CellStatus, HealthView, evaluate};
use celliary_core::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub dead_after_ms: u64,
    pub clock_good_ms: u64,
    pub clock_tolerance_ms: i64,
    pub cell_clock_bad_ms: i64,
    pub scale_up_after_ms: u64,
    pub scale_down_after_ms: u64,
    pub outage_after_ms: u64,
    pub alert_after_ms: u64,
    pub resolve_after_ms: u64,
    pub release: ReleasePolicy,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            dead_after_ms: 120_000,
            clock_good_ms: 600_000,
            clock_tolerance_ms: 250,
            cell_clock_bad_ms: 1_000,
            scale_up_after_ms: 120_000,
            scale_down_after_ms: 600_000,
            outage_after_ms: 180_000,
            alert_after_ms: 30_000,
            resolve_after_ms: 60_000,
            release: ReleasePolicy::default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Memory {
    above_since: BTreeMap<String, u64>,
    below_since: BTreeMap<String, u64>,
    cell_clock_good_since: BTreeMap<CellId, u64>,
    wanted_since: BTreeMap<String, u64>,
    clear_since: BTreeMap<String, u64>,
    alerts_from: Option<u64>,
}

pub struct PlanInput<'a> {
    pub state: &'a CombState,
    pub cell: &'a CellId,
    pub reports: &'a BTreeMap<ServerId, ServerReport>,
    pub demands: &'a [Demand],
    pub placement: &'a Placement,
    pub unreachable: &'a [(CellId, Option<u64>)],
    pub now_ms: u64,
}

impl PlanInput<'_> {
    fn fresh(&self, s: &ServerId, policy: &Policy) -> Option<&ServerReport> {
        self.reports
            .get(s)
            .filter(|r| self.now_ms.saturating_sub(r.at_ms) <= policy.dead_after_ms)
    }
}

pub fn responsible_for(state: &CombState, cell: &CellId) -> Option<CellId> {
    let usable =
        |c: &CellId| c != cell && state.cells.get(c).is_some_and(|i| i.quarantined.is_none());
    if let Some(info) = state.cells.get(cell)
        && let Some(g) = info.guardians.iter().map(|g| &g.cell).find(|c| usable(c))
    {
        return Some(g.clone());
    }
    state.cells.keys().find(|c| usable(c)).cloned()
}

pub fn observations(input: &PlanInput, policy: &Policy) -> BTreeMap<ServerId, ServerObservation> {
    input
        .state
        .cell_servers(input.cell)
        .map(|s| {
            let obs = match input.fresh(&s.id, policy) {
                Some(r) => ServerObservation {
                    up: true,
                    ..r.observation.clone()
                },
                None => ServerObservation::default(),
            };
            (s.id.clone(), obs)
        })
        .collect()
}

pub fn health(input: &PlanInput, policy: &Policy) -> HealthView {
    evaluate(input.state, input.cell, &observations(input, policy))
}

pub fn plan(input: &PlanInput, policy: &Policy, memory: &mut Memory) -> Vec<Draft> {
    let mut out = Vec::new();
    liveness(input, policy, &mut out);
    clocks(input, policy, memory, &mut out);
    releases(input, policy, &mut out);
    scaling(input, policy, memory, &mut out);
    let view = health(input, policy);
    alerts(input, policy, memory, &view, &mut out);
    drills(input, &view, &mut out);
    out.into_iter().map(Draft::new).collect()
}

fn liveness(input: &PlanInput, policy: &Policy, out: &mut Vec<Action>) {
    let now = input.now_ms;
    let servers: Vec<&ServerInfo> = input.state.cell_servers(input.cell).collect();
    for s in &servers {
        let own_fresh = input.fresh(&s.id, policy).is_some();
        match s.state {
            ServerState::Active if !own_fresh => {
                if now.saturating_sub(s.joined.wall_ms) <= policy.dead_after_ms {
                    continue;
                }
                let witnesses: Vec<&ServerReport> = servers
                    .iter()
                    .filter(|o| o.id != s.id)
                    .filter_map(|o| input.fresh(&o.id, policy))
                    .collect();
                if witnesses.is_empty() {
                    continue;
                }
                let lost = witnesses
                    .iter()
                    .filter(|w| {
                        w.seen
                            .get(&s.id)
                            .is_none_or(|t| now.saturating_sub(*t) > policy.dead_after_ms)
                    })
                    .count();
                if lost >= witnesses.len().min(2) {
                    out.push(Action::ServerDead {
                        server: s.id.clone(),
                    });
                    if s.has(Role::Voter) {
                        promote_spare(s, &servers, input, policy, out);
                    }
                }
            }
            ServerState::Dead { .. } if own_fresh => out.push(Action::ServerRelease {
                server: s.id.clone(),
            }),
            ServerState::Dead { .. } if s.has(Role::Voter) => {
                promote_spare(s, &servers, input, policy, out)
            }
            _ => {}
        }
    }
}

fn promote_spare(
    dead: &ServerInfo,
    servers: &[&ServerInfo],
    input: &PlanInput,
    policy: &Policy,
    out: &mut Vec<Action>,
) {
    let spare = servers.iter().find(|o| {
        o.site == dead.site
            && o.state == ServerState::Active
            && o.has(Role::Spare)
            && input.fresh(&o.id, policy).is_some()
    });
    if let Some(spare) = spare {
        let mut roles = dead.roles.clone();
        roles.insert(Role::Worker);
        out.push(Action::ServerSetRoles {
            server: spare.id.clone(),
            roles,
        });
        let mut left = dead.roles.clone();
        left.remove(&Role::Voter);
        out.push(Action::ServerSetRoles {
            server: dead.id.clone(),
            roles: left,
        });
    }
}

fn clocks(input: &PlanInput, policy: &Policy, memory: &mut Memory, out: &mut Vec<Action>) {
    let now = input.now_ms;
    for s in input.state.cell_servers(input.cell) {
        let Some(r) = input.fresh(&s.id, policy) else {
            continue;
        };
        match (&s.state, &r.clock.state) {
            (ServerState::Active, ClockState::Failed { .. }) => {
                out.push(Action::ServerQuarantine {
                    server: s.id.clone(),
                    reason: format!("clock: off by {} ms after repair", r.clock.offset_ms),
                })
            }
            (ServerState::Quarantined { reason, .. }, ClockState::GoodSince { since_ms })
                if reason.starts_with("clock")
                    && now.saturating_sub(*since_ms) >= policy.clock_good_ms
                    && r.clock.offset_ms.abs() <= policy.clock_tolerance_ms =>
            {
                out.push(Action::ServerRelease {
                    server: s.id.clone(),
                })
            }
            _ => {}
        }
    }
    let reporters: Vec<&ServerReport> = input
        .state
        .cell_servers(input.cell)
        .filter_map(|s| input.fresh(&s.id, policy))
        .collect();
    for (cell, info) in &input.state.cells {
        if cell == input.cell || responsible_for(input.state, cell).as_ref() != Some(input.cell) {
            continue;
        }
        let offsets: Vec<i64> = reporters
            .iter()
            .filter_map(|r| r.cell_clock_offsets_ms.get(cell).copied())
            .collect();
        if offsets.is_empty() {
            continue;
        }
        let bad = offsets
            .iter()
            .filter(|o| o.abs() > policy.cell_clock_bad_ms)
            .count();
        let good = offsets
            .iter()
            .filter(|o| o.abs() <= policy.clock_tolerance_ms)
            .count();
        let worst = offsets.iter().map(|o| o.abs()).max().unwrap_or(0);
        match &info.quarantined {
            None if bad * 2 > offsets.len() => {
                memory.cell_clock_good_since.remove(cell);
                out.push(Action::CellQuarantine {
                    cell: cell.clone(),
                    reason: format!("clock: off by {worst} ms"),
                });
            }
            Some(reason) if reason.starts_with("clock") => {
                if good * 2 > offsets.len() {
                    let since = *memory
                        .cell_clock_good_since
                        .entry(cell.clone())
                        .or_insert(now);
                    if now.saturating_sub(since) >= policy.clock_good_ms {
                        memory.cell_clock_good_since.remove(cell);
                        out.push(Action::CellRelease { cell: cell.clone() });
                    }
                } else {
                    memory.cell_clock_good_since.remove(cell);
                }
            }
            _ => {}
        }
    }
}

pub fn app_cells(demands: &[Demand], level: &LevelId, app: &AppId) -> Vec<CellId> {
    let mut out: Vec<CellId> = Vec::new();
    for d in demands
        .iter()
        .filter(|d| &d.level == level && &d.app == app)
    {
        for c in &d.cells {
            if !out.contains(c) {
                out.push(c.clone());
            }
        }
    }
    out
}

pub fn instance_health(
    reports: &BTreeMap<ServerId, ServerReport>,
    server: &ServerId,
    level: &LevelId,
    app: &AppId,
    version: &str,
) -> Option<InstanceHealth> {
    let r = reports.get(server)?;
    let list: Vec<&InstanceReport> = r
        .instances
        .iter()
        .filter(|i| &i.level == level && &i.app == app && i.version == version && i.active)
        .collect();
    if list.is_empty() {
        return None;
    }
    let requests: f32 = list.iter().map(|i| i.requests_per_s).sum();
    let errors: f32 = list.iter().map(|i| i.errors_per_s).sum();
    Some(InstanceHealth {
        healthy: list.iter().all(|i| i.healthy),
        error_rate: if requests > 0.0 {
            errors / requests
        } else {
            0.0
        },
    })
}

fn releases(input: &PlanInput, policy: &Policy, out: &mut Vec<Action>) {
    for (level, apps) in &input.state.apps {
        for (app, info) in apps {
            let cells = app_cells(input.demands, level, app);
            if !cells.contains(input.cell) {
                continue;
            }
            let Some(r) = latest_release(input.state, level, app) else {
                continue;
            };
            if r.version != info.version {
                continue;
            }
            let fresh: BTreeMap<ServerId, ServerReport> = input
                .reports
                .iter()
                .filter(|(s, _)| input.fresh(s, policy).is_some())
                .map(|(s, r)| (s.clone(), r.clone()))
                .collect();
            let health = |s: &ServerId| instance_health(&fresh, s, level, app, &r.version);
            if let Some(state) = rollout::advance(
                r,
                input.now_ms,
                &cells,
                input.cell,
                input.placement,
                &health,
                &policy.release,
            ) {
                out.push(Action::ReleaseProgress {
                    release: r.id.clone(),
                    state,
                });
            }
        }
    }
}

fn scaling(input: &PlanInput, policy: &Policy, memory: &mut Memory, out: &mut Vec<Action>) {
    let now = input.now_ms;
    for d in input
        .demands
        .iter()
        .filter(|d| d.cells.contains(input.cell))
    {
        let Some(threshold) = d.cpu_above else {
            continue;
        };
        let key = scale_key(&d.level, &d.app, &d.component, input.cell);
        let loads: Vec<f64> = input
            .state
            .cell_servers(input.cell)
            .filter_map(|s| input.fresh(&s.id, policy))
            .flat_map(|r| r.instances.iter())
            .filter(|i| {
                i.level == d.level && i.app == d.app && i.component == d.component && i.active
            })
            .map(|i| i.cpu_percent as f64 / 100.0)
            .collect();
        if loads.is_empty() {
            continue;
        }
        let avg = loads.iter().sum::<f64>() / loads.len() as f64;
        let current = replicas(input.state, d, input.cell);
        if avg > threshold {
            memory.below_since.remove(&key);
            let since = *memory.above_since.entry(key.clone()).or_insert(now);
            if now.saturating_sub(since) >= policy.scale_up_after_ms && current < d.max {
                memory.above_since.remove(&key);
                out.push(scale(d, input.cell, current + 1));
            }
        } else if avg < threshold / 2.0 {
            memory.above_since.remove(&key);
            let since = *memory.below_since.entry(key.clone()).or_insert(now);
            if now.saturating_sub(since) >= policy.scale_down_after_ms && current > d.min {
                memory.below_since.remove(&key);
                out.push(scale(d, input.cell, current - 1));
            }
        } else {
            memory.above_since.remove(&key);
            memory.below_since.remove(&key);
        }
    }
}

fn scale(d: &Demand, cell: &CellId, replicas: u32) -> Action {
    Action::ScaleSet {
        level: d.level.clone(),
        app: d.app.clone(),
        component: d.component.clone(),
        cell: cell.clone(),
        replicas,
    }
}

pub fn reason_alert(cell: &CellId, reason: &StatusReason) -> Option<(String, Severity)> {
    let (key, sev) = match reason {
        StatusReason::NoVoterQuorum { .. } => ("quorum".to_string(), Severity::Critical),
        StatusReason::NoEntry => ("entry".into(), Severity::Critical),
        StatusReason::NoWorker => ("worker".into(), Severity::Critical),
        StatusReason::SiteDown { site } => (format!("site/{site}"), Severity::Warning),
        StatusReason::ServerDown { server } => (format!("server/{server}/down"), Severity::Warning),
        StatusReason::ServerQuarantined { server, .. } => {
            (format!("server/{server}/quarantine"), Severity::Warning)
        }
        StatusReason::ClockDrift { server, .. } => {
            (format!("server/{server}/clock"), Severity::Warning)
        }
        StatusReason::DiskFull { server, .. } => {
            (format!("server/{server}/disk"), Severity::Warning)
        }
        StatusReason::CapacityHigh { .. } => ("capacity".into(), Severity::Warning),
        StatusReason::SparesShort { site, .. } => (format!("spares/{site}"), Severity::Warning),
        StatusReason::CellQuarantined { .. } => ("quarantine".into(), Severity::Warning),
        StatusReason::GuardianMissing => ("guardian".into(), Severity::Info),
        StatusReason::ServedByGuardian { .. } => ("takeover".into(), Severity::Warning),
        StatusReason::Alert { .. } => return None,
    };
    Some((format!("{cell}/{key}"), sev))
}

fn alerts(
    input: &PlanInput,
    policy: &Policy,
    memory: &mut Memory,
    view: &HealthView,
    out: &mut Vec<Action>,
) {
    let cell = input.cell;
    let mut want: BTreeMap<String, (Severity, String)> = BTreeMap::new();
    for r in &view.reasons {
        if let Some((key, sev)) = reason_alert(cell, r) {
            let mut text = r.text();
            if matches!(r, StatusReason::CapacityHigh { .. }) {
                text.push_str("; consider opening a new cell in the same region");
            }
            want.insert(key, (sev, text));
        }
    }
    for u in &input.placement.unplaced {
        if &u.cell == cell {
            want.insert(
                format!("{cell}/unplaced/{}/{}/{}", u.level, u.app, u.component),
                (
                    Severity::Warning,
                    format!(
                        "{} cop(ies) of {}/{}/{} could not be placed: not enough CPU or memory",
                        u.missing, u.level, u.app, u.component
                    ),
                ),
            );
        }
    }
    let mut owned_silent: BTreeSet<String> = BTreeSet::new();
    for (other, since) in input.unreachable {
        if responsible_for(input.state, other).as_ref() != Some(cell) {
            continue;
        }
        let key = format!("{other}/silent");
        owned_silent.insert(key.clone());
        let Some(since) = since else { continue };
        let silent_for = input.now_ms.saturating_sub(*since);
        if silent_for < policy.outage_after_ms {
            continue;
        }
        let reachable: BTreeSet<&CellId> = input
            .state
            .cells
            .keys()
            .filter(|c| !input.unreachable.iter().any(|(u, _)| u == *c))
            .collect();
        let guardian = input.state.cells.get(other).and_then(|i| {
            i.guardians
                .iter()
                .find(|g| reachable.contains(&g.cell))
                .cloned()
        });
        let text = match guardian {
            Some(g) => format!(
                "cell {other} has been silent for {} min; guardian {} ({:?}) can take over",
                silent_for / 60_000,
                g.cell,
                g.mode
            ),
            None => format!(
                "cell {other} has been silent for {} min and has no reachable guardian",
                silent_for / 60_000
            ),
        };
        want.insert(key, (Severity::Critical, text));
    }
    let now = input.now_ms;
    memory.wanted_since.retain(|k, _| want.contains_key(k));
    for k in want.keys() {
        memory.wanted_since.entry(k.clone()).or_insert(now);
        memory.clear_since.remove(k);
    }
    let first = *memory.alerts_from.get_or_insert(now);
    if now.saturating_sub(first) < policy.alert_after_ms {
        return;
    }
    let active: BTreeMap<&str, &Alert> = input
        .state
        .active_alerts()
        .map(|a| (a.key.as_str(), a))
        .collect();
    memory
        .clear_since
        .retain(|k, _| active.contains_key(k.as_str()));
    for (key, (severity, text)) in &want {
        let held = now.saturating_sub(memory.wanted_since.get(key).copied().unwrap_or(now));
        if *severity != Severity::Critical && held < policy.alert_after_ms {
            continue;
        }
        if !active.contains_key(key.as_str()) {
            out.push(Action::AlertRaise {
                alert: ObjectId::generate("alert"),
                cell: Some(cell.clone()),
                severity: *severity,
                key: key.clone(),
                text: text.clone(),
                server: key
                    .strip_prefix(&format!("{cell}/server/"))
                    .and_then(|k| k.split('/').next())
                    .and_then(|s| ServerId::new(s).ok()),
            });
        }
    }
    let prefix = format!("{cell}/");
    for (key, alert) in &active {
        let silent_of = key
            .strip_suffix("/silent")
            .and_then(|c| CellId::new(c).ok());
        let ours = key.starts_with(&prefix)
            || owned_silent.contains(*key)
            || silent_of.is_some_and(|c| responsible_for(input.state, &c).as_ref() == Some(cell));
        if ours && !want.contains_key(*key) {
            let since = *memory.clear_since.entry(key.to_string()).or_insert(now);
            if now.saturating_sub(since) >= policy.resolve_after_ms {
                memory.clear_since.remove(*key);
                out.push(Action::AlertResolve {
                    alert: alert.id.clone(),
                });
            }
        }
    }
}

fn drill_cell<'a>(state: &'a CombState, kind: &'a DrillKind) -> Option<&'a CellId> {
    match kind {
        DrillKind::KillServer { server } => state.servers.get(server).map(|s| &s.cell),
        DrillKind::CutSite { cell, .. } | DrillKind::CellFailover { cell, .. } => Some(cell),
    }
}

fn drills(input: &PlanInput, view: &HealthView, out: &mut Vec<Action>) {
    for d in input.state.drills.values() {
        if d.state != DrillState::Scheduled || d.at_ms > input.now_ms {
            continue;
        }
        if drill_cell(input.state, &d.kind) != Some(input.cell) {
            continue;
        }
        let blocking: Vec<String> = view
            .reasons
            .iter()
            .filter(|r| !matches!(r, StatusReason::GuardianMissing))
            .map(|r| r.text())
            .collect();
        let state = if view.status == CellStatus::Healthy || blocking.is_empty() {
            DrillState::Running
        } else {
            DrillState::Skipped {
                reason: format!("the cell was not healthy: {}", blocking.join("; ")),
            }
        };
        out.push(Action::DrillUpdate {
            drill: d.id.clone(),
            state,
        });
    }
}
