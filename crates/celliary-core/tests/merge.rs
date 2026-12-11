use celliary_core::action::Draft;
use celliary_core::entry::VersionVector;
use celliary_core::fixture::Fixture;
use celliary_core::status::{ServerObservation, evaluate};
use celliary_core::*;
use std::collections::{BTreeMap, BTreeSet};

fn owner() -> Author {
    Author::Admin(AdminId::new("owner").unwrap())
}

fn grant(f: &mut Fixture, via: &ServerId, admin: &str, role: AdminRole, scope: Scope) {
    let action = Action::AdminGrant {
        admin: AdminId::new(admin).unwrap(),
        name: admin.to_string(),
        role,
        scope,
        public_key: None,
        adapters: BTreeSet::new(),
    };
    let mut draft = Draft::new(action.clone());
    if action.needs_root() {
        draft.root_sigs.push(root_sign(&f.root, &action));
    }
    let seen = f.vv();
    f.write_seen(via, owner(), draft, seen);
}

fn two_cells() -> (Fixture, Vec<ServerId>, Vec<ServerId>) {
    let mut f = Fixture::new("acme");
    let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
    let fra = f.standard_cell("frankfurt", "eu", "Frankfurt", 50.1, 8.7);
    (f, mad, fra)
}

#[test]
fn replay_is_independent_of_arrival_order() {
    let (mut f, mad, fra) = two_cells();
    f.write(&mad[0], owner(), Action::Note { text: "one".into() });
    f.write(&fra[0], owner(), Action::Note { text: "two".into() });
    let forward = f.state();
    let mut reversed = f.entries.clone();
    reversed.reverse();
    let backward = CombState::replay(&reversed);
    assert_eq!(forward, backward);
    let mut doubled = f.entries.clone();
    doubled.extend(f.entries.clone());
    assert_eq!(CombState::replay(&doubled), forward);
    assert!(forward.rejected.is_empty(), "{:?}", forward.rejected);
    assert_eq!(forward.servers.len(), 12);
    assert_eq!(forward.cells.len(), 2);
    let json = serde_json::to_string(&forward).unwrap();
    let back: CombState = serde_json::from_str(&json).unwrap();
    assert_eq!(back, forward);
}

#[test]
fn later_writer_wins_and_concurrent_writes_are_reported() {
    let (mut f, mad, fra) = two_cells();
    let before_split = f.vv();
    let server = mad[1].clone();
    let a = f.write_seen(
        &mad[0],
        owner(),
        Draft::new(Action::ServerSetRoles {
            server: server.clone(),
            roles: BTreeSet::from([Role::Spare]),
        }),
        before_split.clone(),
    );
    let b = f.write_seen(
        &fra[0],
        owner(),
        Draft::new(Action::ServerSetRoles {
            server: server.clone(),
            roles: BTreeSet::from([Role::Entry]),
        }),
        before_split,
    );
    assert!(b.hlc > a.hlc);
    let state = f.state();
    assert_eq!(state.servers[&server].roles, BTreeSet::from([Role::Entry]));
    assert_eq!(state.conflicts.len(), 1);
    assert_eq!(state.conflicts[0].winner, b.id);
    assert_eq!(state.conflicts[0].loser, a.id);
}

#[test]
fn sequential_writes_are_not_conflicts() {
    let (mut f, mad, fra) = two_cells();
    let server = mad[1].clone();
    f.write(
        &mad[0],
        owner(),
        Action::ServerSetRoles {
            server: server.clone(),
            roles: BTreeSet::from([Role::Spare]),
        },
    );
    f.write(
        &fra[0],
        owner(),
        Action::ServerSetRoles {
            server: server.clone(),
            roles: BTreeSet::from([Role::Worker]),
        },
    );
    let state = f.state();
    assert!(state.conflicts.is_empty());
    assert_eq!(state.servers[&server].roles, BTreeSet::from([Role::Worker]));
}

#[test]
fn revocation_wins_over_later_actions_made_during_a_split() {
    let (mut f, mad, fra) = two_cells();
    grant(&mut f, &mad[0], "eve", AdminRole::Admin, Scope::Comb);
    let split = f.vv();
    let revoke = f.write_seen(
        &mad[0],
        owner(),
        Draft::new(Action::AdminRevoke {
            admin: AdminId::new("eve").unwrap(),
        }),
        split.clone(),
    );
    let eve = Author::Admin(AdminId::new("eve").unwrap());
    let late = f.write_seen(
        &fra[0],
        eve.clone(),
        Draft::new(Action::Note {
            text: "after revoke".into(),
        }),
        split.clone(),
    );
    assert!(late.hlc > revoke.hlc);
    let state = f.state();
    assert!(
        state.admins[&AdminId::new("eve").unwrap()]
            .revoked
            .is_some()
    );
    assert_eq!(state.rejected.len(), 1);
    assert_eq!(state.rejected[0].id, late.id);
    assert!(state.rejected[0].reason.contains("revoked"));
}

#[test]
fn forged_and_unauthorised_entries_are_rejected() {
    let (mut f, mad, _) = two_cells();
    let mut forged = f.write(
        &mad[0],
        owner(),
        Action::Note {
            text: "fine".into(),
        },
    );
    forged.id.seq = 99;
    let mut entries = f.entries.clone();
    entries.push(forged);
    let state = CombState::replay(&entries);
    assert_eq!(state.rejected.len(), 1);
    assert!(state.rejected[0].reason.contains("signature"));

    let cell = Action::CellCreate {
        cell: CellId::new("paris").unwrap(),
        name: "Paris".into(),
        zone: ZoneId::new("eu").unwrap(),
        city: "Paris".into(),
        geo: GeoPoint::new(48.8, 2.3),
        guardians: vec![],
        s3: S3Choice::Bundled,
    };
    f.write(&mad[0], owner(), cell.clone());
    let state = f.state();
    assert!(
        state
            .rejected
            .iter()
            .any(|r| r.reason.contains("root signature"))
    );
    assert!(!state.cells.contains_key(&CellId::new("paris").unwrap()));

    let mut draft = Draft::new(cell.clone());
    draft.root_sigs.push(root_sign(&f.root, &cell));
    let seen = f.vv();
    f.write_seen(&mad[0], owner(), draft, seen);
    assert!(f.state().cells.contains_key(&CellId::new("paris").unwrap()));

    f.write(
        &mad[0],
        Author::Node(mad[0].clone()),
        Action::AdminGrant {
            admin: AdminId::new("mallory").unwrap(),
            name: "Mallory".into(),
            role: AdminRole::Admin,
            scope: Scope::Zone(ZoneId::new("eu").unwrap()),
            public_key: None,
            adapters: BTreeSet::new(),
        },
    );
    let state = f.state();
    assert!(!state.admins.contains_key(&AdminId::new("mallory").unwrap()));
}

#[test]
fn threshold_root_needs_k_signatures() {
    let (mut f, mad, _) = two_cells();
    let keys: Vec<crypto::KeyPair> = (0..3).map(|_| crypto::KeyPair::generate()).collect();
    let set = Action::RootThresholdSet {
        threshold: Some(RootThreshold {
            k: 2,
            keys: keys.iter().map(|k| k.public_b64()).collect(),
        }),
    };
    f.root_write(set);
    let cell = Action::CellCreate {
        cell: CellId::new("paris").unwrap(),
        name: "Paris".into(),
        zone: ZoneId::new("eu").unwrap(),
        city: "Paris".into(),
        geo: GeoPoint::new(48.8, 2.3),
        guardians: vec![],
        s3: S3Choice::Bundled,
    };
    let mut one = Draft::new(cell.clone());
    one.root_sigs.push(root_sign(&keys[0], &cell));
    let seen = f.vv();
    f.write_seen(&mad[0], owner(), one, seen);
    assert!(!f.state().cells.contains_key(&CellId::new("paris").unwrap()));
    let mut two = Draft::new(cell.clone());
    two.root_sigs.push(root_sign(&keys[0], &cell));
    two.root_sigs.push(root_sign(&keys[2], &cell));
    let seen = f.vv();
    f.write_seen(&mad[0], owner(), two, seen);
    assert!(f.state().cells.contains_key(&CellId::new("paris").unwrap()));
    f.root_write(Action::Note {
        text: "single root key no longer counts".into(),
    });
    assert!(
        f.state()
            .rejected
            .iter()
            .any(|r| r.reason.contains("split between keys"))
    );
}

#[test]
fn zone_admin_stays_in_zone_and_operator_cannot_grant() {
    let (mut f, mad, _) = two_cells();
    let us = f.standard_cell("virginia", "us", "Ashburn", 39.0, -77.5);
    grant(
        &mut f,
        &mad[0],
        "ana",
        AdminRole::Admin,
        Scope::Zone(ZoneId::new("eu").unwrap()),
    );
    grant(&mut f, &mad[0], "oleg", AdminRole::Operator, Scope::Comb);
    let ana = Author::Admin(AdminId::new("ana").unwrap());
    let oleg = Author::Admin(AdminId::new("oleg").unwrap());
    f.write(
        &mad[0],
        ana.clone(),
        Action::ServerQuarantine {
            server: mad[3].clone(),
            reason: "disk".into(),
        },
    );
    f.write(
        &mad[0],
        ana.clone(),
        Action::ServerQuarantine {
            server: us[0].clone(),
            reason: "nope".into(),
        },
    );
    f.write(
        &mad[0],
        oleg.clone(),
        Action::AdminGrant {
            admin: AdminId::new("x").unwrap(),
            name: "X".into(),
            role: AdminRole::Viewer,
            scope: Scope::Comb,
            public_key: None,
            adapters: BTreeSet::new(),
        },
    );
    f.write(
        &mad[0],
        oleg,
        Action::ServerRelease {
            server: mad[3].clone(),
        },
    );
    let state = f.state();
    assert_eq!(state.rejected.len(), 2, "{:?}", state.rejected);
    assert!(matches!(state.servers[&us[0]].state, ServerState::Active));
    assert!(matches!(state.servers[&mad[3]].state, ServerState::Active));
    assert!(!state.admins.contains_key(&AdminId::new("x").unwrap()));
}

#[test]
fn unit_home_follows_the_highest_epoch() {
    let (mut f, mad, fra) = two_cells();
    let split = f.vv();
    let mut d1 = Draft::new(Action::UnitHomeSet {
        kind: "chat".into(),
        unit: "c1".into(),
        cell: CellId::new("frankfurt").unwrap(),
        epoch: 3,
    });
    d1.split_confirmed = true;
    f.write_seen(
        &fra[0],
        Author::Controller(CellId::new("frankfurt").unwrap()),
        d1,
        split.clone(),
    );
    let d2 = Draft::new(Action::UnitHomeSet {
        kind: "chat".into(),
        unit: "c1".into(),
        cell: CellId::new("madrid").unwrap(),
        epoch: 2,
    });
    f.write_seen(
        &mad[0],
        Author::Controller(CellId::new("madrid").unwrap()),
        d2,
        split,
    );
    let state = f.state();
    let home = &state.units["chat/c1"];
    assert_eq!(home.cell.as_str(), "frankfurt");
    assert_eq!(home.epoch, 3);
}

#[test]
fn cell_status_goes_from_healthy_to_danger_to_outage() {
    let (f, mad, _) = two_cells();
    let state = f.state();
    let cell = CellId::new("madrid").unwrap();
    let mut obs: BTreeMap<ServerId, ServerObservation> = mad
        .iter()
        .map(|s| {
            (
                s.clone(),
                ServerObservation {
                    up: true,
                    cpu_percent: 30,
                    memory_percent: 40,
                    disk_percent: 50,
                    clock_offset_ms: 3,
                },
            )
        })
        .collect();
    let view = evaluate(&state, &cell, &obs);
    assert_eq!(view.status, CellStatus::Danger, "{:?}", view.reasons);
    assert!(
        view.reasons
            .iter()
            .all(|r| matches!(r, StatusReason::GuardianMissing))
    );

    let mut f2 = f;
    f2.write(
        &mad[0],
        owner(),
        Action::CellSetGuardians {
            cell: cell.clone(),
            guardians: vec![Guardian {
                cell: CellId::new("frankfurt").unwrap(),
                mode: GuardianMode::Hot,
            }],
        },
    );
    let state = f2.state();
    assert_eq!(evaluate(&state, &cell, &obs).status, CellStatus::Healthy);

    obs.get_mut(&mad[0]).unwrap().clock_offset_ms = 900;
    let view = evaluate(&state, &cell, &obs);
    assert_eq!(view.status, CellStatus::Danger);
    assert!(matches!(view.reasons[0], StatusReason::ClockDrift { .. }));
    obs.get_mut(&mad[0]).unwrap().clock_offset_ms = 0;

    obs.get_mut(&mad[0]).unwrap().up = false;
    obs.get_mut(&mad[1]).unwrap().up = false;
    let view = evaluate(&state, &cell, &obs);
    assert_eq!(view.status, CellStatus::Danger);
    assert!(
        view.reasons
            .iter()
            .any(|r| matches!(r, StatusReason::SiteDown { .. }))
    );

    obs.get_mut(&mad[2]).unwrap().up = false;
    let view = evaluate(&state, &cell, &obs);
    assert_eq!(view.status, CellStatus::Outage);
    assert!(matches!(
        view.reasons[0],
        StatusReason::NoVoterQuorum { live_sites: 1 }
    ));
}

#[test]
fn removed_server_cannot_write() {
    let (mut f, mad, _) = two_cells();
    f.write(
        &mad[0],
        owner(),
        Action::ServerRemove {
            server: mad[5].clone(),
        },
    );
    f.write_seen(
        &mad[5],
        Author::Node(mad[5].clone()),
        Draft::new(Action::Note {
            text: "ghost".into(),
        }),
        VersionVector::new(),
    );
    let state = f.state();
    assert_eq!(state.rejected.len(), 1);
    assert!(state.rejected[0].reason.contains("removed"));
}

#[test]
fn scoped_operators_acknowledge_only_their_own_alerts() {
    let (mut f, mad, _) = two_cells();
    let us = f.standard_cell("virginia", "us", "Ashburn", 39.0, -77.5);
    grant(
        &mut f,
        &mad[0],
        "eve",
        AdminRole::Operator,
        Scope::Zone(ZoneId::new("eu").unwrap()),
    );
    grant(
        &mut f,
        &mad[0],
        "lev",
        AdminRole::Operator,
        Scope::Level(LevelId::new("prod").unwrap()),
    );
    let raise = |f: &mut Fixture, id: &str, cell: &str, key: &str| {
        f.root_write(Action::AlertRaise {
            alert: ObjectId::new(id).unwrap(),
            cell: Some(CellId::new(cell).unwrap()),
            severity: Severity::Warning,
            key: key.into(),
            text: id.into(),
            server: None,
        });
    };
    raise(&mut f, "eu-disk", "madrid", "madrid/server/madrid-a-1/disk");
    raise(
        &mut f,
        "us-disk",
        "virginia",
        "virginia/server/virginia-a-1/disk",
    );
    raise(
        &mut f,
        "prod-errors",
        "madrid",
        "madrid/app/prod/shop/errors",
    );
    let ack = |f: &mut Fixture, who: &str, alert: &str| {
        f.write(
            &mad[0],
            Author::Admin(AdminId::new(who).unwrap()),
            Action::AlertAck {
                alert: ObjectId::new(alert).unwrap(),
            },
        );
    };
    ack(&mut f, "eve", "eu-disk");
    ack(&mut f, "eve", "us-disk");
    ack(&mut f, "lev", "prod-errors");
    ack(&mut f, "lev", "eu-disk");
    let state = f.state();
    let acked = |id: &str| state.alerts[&ObjectId::new(id).unwrap()].acked.is_some();
    assert!(acked("eu-disk"));
    assert!(!acked("us-disk"));
    assert!(acked("prod-errors"));
    assert_eq!(
        state
            .rejected
            .iter()
            .filter(|r| r.kind == "alert_ack")
            .count(),
        2
    );
    let _ = us;
}

#[test]
fn actions_from_a_newer_version_replicate_without_effect() {
    let (mut f, mad, _) = two_cells();
    let note = f.write(
        &mad[0],
        Author::Node(mad[0].clone()),
        Action::Note {
            text: "known".into(),
        },
    );
    let before = f.state();
    let mut v = serde_json::to_value(&note).unwrap();
    v["id"]["seq"] = serde_json::json!(note.id.seq + 1);
    v["hlc"] = serde_json::to_value(f.tick()).unwrap();
    v["action"] = serde_json::json!({"type": "teleport", "to": "mars"});
    let mut unknown: Entry = serde_json::from_value(v).unwrap();
    unknown.sig = f.keys[&mad[0]].sign_b64(&unknown.signing_bytes());
    f.entries.push(unknown.clone());
    let after = f.state();
    assert_eq!(after.rejected.len(), before.rejected.len());
    assert_eq!(after.notes, before.notes);
    assert_eq!(after.vv[&mad[0]], unknown.id.seq);
    assert!(after.check_entry(&unknown).is_err());
}
