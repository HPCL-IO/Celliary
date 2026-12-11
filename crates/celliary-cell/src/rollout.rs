use crate::placement::Placement;
use celliary_core::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReleasePolicy {
    pub canary_ms: u64,
    pub step_ms: u64,
    pub wave_ms: u64,
    pub wave_size: usize,
    pub error_budget: f32,
    pub ready_timeout_ms: u64,
}

impl Default for ReleasePolicy {
    fn default() -> Self {
        Self {
            canary_ms: 10 * 60_000,
            step_ms: 30_000,
            wave_ms: 5 * 60_000,
            wave_size: 2,
            error_budget: 0.01,
            ready_timeout_ms: 5 * 60_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstanceHealth {
    pub healthy: bool,
    pub error_rate: f32,
}

impl InstanceHealth {
    pub fn bad(&self, budget: f32) -> bool {
        !self.healthy || self.error_rate > budget
    }
}

pub fn latest_release<'a>(
    state: &'a CombState,
    level: &LevelId,
    app: &AppId,
) -> Option<&'a Release> {
    state
        .releases
        .values()
        .filter(|r| &r.level == level && &r.app == app)
        .max_by(|a, b| a.started.cmp(&b.started).then_with(|| a.id.cmp(&b.id)))
}

pub fn wave_of(cell: &CellId, cells: &[CellId], wave_size: usize) -> Option<u32> {
    let i = cells.iter().position(|c| c == cell)?;
    if i == 0 {
        Some(0)
    } else {
        Some(1 + ((i - 1) / wave_size.max(1)) as u32)
    }
}

pub fn waves(cells: &[CellId], wave_size: usize) -> u32 {
    if cells.len() <= 1 {
        0
    } else {
        (cells.len() - 1).div_ceil(wave_size.max(1)) as u32
    }
}

pub fn runs_new(
    release: &Release,
    cell: &CellId,
    server: &ServerId,
    cells: &[CellId],
    placement: &Placement,
    policy: &ReleasePolicy,
) -> bool {
    match &release.state {
        ReleaseState::Planned | ReleaseState::RolledBack { .. } => false,
        ReleaseState::Canary { server: s } => s == server,
        ReleaseState::Cell { cell: c, done, .. } => {
            c == cell
                && placement
                    .app_servers(&release.level, &release.app, c)
                    .iter()
                    .position(|s| s == server)
                    .is_some_and(|i| (i as u32) < *done)
        }
        ReleaseState::Wave { wave, .. } => {
            wave_of(cell, cells, policy.wave_size).is_some_and(|w| w <= *wave)
        }
        ReleaseState::Done => true,
    }
}

pub fn version_for(
    state: &CombState,
    level: &LevelId,
    app: &AppId,
    (cell, server): (&CellId, &ServerId),
    cells: &[CellId],
    placement: &Placement,
    policy: &ReleasePolicy,
) -> Option<(String, String)> {
    let info = state.apps.get(level)?.get(app)?;
    let current = (info.version.clone(), info.manifest.clone());
    let previous = match (&info.previous_version, &info.previous_manifest) {
        (Some(v), Some(m)) => Some((v.clone(), m.clone())),
        _ => None,
    };
    match latest_release(state, level, app) {
        Some(r) if r.version == info.version => {
            if runs_new(r, cell, server, cells, placement, policy) {
                Some(current)
            } else {
                Some(previous.unwrap_or(current))
            }
        }
        _ => Some(current),
    }
}

pub fn advance(
    release: &Release,
    now_ms: u64,
    cells: &[CellId],
    own_cell: &CellId,
    placement: &Placement,
    health: &dyn Fn(&ServerId) -> Option<InstanceHealth>,
    policy: &ReleasePolicy,
) -> Option<ReleaseState> {
    let since = now_ms.saturating_sub(release.updated.wall_ms);
    let rollback = |reason: String| Some(ReleaseState::RolledBack { reason });
    let check = |servers: &[ServerId], own: bool| -> Result<(), String> {
        for s in servers {
            match health(s) {
                Some(h) if h.bad(policy.error_budget) => {
                    return Err(if h.healthy {
                        format!(
                            "error rate {:.1}% on {s} is above the budget",
                            h.error_rate * 100.0
                        )
                    } else {
                        format!("{s} failed its health check")
                    });
                }
                None if own && since > policy.ready_timeout_ms => {
                    return Err(format!("{s} did not report the new version in time"));
                }
                _ => {}
            }
        }
        Ok(())
    };
    let home = cells.first()?;
    let home_servers = placement.app_servers(&release.level, &release.app, home);
    match &release.state {
        ReleaseState::Planned => {
            if home != own_cell {
                return None;
            }
            match home_servers.first() {
                Some(s) => Some(ReleaseState::Canary { server: s.clone() }),
                None => Some(ReleaseState::Done),
            }
        }
        ReleaseState::Canary { server } => {
            if home != own_cell {
                return None;
            }
            if let Err(e) = check(std::slice::from_ref(server), true) {
                return rollback(e);
            }
            let ready = health(server).is_some_and(|h| !h.bad(policy.error_budget));
            if !ready || since < policy.canary_ms {
                return None;
            }
            Some(after_cell(
                home,
                1,
                home_servers.len() as u32,
                cells,
                policy,
            ))
        }
        ReleaseState::Cell { cell, done, total } => {
            if cell != own_cell {
                return None;
            }
            let switched: Vec<ServerId> =
                home_servers.iter().take(*done as usize).cloned().collect();
            if let Err(e) = check(&switched, true) {
                return rollback(e);
            }
            let all_ready = switched
                .iter()
                .all(|s| health(s).is_some_and(|h| !h.bad(policy.error_budget)));
            if !all_ready || since < policy.step_ms {
                return None;
            }
            Some(after_cell(cell, *done, *total, cells, policy))
        }
        ReleaseState::Wave { wave, of } => {
            let mine = wave_of(own_cell, cells, policy.wave_size);
            if mine.is_some_and(|w| w >= 1 && w <= *wave) {
                let servers = placement.app_servers(&release.level, &release.app, own_cell);
                if let Err(e) = check(&servers, true) {
                    return rollback(format!("{own_cell}: {e}"));
                }
            }
            if home != own_cell || since < policy.wave_ms {
                return None;
            }
            if wave < of {
                Some(ReleaseState::Wave {
                    wave: wave + 1,
                    of: *of,
                })
            } else {
                Some(ReleaseState::Done)
            }
        }
        ReleaseState::Done | ReleaseState::RolledBack { .. } => None,
    }
}

fn after_cell(
    cell: &CellId,
    done: u32,
    total: u32,
    cells: &[CellId],
    policy: &ReleasePolicy,
) -> ReleaseState {
    if done < total {
        ReleaseState::Cell {
            cell: cell.clone(),
            done: done + 1,
            total,
        }
    } else {
        match waves(cells, policy.wave_size) {
            0 => ReleaseState::Done,
            of => ReleaseState::Wave { wave: 1, of },
        }
    }
}
