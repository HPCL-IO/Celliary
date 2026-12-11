use celliary_core::action::Draft;
use celliary_core::*;
use std::collections::BTreeSet;

pub const CERT_DAYS_KEY: &str = "secrets.cert_rotation_days";
pub const PASSWORD_DAYS_KEY: &str = "secrets.password_rotation_days";
pub const SCHEDULED_CERTS: &str = "scheduled: certificates";
pub const SCHEDULED_PASSWORDS: &str = "scheduled: passwords";
pub const RENEW_PREFIX: &str = "certificate: ";
pub const DAY_MS: u64 = 86_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Certificates,
    Passwords,
    Domain,
    Everything,
}

pub fn kind_of(reason: &str) -> Kind {
    if reason.starts_with(SCHEDULED_CERTS) {
        Kind::Certificates
    } else if reason.starts_with(SCHEDULED_PASSWORDS) {
        Kind::Passwords
    } else if reason.starts_with(RENEW_PREFIX) {
        Kind::Domain
    } else {
        Kind::Everything
    }
}

pub fn renew_reason(domain: &str) -> String {
    format!("{RENEW_PREFIX}{domain}")
}

pub fn revoked_reason(admin: &AdminId) -> String {
    format!("admin {admin} revoked")
}

fn days(state: &CombState, key: &str, default: u64) -> u64 {
    state
        .settings
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .filter(|d| *d > 0)
        .unwrap_or(default)
}

pub fn cert_days(state: &CombState) -> u64 {
    days(state, CERT_DAYS_KEY, 30)
}

pub fn password_days(state: &CombState) -> u64 {
    days(state, PASSWORD_DAYS_KEY, 90)
}

pub fn scope_covers(
    state: &CombState,
    scope: &Scope,
    level: Option<&LevelId>,
    cells: &BTreeSet<CellId>,
) -> bool {
    match scope {
        Scope::Comb => true,
        Scope::Level(l) => level == Some(l),
        Scope::Zone(z) => cells
            .iter()
            .any(|c| state.cells.get(c).is_some_and(|info| &info.zone == z)),
    }
}

pub fn latest(state: &CombState, kind: Kind, covers: impl Fn(&Scope) -> bool) -> Option<u64> {
    state
        .rotations
        .iter()
        .filter(|r| {
            let k = kind_of(&r.reason);
            (k == kind || k == Kind::Everything) && covers(&r.scope)
        })
        .map(|r| r.at.wall_ms)
        .max()
}

pub fn due(state: &CombState, now_ms: u64) -> Vec<Draft> {
    let mut out = Vec::new();
    let Some(comb) = &state.comb else {
        return out;
    };
    for (kind, reason, period) in [
        (Kind::Certificates, SCHEDULED_CERTS, cert_days(state)),
        (Kind::Passwords, SCHEDULED_PASSWORDS, password_days(state)),
    ] {
        let last = latest(state, kind, |s| *s == Scope::Comb)
            .unwrap_or(0)
            .max(comb.created.wall_ms);
        if now_ms.saturating_sub(last) >= period * DAY_MS {
            out.push(Draft::new(Action::SecretsRotate {
                scope: Scope::Comb,
                reason: reason.to_string(),
            }));
        }
    }
    for admin in state.admins.values().filter(|a| a.revoked.is_some()) {
        let reason = revoked_reason(&admin.id);
        if !state.rotations.iter().any(|r| r.reason == reason) {
            out.push(Draft::new(Action::SecretsRotate {
                scope: admin.scope.clone(),
                reason,
            }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;

    fn rotate(f: &mut Fixture, server: &ServerId, scope: Scope, reason: &str) {
        f.write(
            server,
            Author::Controller(f.state().servers[server].cell.clone()),
            Action::SecretsRotate {
                scope,
                reason: reason.into(),
            },
        );
    }

    #[test]
    fn schedules_follow_the_settings_and_the_last_rotation() {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.0, -3.0);
        let created = f.state().comb.unwrap().created.wall_ms;
        assert!(due(&f.state(), created + DAY_MS).is_empty());
        let d = due(&f.state(), created + 31 * DAY_MS);
        assert_eq!(d.len(), 1);
        assert!(
            matches!(&d[0].action, Action::SecretsRotate { reason, .. } if reason == SCHEDULED_CERTS)
        );
        assert_eq!(due(&f.state(), created + 91 * DAY_MS).len(), 2);
        f.write(
            &mad[0],
            Author::Admin(AdminId::new("owner").unwrap()),
            Action::SettingSet {
                key: CERT_DAYS_KEY.into(),
                value: serde_json::json!(7),
            },
        );
        assert_eq!(cert_days(&f.state()), 7);
        assert_eq!(due(&f.state(), created + 8 * DAY_MS).len(), 1);
        rotate(&mut f, &mad[0], Scope::Comb, SCHEDULED_CERTS);
        let at = f.state().rotations[0].at.wall_ms;
        assert!(due(&f.state(), at + 6 * DAY_MS).is_empty());
        rotate(&mut f, &mad[0], Scope::Comb, "manual: button");
        let at = f.state().rotations[1].at.wall_ms;
        assert!(due(&f.state(), at + 6 * DAY_MS).is_empty());
        assert!(due(&f.state(), at + 89 * DAY_MS).len() == 1);
    }

    #[test]
    fn revoked_admins_get_one_rotation_of_their_scope() {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.0, -3.0);
        let owner = AdminId::new("owner").unwrap();
        let ops = AdminId::new("ops").unwrap();
        f.write(
            &mad[0],
            Author::Admin(owner.clone()),
            Action::AdminGrant {
                admin: ops.clone(),
                name: "Ops".into(),
                role: AdminRole::Operator,
                scope: Scope::Level(LevelId::new("prod").unwrap()),
                public_key: None,
                adapters: Default::default(),
            },
        );
        f.write(
            &mad[0],
            Author::Admin(owner),
            Action::AdminRevoke { admin: ops.clone() },
        );
        let created = f.state().comb.unwrap().created.wall_ms;
        let d = due(&f.state(), created + 1000);
        assert_eq!(d.len(), 1);
        assert!(
            matches!(&d[0].action, Action::SecretsRotate { scope: Scope::Level(l), .. } if l.as_str() == "prod")
        );
        rotate(
            &mut f,
            &mad[0],
            Scope::Level(LevelId::new("prod").unwrap()),
            &revoked_reason(&ops),
        );
        assert!(due(&f.state(), created + 1000).is_empty());
    }

    #[test]
    fn scopes_cover_levels_zones_and_the_comb() {
        let mut f = Fixture::new("acme");
        f.standard_cell("madrid", "eu", "Madrid", 40.0, -3.0);
        let s = f.state();
        let prod = LevelId::new("prod").unwrap();
        let cells = BTreeSet::from([CellId::new("madrid").unwrap()]);
        assert!(scope_covers(&s, &Scope::Comb, None, &cells));
        assert!(scope_covers(
            &s,
            &Scope::Level(prod.clone()),
            Some(&prod),
            &cells
        ));
        assert!(!scope_covers(&s, &Scope::Level(prod.clone()), None, &cells));
        assert!(scope_covers(
            &s,
            &Scope::Zone(ZoneId::new("eu").unwrap()),
            None,
            &cells
        ));
        assert!(!scope_covers(
            &s,
            &Scope::Zone(ZoneId::new("us").unwrap()),
            Some(&prod),
            &cells
        ));
        assert_eq!(kind_of("scheduled: passwords"), Kind::Passwords);
        assert_eq!(kind_of("admin x revoked"), Kind::Everything);
        assert_eq!(kind_of(&renew_reason("a.org")), Kind::Domain);
    }
}
