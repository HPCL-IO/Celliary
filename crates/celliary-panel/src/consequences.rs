use crate::ctx::Panel;
use celliary_cell::plan::app_cells;
use celliary_cell::rollout::{ReleasePolicy, waves};
use celliary_cell::{Placement, place};
use celliary_core::action::Draft;
use celliary_core::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Preview {
    pub allowed: bool,
    pub error: Option<String>,
    pub needs_root: bool,
    pub needs_split_confirmation: bool,
    pub unreachable: Vec<CellId>,
    pub consequences: Vec<String>,
    pub undo: Option<Action>,
}

fn simulate(state: &CombState, action: &Action) -> Option<CombState> {
    let mut s = state.clone();
    match action {
        Action::ServerQuarantine { server, reason } => {
            s.servers.get_mut(server)?.state = ServerState::Quarantined {
                reason: reason.clone(),
                since: s.last,
            };
        }
        Action::ServerDead { server } => {
            s.servers.get_mut(server)?.state = ServerState::Dead { since: s.last }
        }
        Action::ServerRemove { server } => s.servers.get_mut(server)?.state = ServerState::Removed,
        Action::ServerRelease { server } => s.servers.get_mut(server)?.state = ServerState::Active,
        Action::ServerSetRoles { server, roles } => {
            s.servers.get_mut(server)?.roles = roles.clone()
        }
        Action::ScaleSet {
            level,
            app,
            component,
            cell,
            replicas,
        } => {
            s.scales
                .insert(scale_key(level, app, component, cell), *replicas);
        }
        Action::LevelRemove { level } => {
            s.levels.remove(level);
            s.apps.remove(level);
        }
        Action::AppRemove { level, app } => {
            s.apps.get_mut(level)?.remove(app);
        }
        _ => return None,
    }
    Some(s)
}

fn group(p: &Placement) -> BTreeMap<String, BTreeSet<ServerId>> {
    let mut out: BTreeMap<String, BTreeSet<ServerId>> = BTreeMap::new();
    for a in &p.assignments {
        out.entry(format!(
            "{}/{}/{} in {}",
            a.level, a.app, a.component, a.cell
        ))
        .or_default()
        .insert(a.server.clone());
    }
    out
}

fn placement_diff(before: &Placement, after: &Placement) -> Vec<String> {
    let (b, a) = (group(before), group(after));
    let keys: BTreeSet<&String> = b.keys().chain(a.keys()).collect();
    let empty = BTreeSet::new();
    let mut out = Vec::new();
    for k in keys {
        let (old, new) = (b.get(k).unwrap_or(&empty), a.get(k).unwrap_or(&empty));
        let gone: Vec<String> = old.difference(new).map(|s| s.to_string()).collect();
        let came: Vec<String> = new.difference(old).map(|s| s.to_string()).collect();
        match (gone.is_empty(), came.is_empty()) {
            (true, true) => {}
            (false, false) => out.push(format!(
                "{k}: moves from {} to {}",
                gone.join(", "),
                came.join(", ")
            )),
            (false, true) => out.push(format!("{k}: stops on {}", gone.join(", "))),
            (true, false) => out.push(format!("{k}: starts on {}", came.join(", "))),
        }
    }
    let lost = after.unplaced.iter().map(|u| u.missing).sum::<u32>();
    let lost_before = before.unplaced.iter().map(|u| u.missing).sum::<u32>();
    if lost > lost_before {
        out.push(format!(
            "{} cop(ies) will not fit anywhere and stay unplaced",
            lost - lost_before
        ));
    }
    out
}

fn describe(panel: &Panel, state: &CombState, action: &Action, now: u64) -> Vec<String> {
    let mut out = Vec::new();
    let (demands, placement) = panel.placement(state);
    if let Some(after) = simulate(state, action) {
        let moved = placement_diff(&placement, &place(&after, &demands));
        if moved.is_empty() {
            out.push("No component copies move.".into());
        } else {
            out.extend(moved);
        }
    }
    match action {
        Action::ServerRemove { server } => out.push(format!("{server} is drained first, then leaves the comb; its journal entries stay.")),
        Action::ServerQuarantine { server, .. } => out.push(format!("{server} keeps running but gets no work; the cell is in danger until it returns.")),
        Action::AdminRevoke { admin } => out.push(format!("Every session of {admin} ends, and every secret {admin} could read is rotated.")),
        Action::SecretsRotate { scope, .. } => out.push(format!("Rotates all secrets and internal certificates in {scope:?}; components restart one by one.")),
        Action::GuardianTakeover { cell, guardian } => {
            let lag = state.cells.get(cell).zip(state.cells.get(guardian)).map(|(a, b)| a.geo.distance_km(&b.geo));
            out.push(format!("{guardian} starts serving the users of {cell} from its copies."));
            if let Some(km) = lag {
                out.push(format!("{guardian} is about {:.0} km away; round trips for those users grow by about {:.0} ms.", km, km / 100.0));
            }
            out.push("Writes that reached only the lost cell after its last copy are not in the guardian.".into());
        }
        Action::CellSetGuardians { cell, guardians } => {
            for g in guardians {
                if let (Some(a), Some(b)) = (state.cells.get(cell), state.cells.get(&g.cell)) {
                    let km = a.geo.distance_km(&b.geo);
                    out.push(format!("{} ({:?}): {:.0} km, round trip about {:.0} ms.", g.cell, g.mode, km, km / 100.0));
                }
            }
        }
        Action::ReleaseStart { level, app, version, .. } => {
            let cells = app_cells(&demands, level, app);
            let policy = ReleasePolicy::default();
            if let Some(home) = cells.first() {
                let servers = placement.app_servers(level, app, home);
                out.push(format!(
                    "Version {version} starts on one server of {home} ({}), then the other {} server(s) of {home} one by one, then {} wave(s) over {} other cell(s).",
                    servers.first().map(|s| s.to_string()).unwrap_or_else(|| "none placed yet".into()),
                    servers.len().saturating_sub(1),
                    waves(&cells, policy.wave_size),
                    cells.len().saturating_sub(1)
                ));
                out.push("A failed health check or a rise in errors switches traffic back to the old version, which keeps running until the release is done.".into());
            } else {
                out.push("The application is not placed in any cell yet.".into());
            }
        }
        Action::PortOpen { rule } => {
            let until = rule.until_ms.map(|u| format!(" for {} min", u.saturating_sub(now) / 60_000)).unwrap_or_else(|| " with no end time".into());
            out.push(format!("Opens {:?}/{} on {:?}{until}.", rule.proto, rule.port, rule.target));
        }
        Action::DrillSchedule { kind, at_ms, .. } => {
            out.push(format!("In {} min: {kind:?}. The drill is skipped if anything is unhealthy when it is due, and stops at the first unexpected error.", at_ms.saturating_sub(now) / 60_000));
        }
        Action::LevelCreate { kind: LevelKind::Staging { from }, .. } => {
            out.push(format!("Copies the manifests of {from} with their own databases, secrets and domains; resources are smaller and squeezed first."));
        }
        _ => {}
    }
    out
}

fn undo(state: &CombState, action: &Action) -> Option<Action> {
    match action {
        Action::ServerQuarantine { server, .. } => Some(Action::ServerRelease {
            server: server.clone(),
        }),
        Action::ServerSetRoles { server, .. } => {
            state.servers.get(server).map(|s| Action::ServerSetRoles {
                server: server.clone(),
                roles: s.roles.clone(),
            })
        }
        Action::ServerSetPrice { server, .. } => {
            state.servers.get(server).map(|s| Action::ServerSetPrice {
                server: server.clone(),
                price: s.price.clone(),
            })
        }
        Action::ScaleSet {
            level,
            app,
            component,
            cell,
            ..
        } => state
            .scales
            .get(&scale_key(level, app, component, cell))
            .map(|r| Action::ScaleSet {
                level: level.clone(),
                app: app.clone(),
                component: component.clone(),
                cell: cell.clone(),
                replicas: *r,
            }),
        Action::PortOpen { rule } => Some(Action::PortClose {
            rule: rule.id.clone(),
        }),
        Action::PortClose { rule } => state
            .ports
            .get(rule)
            .map(|r| Action::PortOpen { rule: r.clone() }),
        Action::CostSet { item } => match state.costs.get(&item.id) {
            Some(old) => Some(Action::CostSet { item: old.clone() }),
            None => Some(Action::CostRemove {
                item: item.id.clone(),
            }),
        },
        Action::CostRemove { item } => state
            .costs
            .get(item)
            .map(|old| Action::CostSet { item: old.clone() }),
        Action::CellSetGuardians { cell, .. } => {
            state.cells.get(cell).map(|c| Action::CellSetGuardians {
                cell: cell.clone(),
                guardians: c.guardians.clone(),
            })
        }
        Action::CellSetSpareRule { cell, .. } => {
            state.cells.get(cell).map(|c| Action::CellSetSpareRule {
                cell: cell.clone(),
                spares_per_site: c.spare_rule,
            })
        }
        Action::AppDeploy { level, app, .. } => {
            state
                .apps
                .get(level)
                .and_then(|m| m.get(app))
                .map(|old| Action::AppDeploy {
                    level: level.clone(),
                    app: app.clone(),
                    manifest: old.manifest.clone(),
                    version: old.version.clone(),
                })
        }
        Action::DrillSchedule { drill, .. } => Some(Action::DrillUpdate {
            drill: drill.clone(),
            state: DrillState::Stopped {
                reason: "cancelled".into(),
            },
        }),
        Action::AlertResolve { .. } | Action::Note { .. } => None,
        _ => None,
    }
}

pub fn preview(panel: &Panel, admin: &AdminInfo, draft: &Draft) -> Preview {
    let now = panel.now_ms();
    let state = panel.journal.state();
    let check = panel
        .journal
        .preview(draft, &Author::Admin(admin.id.clone()));
    let split = panel.journal.split_view(now);
    let needs_split = draft.action.risky_in_split() && !draft.split_confirmed && split.split;
    Preview {
        allowed: check.is_ok() && !needs_split,
        error: check.err(),
        needs_root: draft.action.needs_root() && draft.root_sigs.is_empty(),
        needs_split_confirmation: needs_split,
        unreachable: if needs_split {
            split.unreachable.iter().map(|u| u.cell.clone()).collect()
        } else {
            Vec::new()
        },
        consequences: describe(panel, &state, &draft.action, now),
        undo: undo(&state, &draft.action),
    }
}
