use crate::id::*;
use crate::model::*;
use crate::state::CombState;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellStatus {
    Healthy,
    Danger,
    Outage,
}

impl CellStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CellStatus::Healthy => "healthy",
            CellStatus::Danger => "danger",
            CellStatus::Outage => "outage",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StatusReason {
    NoVoterQuorum { live_sites: u32 },
    NoEntry,
    NoWorker,
    SiteDown { site: SiteId },
    ServerDown { server: ServerId },
    ServerQuarantined { server: ServerId, reason: String },
    ClockDrift { server: ServerId, offset_ms: i64 },
    DiskFull { server: ServerId, percent: u8 },
    CapacityHigh { percent: u8 },
    SparesShort { site: SiteId, have: u32, want: u32 },
    CellQuarantined { reason: String },
    GuardianMissing,
    Alert { key: String, severity: Severity },
    ServedByGuardian { guardian: CellId },
}

impl StatusReason {
    pub fn text(&self) -> String {
        match self {
            StatusReason::NoVoterQuorum { live_sites } => {
                format!("voters are reachable on {live_sites} site(s), two are needed")
            }
            StatusReason::NoEntry => "no entry server is up".into(),
            StatusReason::NoWorker => "no worker server is up".into(),
            StatusReason::SiteDown { site } => format!("site {site} is down"),
            StatusReason::ServerDown { server } => format!("server {server} is down"),
            StatusReason::ServerQuarantined { server, reason } => {
                format!("server {server} is quarantined: {reason}")
            }
            StatusReason::ClockDrift { server, offset_ms } => {
                format!("server {server} clock is off by {offset_ms} ms")
            }
            StatusReason::DiskFull { server, percent } => {
                format!("server {server} disk is {percent}% full")
            }
            StatusReason::CapacityHigh { percent } => format!("cell capacity is {percent}% used"),
            StatusReason::SparesShort { site, have, want } => {
                format!("site {site} has {have} spare(s), the rule asks for {want}")
            }
            StatusReason::CellQuarantined { reason } => format!("cell is quarantined: {reason}"),
            StatusReason::GuardianMissing => "cell has no guardian".into(),
            StatusReason::Alert { key, severity } => format!("{severity:?} alert {key}"),
            StatusReason::ServedByGuardian { guardian } => {
                format!("users are served by guardian {guardian}")
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerObservation {
    pub up: bool,
    pub clock_offset_ms: i64,
    pub cpu_percent: u8,
    pub memory_percent: u8,
    pub disk_percent: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HealthView {
    pub cell: CellId,
    pub status: CellStatus,
    pub reasons: Vec<StatusReason>,
    pub capacity_percent: u8,
    pub servers_up: u32,
    pub servers_total: u32,
}

pub const CLOCK_DANGER_MS: i64 = 250;
pub const DISK_DANGER_PERCENT: u8 = 85;
pub const CAPACITY_DANGER_PERCENT: u8 = 80;

pub fn evaluate(
    state: &CombState,
    cell: &CellId,
    observations: &BTreeMap<ServerId, ServerObservation>,
) -> HealthView {
    let mut outage = Vec::new();
    let mut danger = Vec::new();
    let info = state.cells.get(cell);
    let servers: Vec<&ServerInfo> = state.cell_servers(cell).collect();
    let up = |s: &ServerInfo| {
        matches!(s.state, ServerState::Active)
            && observations.get(&s.id).map(|o| o.up).unwrap_or(false)
    };

    let mut voter_sites: BTreeSet<&SiteId> = BTreeSet::new();
    let mut all_voter_sites: BTreeSet<&SiteId> = BTreeSet::new();
    for s in &servers {
        if s.has(Role::Voter) {
            all_voter_sites.insert(&s.site);
            if up(s) {
                voter_sites.insert(&s.site);
            }
        }
    }
    let need_sites = if all_voter_sites.len() >= 3 {
        2
    } else {
        all_voter_sites.len().clamp(1, 2)
    };
    if voter_sites.len() < need_sites {
        outage.push(StatusReason::NoVoterQuorum {
            live_sites: voter_sites.len() as u32,
        });
    }
    if servers.iter().any(|s| s.has(Role::Entry))
        && !servers.iter().any(|s| s.has(Role::Entry) && up(s))
    {
        outage.push(StatusReason::NoEntry);
    }
    if servers.iter().any(|s| s.has(Role::Worker))
        && !servers.iter().any(|s| s.has(Role::Worker) && up(s))
    {
        outage.push(StatusReason::NoWorker);
    }

    for site in state.cell_sites(cell) {
        let on_site: Vec<&&ServerInfo> = servers.iter().filter(|s| s.site == site.id).collect();
        if !on_site.is_empty() && !on_site.iter().any(|s| up(s)) {
            danger.push(StatusReason::SiteDown {
                site: site.id.clone(),
            });
        }
        if let Some(c) = info
            && c.spare_rule > 0
        {
            let have = on_site
                .iter()
                .filter(|s| s.has(Role::Spare) && up(s))
                .count() as u32;
            if have < c.spare_rule {
                danger.push(StatusReason::SparesShort {
                    site: site.id.clone(),
                    have,
                    want: c.spare_rule,
                });
            }
        }
    }

    let site_down: BTreeSet<SiteId> = danger
        .iter()
        .filter_map(|r| match r {
            StatusReason::SiteDown { site } => Some(site.clone()),
            _ => None,
        })
        .collect();

    let mut used = 0u64;
    let mut total = 0u64;
    for s in &servers {
        match &s.state {
            ServerState::Quarantined { reason, .. } => {
                danger.push(StatusReason::ServerQuarantined {
                    server: s.id.clone(),
                    reason: reason.clone(),
                })
            }
            ServerState::Dead { .. } => {
                if !site_down.contains(&s.site) {
                    danger.push(StatusReason::ServerDown {
                        server: s.id.clone(),
                    })
                }
            }
            ServerState::Active => {
                let o = observations.get(&s.id);
                match o {
                    Some(o) if o.up => {
                        if o.clock_offset_ms.abs() > CLOCK_DANGER_MS {
                            danger.push(StatusReason::ClockDrift {
                                server: s.id.clone(),
                                offset_ms: o.clock_offset_ms,
                            });
                        }
                        if o.disk_percent >= DISK_DANGER_PERCENT {
                            danger.push(StatusReason::DiskFull {
                                server: s.id.clone(),
                                percent: o.disk_percent,
                            });
                        }
                        if !s.has(Role::Spare) {
                            used += o.cpu_percent.max(o.memory_percent) as u64;
                            total += 100;
                        }
                    }
                    _ => {
                        if !site_down.contains(&s.site) {
                            danger.push(StatusReason::ServerDown {
                                server: s.id.clone(),
                            })
                        }
                    }
                }
            }
            ServerState::Removed => {}
        }
    }
    let capacity_percent = (used * 100)
        .checked_div(total)
        .map_or(0, |p| p.min(100) as u8);
    if capacity_percent >= CAPACITY_DANGER_PERCENT {
        danger.push(StatusReason::CapacityHigh {
            percent: capacity_percent,
        });
    }
    if let Some(c) = info {
        if let Some(reason) = &c.quarantined {
            danger.push(StatusReason::CellQuarantined {
                reason: reason.clone(),
            });
        }
        if c.guardians.is_empty() && state.cells.len() > 1 {
            danger.push(StatusReason::GuardianMissing);
        }
    }
    for a in state.active_alerts() {
        if a.cell.as_ref() == Some(cell) && a.severity >= Severity::Warning {
            danger.push(StatusReason::Alert {
                key: a.key.clone(),
                severity: a.severity,
            });
        }
    }
    let home = state.home_of(cell);
    if &home != cell {
        danger.push(StatusReason::ServedByGuardian { guardian: home });
    }

    let servers_up = servers.iter().filter(|s| up(s)).count() as u32;
    let servers_total = servers.len() as u32;
    let (status, mut reasons) = if !outage.is_empty() {
        (CellStatus::Outage, outage)
    } else if !danger.is_empty() {
        (CellStatus::Danger, Vec::new())
    } else {
        (CellStatus::Healthy, Vec::new())
    };
    reasons.extend(danger);
    HealthView {
        cell: cell.clone(),
        status,
        reasons,
        capacity_percent,
        servers_up,
        servers_total,
    }
}
