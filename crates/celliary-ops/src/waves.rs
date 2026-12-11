use crate::config::UpgradeConfig;
use celliary_cell::rollout::{wave_of, waves};
use celliary_core::crypto::verify_b64;
use celliary_core::*;
use std::collections::{BTreeMap, BTreeSet};

pub const AGENT_SERVICE: &str = "celliary";
pub const AGENT_KIND: &str = "agent";
pub const FRESH_MS: u64 = 60_000;

pub fn same_version(a: &str, b: &str) -> bool {
    a.trim().trim_start_matches('v') == b.trim().trim_start_matches('v')
}

pub fn terminal(u: &Upgrade) -> bool {
    u.history.iter().any(|s| {
        matches!(
            s.state,
            ReleaseState::Done | ReleaseState::RolledBack { .. }
        )
    })
}

pub fn latest(state: &CombState) -> Option<&Upgrade> {
    state
        .upgrades
        .values()
        .max_by(|a, b| a.started.cmp(&b.started).then_with(|| a.id.cmp(&b.id)))
}

pub fn active(state: &CombState) -> Option<&Upgrade> {
    latest(state).filter(|u| !terminal(u))
}

pub fn cells_order(state: &CombState) -> Vec<CellId> {
    state
        .cells
        .values()
        .filter(|c| c.quarantined.is_none())
        .filter(|c| {
            state
                .cell_servers(&c.id)
                .any(|s| s.state == ServerState::Active)
        })
        .map(|c| c.id.clone())
        .collect()
}

pub fn split_signatures(signature: &str) -> Vec<&str> {
    signature
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn verify_upgrade(
    comb: &CombInfo,
    version: &str,
    artifacts: &[Artifact],
    signature: &str,
) -> Result<(), String> {
    let msg = upgrade_message(version, artifacts);
    let sigs = split_signatures(signature);
    match &comb.root_threshold {
        None => {
            if sigs
                .iter()
                .any(|s| verify_b64(&comb.root_public, &msg, s).is_ok())
            {
                Ok(())
            } else {
                Err("the root signature does not match the comb's root key".into())
            }
        }
        Some(t) => {
            let signers: BTreeSet<&String> = t
                .keys
                .iter()
                .filter(|k| sigs.iter().any(|s| verify_b64(k, &msg, s).is_ok()))
                .collect();
            if signers.len() >= t.k as usize {
                Ok(())
            } else {
                Err(format!(
                    "{} of {} root signatures are needed, {} match",
                    t.k,
                    t.keys.len(),
                    signers.len()
                ))
            }
        }
    }
}

pub fn check_signature(state: &CombState, u: &Upgrade) -> Result<(), String> {
    let comb = state.comb.as_ref().ok_or("the comb is not initialised")?;
    if u.artifacts.is_empty() {
        return Err("the upgrade lists no artifacts".into());
    }
    verify_upgrade(comb, &u.version, &u.artifacts, &u.signature)
}

pub fn agent_service(r: &ServerReport) -> Option<&ServiceReport> {
    r.services
        .iter()
        .find(|s| s.name == AGENT_SERVICE && s.kind == AGENT_KIND)
}

pub fn version_of(r: &ServerReport) -> &str {
    agent_service(r)
        .map(|s| s.role.as_str())
        .unwrap_or(r.version.as_str())
}

pub fn agent_healthy(r: &ServerReport) -> bool {
    r.observation.up && agent_service(r).is_none_or(|s| s.healthy)
}

pub fn targets(state: &CombState, cell: &CellId, me: &ServerId) -> Vec<ServerId> {
    let mut list: Vec<&ServerInfo> = state
        .cell_servers(cell)
        .filter(|s| s.state == ServerState::Active)
        .collect();
    list.sort_by_key(|s| (s.has(Role::Voter), &s.id == me, s.id.clone()));
    list.into_iter().map(|s| s.id.clone()).collect()
}

pub fn current_wave(u: &Upgrade) -> u32 {
    u.history
        .iter()
        .filter_map(|s| match s.state {
            ReleaseState::Wave { wave, .. } => Some(wave),
            _ => None,
        })
        .max()
        .unwrap_or(0)
}

pub fn cell_started(state: &CombState, u: &Upgrade, cell: &CellId) -> bool {
    u.history.iter().any(|s| match &s.state {
        ReleaseState::Cell { cell: c, .. } => c == cell,
        ReleaseState::Canary { server } => {
            state.servers.get(server).is_some_and(|i| &i.cell == cell)
        }
        _ => false,
    })
}

pub fn cell_step_at(u: &Upgrade, cell: &CellId, at_least: u32) -> Option<u64> {
    u.history.iter().find_map(|s| match &s.state {
        ReleaseState::Cell { cell: c, done, .. } if c == cell && *done >= at_least => {
            Some(s.at.wall_ms)
        }
        _ => None,
    })
}

pub fn cell_done_at(u: &Upgrade, cell: &CellId) -> Option<u64> {
    u.history.iter().find_map(|s| match &s.state {
        ReleaseState::Cell {
            cell: c,
            done,
            total,
        } if c == cell && done >= total => Some(s.at.wall_ms),
        _ => None,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CellMemory {
    pub upgrade: Option<ObjectId>,
    pub in_flight: Option<(ServerId, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Progress(ReleaseState),
    Install(ServerId),
    Rollback(ServerId, String),
}

pub struct Input<'a> {
    pub state: &'a CombState,
    pub cell: &'a CellId,
    pub me: &'a ServerId,
    pub reports: &'a BTreeMap<ServerId, ServerReport>,
    pub now_ms: u64,
    pub cfg: &'a UpgradeConfig,
}

impl Input<'_> {
    fn fresh(&self, s: &ServerId) -> Option<&ServerReport> {
        self.reports
            .get(s)
            .filter(|r| self.now_ms.saturating_sub(r.at_ms) <= FRESH_MS)
    }

    fn at_target(&self, s: &ServerId, version: &str) -> bool {
        self.fresh(s)
            .is_some_and(|r| same_version(version_of(r), version) && agent_healthy(r))
    }

    fn install_failed(&self, s: &ServerId, version: &str) -> Option<String> {
        let r = self.fresh(s)?;
        let svc = agent_service(r)?;
        svc.detail
            .starts_with(&format!("install of {version} failed"))
            .then(|| svc.detail.clone())
    }
}

pub fn steps(i: &Input, mem: &mut CellMemory) -> (Option<ObjectId>, Vec<Step>) {
    let mut out = Vec::new();
    let Some(u) = active(i.state) else {
        *mem = CellMemory::default();
        return (None, out);
    };
    if mem.upgrade.as_ref() != Some(&u.id) {
        *mem = CellMemory {
            upgrade: Some(u.id.clone()),
            in_flight: None,
        };
    }
    let cells = cells_order(i.state);
    let Some(driver) = cells.first() else {
        return (Some(u.id.clone()), out);
    };
    if !cells.contains(i.cell) {
        return (Some(u.id.clone()), out);
    }
    let size = i.cfg.wave_size.max(1);
    let is_driver = driver == i.cell;
    if is_driver && let Err(e) = check_signature(i.state, u) {
        out.push(Step::Progress(ReleaseState::RolledBack {
            reason: format!("the upgrade to {} is refused: {e}", u.version),
        }));
        return (Some(u.id.clone()), out);
    }
    let wave = wave_of(i.cell, &cells, size).unwrap_or(0);
    let current = current_wave(u);
    if (wave == 0 || current >= wave) && cell_done_at(u, i.cell).is_none() {
        cell_steps(i, u, is_driver, mem, &mut out);
    }
    let stopped = out
        .iter()
        .any(|s| matches!(s, Step::Progress(ReleaseState::RolledBack { .. })));
    if is_driver && !stopped {
        let of = waves(&cells, size);
        let members: Vec<&CellId> = cells
            .iter()
            .filter(|c| wave_of(c, &cells, size) == Some(current))
            .collect();
        let done: Vec<Option<u64>> = members.iter().map(|c| cell_done_at(u, c)).collect();
        if !members.is_empty() && done.iter().all(Option::is_some) {
            let last = done.iter().flatten().max().copied().unwrap_or(0);
            if current >= of {
                out.push(Step::Progress(ReleaseState::Done));
            } else if i.now_ms.saturating_sub(last) >= i.cfg.wave_ms {
                out.push(Step::Progress(ReleaseState::Wave {
                    wave: current + 1,
                    of,
                }));
            }
        }
    }
    (Some(u.id.clone()), out)
}

fn cell_steps(i: &Input, u: &Upgrade, is_driver: bool, mem: &mut CellMemory, out: &mut Vec<Step>) {
    let cell = i.cell.clone();
    let list = targets(i.state, i.cell, i.me);
    let total = list.len() as u32;
    let done = list.iter().filter(|s| i.at_target(s, &u.version)).count() as u32;
    let progress = |done: u32| {
        Step::Progress(ReleaseState::Cell {
            cell: cell.clone(),
            done,
            total,
        })
    };
    if done >= total {
        mem.in_flight = None;
        out.push(progress(total));
        return;
    }
    let pending: Vec<&ServerId> = list
        .iter()
        .filter(|s| !i.at_target(s, &u.version))
        .collect();
    if !cell_started(i.state, u, i.cell) {
        out.push(if is_driver {
            Step::Progress(ReleaseState::Canary {
                server: pending[0].clone(),
            })
        } else {
            progress(done)
        });
    }
    if let Some((s, since)) = mem.in_flight.clone() {
        if !list.contains(&s) {
            mem.in_flight = None;
        } else if i.at_target(&s, &u.version) {
            mem.in_flight = None;
            out.push(progress(done));
            return;
        } else if let Some(detail) = i.install_failed(&s, &u.version) {
            mem.in_flight = None;
            out.push(Step::Progress(ReleaseState::RolledBack {
                reason: format!("{s}: {detail}"),
            }));
            return;
        } else if i.now_ms.saturating_sub(since) > i.cfg.step_timeout_ms {
            mem.in_flight = None;
            let reason = format!(
                "{s}: did not come back healthy with {} within {} min",
                u.version,
                i.cfg.step_timeout_ms / 60_000
            );
            out.push(Step::Progress(ReleaseState::RolledBack {
                reason: reason.clone(),
            }));
            out.push(Step::Rollback(s, reason));
            return;
        } else {
            out.push(Step::Install(s));
            return;
        }
    }
    if is_driver && done >= 1 {
        match cell_step_at(u, i.cell, 1) {
            Some(t) if i.now_ms.saturating_sub(t) < i.cfg.canary_ms => return,
            Some(_) => {}
            None => {
                out.push(progress(done));
                return;
            }
        }
    }
    let next = pending[0].clone();
    mem.in_flight = Some((next.clone(), i.now_ms));
    out.push(Step::Install(next));
}
