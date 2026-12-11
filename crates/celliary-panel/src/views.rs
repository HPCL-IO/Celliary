use crate::ctx::Panel;
use celliary_cell::plan::{PlanInput, health};
use celliary_cell::{Assignment, Placement};
use celliary_core::status::evaluate;
use celliary_core::*;
use celliary_journal::SplitView;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reason {
    pub kind: String,
    pub text: String,
}

impl From<&StatusReason> for Reason {
    fn from(r: &StatusReason) -> Self {
        let kind = serde_json::to_value(r)
            .ok()
            .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(str::to_string))
            .unwrap_or_default();
        Self {
            kind,
            text: r.text(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CellCard {
    pub id: CellId,
    pub name: String,
    pub zone: ZoneId,
    pub city: String,
    pub geo: GeoPoint,
    pub status: CellStatus,
    pub reasons: Vec<Reason>,
    pub capacity_percent: u8,
    pub servers_up: u32,
    pub servers_total: u32,
    pub sites: Vec<SiteInfo>,
    pub guardians: Vec<Guardian>,
    pub quarantined: Option<String>,
    pub served_by: Option<CellId>,
    pub reachable: bool,
    pub live: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Line {
    pub from: String,
    pub to: String,
    pub rtt_ms: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Me {
    pub server: ServerId,
    pub cell: CellId,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalSummary {
    pub entries: usize,
    pub uncommitted: usize,
    pub parked: usize,
    pub conflicts: usize,
    pub rejected: usize,
    pub version: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Overview {
    pub now_ms: u64,
    pub comb: Option<CombInfo>,
    pub me: Option<Me>,
    pub cells: Vec<CellCard>,
    pub split: SplitView,
    pub alerts: Vec<Alert>,
    pub journal: JournalSummary,
    pub faces: Vec<Line>,
    pub servers: usize,
    pub levels: usize,
    pub apps: usize,
    pub monthly_cost: Vec<Money>,
}

fn status_from_alerts(state: &CombState, cell: &CellId) -> (CellStatus, Vec<Reason>) {
    let mut status = CellStatus::Healthy;
    let mut reasons = Vec::new();
    for a in state
        .active_alerts()
        .filter(|a| a.cell.as_ref() == Some(cell) || a.key.starts_with(&format!("{cell}/")))
    {
        let s = match a.severity {
            Severity::Critical => CellStatus::Outage,
            Severity::Warning => CellStatus::Danger,
            Severity::Info => CellStatus::Healthy,
        };
        if a.key.ends_with("/silent") && !a.key.starts_with(&format!("{cell}/")) {
            continue;
        }
        status = status.max(s);
        if a.severity >= Severity::Warning {
            reasons.push(Reason {
                kind: "alert".into(),
                text: a.text.clone(),
            });
        }
    }
    (status, reasons)
}

pub fn cell_cards(
    panel: &Panel,
    state: &CombState,
    split: &SplitView,
    placement: &Placement,
    demands: &[celliary_cell::Demand],
) -> Vec<CellCard> {
    let me = panel.me();
    let reports = panel.reports();
    let now = panel.now_ms();
    state
        .cells
        .values()
        .map(|c| {
            let own = me.as_ref().is_some_and(|(_, mc)| mc == &c.id);
            let reachable = split.reachable.contains(&c.id) || own;
            let (status, reasons, capacity, up, total) = if own {
                let unreachable: Vec<(CellId, Option<u64>)> = split
                    .unreachable
                    .iter()
                    .map(|u| (u.cell.clone(), u.since_ms))
                    .collect();
                let input = PlanInput {
                    state,
                    cell: &c.id,
                    reports: &reports,
                    demands,
                    placement,
                    unreachable: &unreachable,
                    now_ms: now,
                };
                let view = health(&input, &panel.policy);
                (
                    view.status,
                    view.reasons.iter().map(Reason::from).collect(),
                    view.capacity_percent,
                    view.servers_up,
                    view.servers_total,
                )
            } else {
                let total = state.cell_servers(&c.id).count() as u32;
                let (mut status, mut reasons) = status_from_alerts(state, &c.id);
                let silent = split.unreachable.iter().find(|u| u.cell == c.id);
                if let Some(u) = silent {
                    let long = u
                        .since_ms
                        .is_none_or(|t| now.saturating_sub(t) > panel.policy.outage_after_ms);
                    if long {
                        status = CellStatus::Outage;
                        reasons.insert(
                            0,
                            Reason {
                                kind: "silent".into(),
                                text: "the cell does not answer".into(),
                            },
                        );
                    } else {
                        status = status.max(CellStatus::Danger);
                        reasons.insert(
                            0,
                            Reason {
                                kind: "unreachable".into(),
                                text: "the cell is unreachable from here".into(),
                            },
                        );
                    }
                }
                let up = if silent.is_some() {
                    0
                } else {
                    state
                        .cell_servers(&c.id)
                        .filter(|s| s.state == ServerState::Active)
                        .count() as u32
                };
                let (cpu, mem) =
                    celliary_cell::placement::headroom(state, &c.id, placement, demands);
                let reserved = (cpu.max(mem) * 100.0).round().clamp(0.0, 100.0) as u8;
                (status, reasons, reserved, up, total)
            };
            let home = state.home_of(&c.id);
            CellCard {
                id: c.id.clone(),
                name: c.name.clone(),
                zone: c.zone.clone(),
                city: c.city.clone(),
                geo: c.geo,
                status,
                reasons,
                capacity_percent: capacity,
                servers_up: up,
                servers_total: total,
                sites: state.cell_sites(&c.id).cloned().collect(),
                guardians: c.guardians.clone(),
                quarantined: c.quarantined.clone(),
                served_by: (home != c.id).then_some(home),
                reachable,
                live: own,
            }
        })
        .collect()
}

pub fn sanitized(state: &CombState) -> CombState {
    let mut s = state.clone();
    for a in s.admins.values_mut() {
        *a = a.public_view();
    }
    s
}

pub fn monthly_costs(state: &CombState) -> Vec<Money> {
    let mut totals: BTreeMap<String, i64> = BTreeMap::new();
    for s in state
        .servers
        .values()
        .filter(|s| s.state != ServerState::Removed)
    {
        if let Some(p) = &s.price {
            *totals.entry(p.currency.clone()).or_default() += p.cents;
        }
    }
    for c in state.costs.values() {
        *totals.entry(c.monthly.currency.clone()).or_default() += c.monthly.cents;
    }
    totals
        .into_iter()
        .map(|(currency, cents)| Money { cents, currency })
        .collect()
}

pub fn faces(panel: &Panel) -> Vec<Line> {
    let Some((_, cell)) = panel.me() else {
        return Vec::new();
    };
    let mut sum: BTreeMap<CellId, (f64, u32)> = BTreeMap::new();
    for r in panel.reports().values() {
        for (c, v) in &r.cell_rtt_ms {
            let e = sum.entry(c.clone()).or_default();
            e.0 += v;
            e.1 += 1;
        }
    }
    sum.into_iter()
        .map(|(c, (t, n))| Line {
            from: cell.to_string(),
            to: c.to_string(),
            rtt_ms: t / n.max(1) as f64,
        })
        .collect()
}

pub fn overview(panel: &Panel) -> Overview {
    let now = panel.now_ms();
    let state = panel.journal.state();
    let split = panel.journal.split_view(now);
    let (demands, placement) = panel.placement(&state);
    let mut alerts: Vec<Alert> = state.active_alerts().map(alert_view).collect();
    alerts.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| b.raised.cmp(&a.raised))
    });
    Overview {
        now_ms: now,
        comb: state.comb.clone(),
        me: panel.me().map(|(server, cell)| Me { server, cell }),
        cells: cell_cards(panel, &state, &split, &placement, &demands),
        split,
        alerts,
        journal: JournalSummary {
            entries: panel.journal.len(),
            uncommitted: panel.journal.uncommitted_own().len(),
            parked: panel.journal.parked().len(),
            conflicts: state.conflicts.len(),
            rejected: state.rejected.len(),
            version: panel.journal.version(),
        },
        faces: faces(panel),
        servers: state
            .servers
            .values()
            .filter(|s| s.state != ServerState::Removed)
            .count(),
        levels: state.levels.len(),
        apps: state.apps.values().map(|m| m.len()).sum(),
        monthly_cost: monthly_costs(&state),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerRow {
    pub info: ServerInfo,
    pub report: Option<ServerReport>,
    pub assignments: Vec<Assignment>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CellDetail {
    pub card: CellCard,
    pub servers: Vec<ServerRow>,
    pub unplaced: Vec<celliary_cell::Unplaced>,
    pub health: Option<HealthView>,
    pub costs: Vec<CostItem>,
    pub guardian_of: Vec<CellId>,
    pub ports: Vec<PortRule>,
    #[serde(default)]
    pub alerts: Vec<Alert>,
}

pub async fn cell_detail(panel: &Panel, cell: &CellId) -> Option<CellDetail> {
    let now = panel.now_ms();
    let state = panel.journal.state();
    state.cells.get(cell)?;
    let split = panel.journal.split_view(now);
    let (demands, placement) = panel.placement(&state);
    let card = cell_cards(panel, &state, &split, &placement, &demands)
        .into_iter()
        .find(|c| &c.id == cell)?;
    let own = panel.me().is_some_and(|(_, c)| &c == cell);
    let reports = if own {
        Some(panel.reports())
    } else if let Some(remote) = &panel.remote {
        remote.reports_of(cell).await
    } else {
        None
    };
    let health = reports.as_ref().map(|r| {
        let obs = r
            .iter()
            .map(|(s, rep)| {
                (
                    s.clone(),
                    ServerObservation {
                        up: now.saturating_sub(rep.at_ms) <= panel.policy.dead_after_ms,
                        ..rep.observation.clone()
                    },
                )
            })
            .collect();
        evaluate(&state, cell, &obs)
    });
    let servers = state
        .cell_servers(cell)
        .map(|s| ServerRow {
            info: s.clone(),
            report: reports.as_ref().and_then(|r| r.get(&s.id).cloned()),
            assignments: placement.on_server(&s.id).cloned().collect(),
        })
        .collect();
    Some(CellDetail {
        card,
        servers,
        unplaced: placement
            .unplaced
            .iter()
            .filter(|u| &u.cell == cell)
            .cloned()
            .collect(),
        health,
        costs: state
            .costs
            .values()
            .filter(|c| matches!(&c.scope, CostScope::Cell(x) if x == cell))
            .cloned()
            .collect(),
        guardian_of: state
            .cells
            .values()
            .filter(|c| c.guardians.iter().any(|g| &g.cell == cell))
            .map(|c| c.id.clone())
            .collect(),
        ports: state
            .ports
            .values()
            .filter(|p| match &p.target {
                PortTarget::Cell { cell: c } | PortTarget::Role { cell: c, .. } => c == cell,
                PortTarget::Server { server } => {
                    state.servers.get(server).is_some_and(|s| &s.cell == cell)
                }
            })
            .cloned()
            .collect(),
        alerts: cell_alerts(&state, cell),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerDetail {
    pub row: ServerRow,
    pub site: Option<SiteInfo>,
    pub ports: Vec<PortRule>,
    pub alerts: Vec<Alert>,
}

pub async fn server_detail(panel: &Panel, server: &ServerId) -> Option<ServerDetail> {
    let state = panel.journal.state();
    let info = state.servers.get(server)?.clone();
    let (_, placement) = panel.placement(&state);
    let own = panel.me().is_some_and(|(_, c)| c == info.cell);
    let report = if own {
        panel.reports().get(server).cloned()
    } else if let Some(remote) = &panel.remote {
        remote
            .reports_of(&info.cell)
            .await
            .and_then(|r| r.get(server).cloned())
    } else {
        None
    };
    let key = format!("/server/{server}/");
    Some(ServerDetail {
        site: state.sites.get(&info.site).cloned(),
        ports: state
            .ports
            .values()
            .filter(|p| match &p.target {
                PortTarget::Server { server: s } => s == server,
                PortTarget::Cell { cell } => cell == &info.cell,
                PortTarget::Role { cell, role } => cell == &info.cell && info.has(*role),
            })
            .cloned()
            .collect(),
        alerts: state
            .active_alerts()
            .map(alert_view)
            .filter(|a| a.server.as_ref() == Some(server) || a.key.contains(&key))
            .collect(),
        row: ServerRow {
            assignments: placement.on_server(server).cloned().collect(),
            info,
            report,
        },
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CostLine {
    pub name: String,
    pub monthly: Money,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CostSummary {
    pub total: Vec<Money>,
    pub by_cell: BTreeMap<CellId, Vec<Money>>,
    pub by_level: BTreeMap<LevelId, Vec<Money>>,
    pub comb_items: Vec<CostLine>,
    pub servers_without_price: Vec<ServerId>,
}

fn add(map: &mut BTreeMap<String, i64>, m: &Money, share: f64) {
    *map.entry(m.currency.clone()).or_default() += (m.cents as f64 * share).round() as i64;
}

fn to_vec(map: BTreeMap<String, i64>) -> Vec<Money> {
    map.into_iter()
        .map(|(currency, cents)| Money { cents, currency })
        .collect()
}

pub fn costs(panel: &Panel) -> CostSummary {
    let state = panel.journal.state();
    let (_, placement) = panel.placement(&state);
    let mut by_cell: BTreeMap<CellId, BTreeMap<String, i64>> = BTreeMap::new();
    let mut by_level: BTreeMap<LevelId, BTreeMap<String, i64>> = BTreeMap::new();
    let mut missing = Vec::new();
    for s in state
        .servers
        .values()
        .filter(|s| s.state != ServerState::Removed)
    {
        let Some(price) = &s.price else {
            missing.push(s.id.clone());
            continue;
        };
        add(by_cell.entry(s.cell.clone()).or_default(), price, 1.0);
        let here: Vec<&Assignment> = placement.on_server(&s.id).collect();
        if !here.is_empty() {
            let share = 1.0 / here.len() as f64;
            for a in here {
                add(by_level.entry(a.level.clone()).or_default(), price, share);
            }
        }
    }
    let mut comb_items = Vec::new();
    for c in state.costs.values() {
        match &c.scope {
            CostScope::Cell(cell) => add(by_cell.entry(cell.clone()).or_default(), &c.monthly, 1.0),
            CostScope::Comb => comb_items.push(CostLine {
                name: c.name.clone(),
                monthly: c.monthly.clone(),
            }),
        }
    }
    CostSummary {
        total: monthly_costs(&state),
        by_cell: by_cell.into_iter().map(|(k, v)| (k, to_vec(v))).collect(),
        by_level: by_level.into_iter().map(|(k, v)| (k, to_vec(v))).collect(),
        comb_items,
        servers_without_price: missing,
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Latency {
    pub cells: Vec<Line>,
    #[serde(default)]
    pub directed: Vec<Line>,
    pub servers: Vec<Line>,
    #[serde(default)]
    pub missing: Vec<CellId>,
}

pub fn cell_pairs(
    by_cell: &BTreeMap<CellId, Vec<ServerReport>>,
    now_ms: u64,
    fresh_ms: u64,
) -> (Vec<Line>, Vec<Line>) {
    let mut sums: BTreeMap<(CellId, CellId), (f64, u32)> = BTreeMap::new();
    for (cell, reports) in by_cell {
        for r in reports
            .iter()
            .filter(|r| now_ms.saturating_sub(r.at_ms) <= fresh_ms)
        {
            for (to, rtt) in &r.cell_rtt_ms {
                if to == cell || !rtt.is_finite() || *rtt < 0.0 {
                    continue;
                }
                let e = sums.entry((cell.clone(), to.clone())).or_default();
                e.0 += rtt;
                e.1 += 1;
            }
        }
    }
    let directed: BTreeMap<(CellId, CellId), f64> = sums
        .into_iter()
        .map(|(k, (t, n))| (k, t / n.max(1) as f64))
        .collect();
    let mut pairs: BTreeMap<(CellId, CellId), Vec<f64>> = BTreeMap::new();
    for ((a, b), rtt) in &directed {
        let key = if a < b {
            (a.clone(), b.clone())
        } else {
            (b.clone(), a.clone())
        };
        pairs.entry(key).or_default().push(*rtt);
    }
    let cells = pairs
        .into_iter()
        .map(|((a, b), v)| Line {
            from: a.to_string(),
            to: b.to_string(),
            rtt_ms: v.iter().sum::<f64>() / v.len() as f64,
        })
        .collect();
    let directed = directed
        .into_iter()
        .map(|((a, b), rtt_ms)| Line {
            from: a.to_string(),
            to: b.to_string(),
            rtt_ms,
        })
        .collect();
    (cells, directed)
}

pub async fn reports_by_cell(
    panel: &Panel,
    only: Option<&CellId>,
) -> (BTreeMap<CellId, Vec<ServerReport>>, Vec<CellId>) {
    let now = panel.now_ms();
    let state = panel.journal.state();
    let split = panel.journal.split_view(now);
    let me = panel.me().map(|(_, c)| c);
    let local = panel.reports();
    let wanted: Vec<CellId> = state
        .cells
        .keys()
        .filter(|c| only.is_none_or(|o| o == *c))
        .cloned()
        .collect();
    let fetched = futures::future::join_all(wanted.iter().map(|c| {
        let split = &split;
        let me = &me;
        let local = &local;
        async move {
            if Some(c) == me.as_ref() {
                let mine: BTreeMap<ServerId, ServerReport> = local
                    .iter()
                    .filter(|(_, r)| &r.cell == c)
                    .map(|(k, r)| (k.clone(), r.clone()))
                    .collect();
                return (c.clone(), Some(mine));
            }
            let silent = split.unreachable.iter().any(|u| &u.cell == c);
            let reports = match (&panel.remote, silent) {
                (Some(remote), false) => remote.reports_of(c).await,
                _ => None,
            };
            (c.clone(), reports)
        }
    }))
    .await;
    let mut by_cell = BTreeMap::new();
    let mut missing = Vec::new();
    for (c, reports) in fetched {
        match reports {
            Some(r) => {
                by_cell.insert(c, r.into_values().collect());
            }
            None => missing.push(c),
        }
    }
    (by_cell, missing)
}

pub async fn latency(panel: &Panel) -> Latency {
    let now = panel.now_ms();
    let state = panel.journal.state();
    let split = panel.journal.split_view(now);
    let me = panel.me().map(|(_, c)| c);
    let local = panel.reports();
    let others: Vec<CellId> = state
        .cells
        .keys()
        .filter(|c| Some(*c) != me.as_ref())
        .cloned()
        .collect();
    let fetched = futures::future::join_all(others.iter().map(|c| {
        let split = &split;
        async move {
            let silent = split.unreachable.iter().any(|u| &u.cell == c);
            let reports = match (&panel.remote, silent) {
                (Some(remote), false) => remote.reports_of(c).await,
                _ => None,
            };
            (c.clone(), reports)
        }
    }))
    .await;
    let mut by_cell: BTreeMap<CellId, Vec<ServerReport>> = BTreeMap::new();
    if let Some(m) = &me {
        by_cell.insert(
            m.clone(),
            local.values().filter(|r| &r.cell == m).cloned().collect(),
        );
    }
    let mut missing = Vec::new();
    for (c, reports) in fetched {
        match reports {
            Some(r) => {
                by_cell.insert(c, r.into_values().collect());
            }
            None => missing.push(c),
        }
    }
    let (cells, directed) = cell_pairs(&by_cell, now, panel.policy.dead_after_ms);
    let mut servers = Vec::new();
    for r in local.values() {
        for (to, rtt) in &r.rtt_ms {
            servers.push(Line {
                from: r.server.to_string(),
                to: to.to_string(),
                rtt_ms: *rtt,
            });
        }
    }
    Latency {
        cells,
        directed,
        servers,
        missing,
    }
}

fn server_of_key(key: &str) -> Option<ServerId> {
    let (_, rest) = key.split_once("/server/")?;
    ServerId::new(rest.split('/').next()?).ok()
}

pub fn alert_view(a: &Alert) -> Alert {
    let mut a = a.clone();
    if a.server.is_none() {
        a.server = server_of_key(&a.key);
    }
    a
}

pub fn cell_alerts(state: &CombState, cell: &CellId) -> Vec<Alert> {
    let prefix = format!("{cell}/");
    let mut out: Vec<Alert> = state
        .active_alerts()
        .map(alert_view)
        .filter(|a| {
            a.cell.as_ref() == Some(cell)
                || a.key.starts_with(&prefix)
                || a.server
                    .as_ref()
                    .and_then(|s| state.servers.get(s))
                    .is_some_and(|s| &s.cell == cell)
        })
        .collect();
    out.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| b.raised.cmp(&a.raised))
    });
    out
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseStepView {
    pub at: Hlc,
    pub state: ReleaseState,
    pub text: String,
    pub took_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseView {
    pub id: ObjectId,
    pub level: LevelId,
    pub app: AppId,
    pub version: String,
    pub from_version: Option<String>,
    pub state: ReleaseState,
    pub started: Hlc,
    pub updated: Hlc,
    pub active: bool,
    pub elapsed_ms: u64,
    pub steps: Vec<ReleaseStepView>,
}

pub fn release_text(s: &ReleaseState) -> String {
    match s {
        ReleaseState::Planned => "planned".into(),
        ReleaseState::Canary { server } => format!("canary on {server}"),
        ReleaseState::Cell { cell, done, total } => {
            format!("cell {cell}: {done} of {total} copies")
        }
        ReleaseState::Wave { wave, of } => format!("wave {wave} of {of}"),
        ReleaseState::Done => "done".into(),
        ReleaseState::RolledBack { reason } => format!("rolled back: {reason}"),
    }
}

pub fn release_view(r: &Release, now_ms: u64) -> ReleaseView {
    let active = !matches!(
        r.state,
        ReleaseState::Done | ReleaseState::RolledBack { .. }
    );
    let mut history = r.history.clone();
    if history.is_empty() {
        history.push(ReleaseStep {
            at: r.started,
            state: r.state.clone(),
        });
    }
    let steps = history
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let next = history.get(i + 1).map(|n| n.at.wall_ms);
            let took_ms = match next {
                Some(n) => Some(n.saturating_sub(s.at.wall_ms)),
                None if active => Some(now_ms.saturating_sub(s.at.wall_ms)),
                None => None,
            };
            ReleaseStepView {
                at: s.at,
                state: s.state.clone(),
                text: release_text(&s.state),
                took_ms,
            }
        })
        .collect();
    let end = if active { now_ms } else { r.updated.wall_ms };
    ReleaseView {
        id: r.id.clone(),
        level: r.level.clone(),
        app: r.app.clone(),
        version: r.version.clone(),
        from_version: r.from_version.clone(),
        state: r.state.clone(),
        started: r.started,
        updated: r.updated,
        active,
        elapsed_ms: end.saturating_sub(r.started.wall_ms),
        steps,
    }
}

pub fn releases(
    panel: &Panel,
    level: Option<&str>,
    app: Option<&str>,
    active_only: bool,
    limit: usize,
) -> Vec<ReleaseView> {
    let now = panel.now_ms();
    let mut out: Vec<ReleaseView> = panel.journal.with_state(|s| {
        s.releases
            .values()
            .filter(|r| level.is_none_or(|l| r.level.as_str() == l))
            .filter(|r| app.is_none_or(|a| r.app.as_str() == a))
            .map(|r| release_view(r, now))
            .filter(|v| !active_only || v.active)
            .collect()
    });
    out.sort_by_key(|r| std::cmp::Reverse(r.started));
    out.truncate(limit);
    out
}

pub const CHANGE_LIMIT: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub version: u64,
    pub now_ms: u64,
    pub entries: usize,
    pub kinds: Vec<String>,
    pub keys: Vec<String>,
    pub cells: Vec<CellId>,
    pub servers: Vec<ServerId>,
    pub full: bool,
}

pub fn changes(
    journal: &celliary_journal::Journal,
    before: &celliary_core::entry::VersionVector,
    after: &celliary_core::entry::VersionVector,
) -> Change {
    let mut kinds = std::collections::BTreeSet::new();
    let mut keys = std::collections::BTreeSet::new();
    let mut cells = std::collections::BTreeSet::new();
    let mut servers = std::collections::BTreeSet::new();
    let mut entries = 0usize;
    let mut full = false;
    'outer: for (origin, hi) in after {
        let lo = before.get(origin).copied().unwrap_or(0);
        for seq in lo.saturating_add(1)..=*hi {
            if entries >= CHANGE_LIMIT {
                full = true;
                break 'outer;
            }
            let Some(e) = journal.get(&EntryId {
                origin: origin.clone(),
                seq,
            }) else {
                continue;
            };
            entries += 1;
            kinds.insert(e.action.kind().to_string());
            keys.extend(e.action.keys());
            cells.extend(e.action.cell().cloned());
            servers.extend(e.action.server().cloned());
        }
    }
    Change {
        version: 0,
        now_ms: 0,
        entries,
        kinds: kinds.into_iter().collect(),
        keys: keys.into_iter().collect(),
        cells: cells.into_iter().collect(),
        servers: servers.into_iter().collect(),
        full: full || entries == 0,
    }
}
