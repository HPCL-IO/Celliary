use crate::action::Action;
use crate::model::*;
use crate::state::CombState;

pub fn operator_may(action: &Action) -> bool {
    matches!(
        action,
        Action::AppDeploy { .. }
            | Action::ScaleSet { .. }
            | Action::ReleaseStart { .. }
            | Action::ReleaseProgress { .. }
            | Action::PortOpen { .. }
            | Action::PortClose { .. }
            | Action::ServerQuarantine { .. }
            | Action::ServerRelease { .. }
            | Action::DrillSchedule { .. }
            | Action::DrillUpdate { .. }
            | Action::AlertResolve { .. }
            | Action::AlertAck { .. }
            | Action::SecretSet { .. }
            | Action::SecretRemove { .. }
            | Action::Note { .. }
    )
}

pub fn system_may(action: &Action) -> bool {
    matches!(
        action,
        Action::ServerDead { .. }
            | Action::ServerSetRoles { .. }
            | Action::ServerQuarantine { .. }
            | Action::ServerRelease { .. }
            | Action::CellQuarantine { .. }
            | Action::CellRelease { .. }
            | Action::ReleaseStart { .. }
            | Action::ReleaseProgress { .. }
            | Action::ScaleSet { .. }
            | Action::AlertRaise { .. }
            | Action::AlertResolve { .. }
            | Action::DrillUpdate { .. }
            | Action::UnitHomeSet { .. }
            | Action::NameClaim { .. }
            | Action::NameRelease { .. }
            | Action::PortClose { .. }
            | Action::ZitiEnrolled { .. }
            | Action::WgKeySet { .. }
            | Action::OverlayReady { .. }
            | Action::TunnelSet { .. }
            | Action::VaultInit { .. }
            | Action::VaultRekey { .. }
            | Action::CertIssued { .. }
            | Action::BackupDone { .. }
            | Action::RestoreChecked { .. }
            | Action::AlertSent { .. }
            | Action::DrillNotice { .. }
            | Action::BucketHandback { .. }
            | Action::ChannelTested { .. }
            | Action::UpgradeProgress { .. }
            | Action::SecretsRotate { .. }
            | Action::Note { .. }
    )
}

pub fn allowed(admin: &AdminInfo, action: &Action, state: &CombState) -> bool {
    if admin.revoked.is_some() {
        return false;
    }
    let by_role = match admin.role {
        AdminRole::Viewer => false,
        AdminRole::Operator => operator_may(action),
        AdminRole::Admin => true,
    };
    by_role && in_scope(&admin.scope, action, state)
}

pub fn in_scope(scope: &Scope, action: &Action, state: &CombState) -> bool {
    if let Action::AdminCredentials { admin, .. }
    | Action::AdminPasskeyAdd { admin, .. }
    | Action::AdminPasskeyRemove { admin, .. } = action
    {
        return match (scope, state.admins.get(admin).map(|a| &a.scope)) {
            (Scope::Comb, _) => true,
            (s, Some(t)) => s == t,
            _ => false,
        };
    }
    match scope {
        Scope::Comb => true,
        _ if action.comb_wide() => false,
        Scope::Zone(zone) => {
            let cell_zone = |cell: &crate::id::CellId| state.cells.get(cell).map(|c| &c.zone);
            if let Action::CellCreate { zone: z, .. } = action {
                return z == zone;
            }
            if let Action::AlertAck { alert } = action {
                return state
                    .alerts
                    .get(alert)
                    .is_some_and(|a| a.cell.as_ref().is_none_or(|c| cell_zone(c) == Some(zone)));
            }
            if let Some(cell) = action.cell() {
                return cell_zone(cell) == Some(zone);
            }
            if let Some(server) = action.server() {
                return state.servers.get(server).and_then(|s| cell_zone(&s.cell)) == Some(zone);
            }
            if let Action::DrillSchedule { kind, .. } = action {
                let cell = match kind {
                    DrillKind::KillServer { server } => state.servers.get(server).map(|s| &s.cell),
                    DrillKind::CutSite { cell, .. } | DrillKind::CellFailover { cell, .. } => {
                        Some(cell)
                    }
                };
                return cell.and_then(cell_zone) == Some(zone);
            }
            matches!(
                action,
                Action::Note { .. } | Action::AlertResolve { .. } | Action::DrillUpdate { .. }
            )
        }
        Scope::Level(level) => match action.level() {
            Some(l) => l == level && !matches!(action, Action::LevelCreate { .. }),
            None => match action {
                Action::ReleaseProgress { release, .. } => state
                    .releases
                    .get(release)
                    .map(|r| &r.level == level)
                    .unwrap_or(false),
                Action::Note { .. } => true,
                Action::AlertAck { alert } => state
                    .alerts
                    .get(alert)
                    .is_some_and(|a| a.key.split('/').any(|part| part == level.as_str())),
                _ => false,
            },
        },
    }
}
