use celliary_cell::placement::Demand;
use celliary_cell::rollout::ReleasePolicy;
use celliary_cell::*;
use celliary_core::action::Draft;
use celliary_core::fixture::Fixture;
use celliary_core::*;
use std::collections::{BTreeMap, BTreeSet};

fn owner() -> Author {
    Author::Admin(AdminId::new("owner").unwrap())
}

fn id<T: std::str::FromStr>(s: &str) -> T
where
    T::Err: std::fmt::Debug,
{
    s.parse().unwrap()
}

struct World {
    f: Fixture,
    mad: Vec<ServerId>,
    fra: Vec<ServerId>,
    now: u64,
    memory: Memory,
    policy: Policy,
}

impl World {
    fn new() -> Self {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        let fra = f.standard_cell("frankfurt", "eu", "Frankfurt", 50.1, 8.7);
        let now = f.clock_ms + 10 * 60_000;
        let policy = Policy {
            release: ReleasePolicy {
                canary_ms: 60_000,
                step_ms: 10_000,
                wave_ms: 30_000,
                wave_size: 1,
                error_budget: 0.05,
                ready_timeout_ms: 120_000,
            },
            ..Policy::default()
        };
        Self {
            f,
            mad,
            fra,
            now,
            memory: Memory::default(),
            policy,
        }
    }

    fn report(&self, s: &ServerId, cell: &str) -> ServerReport {
        let mut r = ServerReport::empty(s.clone(), id(cell), self.now);
        r.observation.cpu_percent = 20;
        r.observation.memory_percent = 30;
        r.observation.disk_percent = 40;
        let state = self.f.state();
        for o in state.cell_servers(&id(cell)) {
            r.seen.insert(o.id.clone(), self.now);
        }
        r
    }

    fn reports(&self, cell: &str) -> BTreeMap<ServerId, ServerReport> {
        let list = if cell == "madrid" {
            &self.mad
        } else {
            &self.fra
        };
        list.iter()
            .map(|s| (s.clone(), self.report(s, cell)))
            .collect()
    }

    fn plan(
        &mut self,
        cell: &str,
        reports: &BTreeMap<ServerId, ServerReport>,
        demands: &[Demand],
        unreachable: &[(CellId, Option<u64>)],
    ) -> Vec<Draft> {
        let state = self.f.state();
        let placement = place(&state, demands);
        let c: CellId = id(cell);
        let input = PlanInput {
            state: &state,
            cell: &c,
            reports,
            demands,
            placement: &placement,
            unreachable,
            now_ms: self.now,
        };
        plan(&input, &self.policy, &mut self.memory)
    }

    fn apply(&mut self, cell: &str, drafts: Vec<Draft>) {
        let writer = if cell == "madrid" {
            self.mad[0].clone()
        } else {
            self.fra[0].clone()
        };
        for d in drafts {
            let seen = self.f.vv();
            self.f
                .write_seen(&writer, Author::Controller(id(cell)), d, seen);
        }
        let state = self.f.state();
        assert!(state.rejected.is_empty(), "{:?}", state.rejected);
    }

    fn step(
        &mut self,
        cell: &str,
        reports: &BTreeMap<ServerId, ServerReport>,
        demands: &[Demand],
    ) -> Vec<Action> {
        let drafts = self.plan(cell, reports, demands, &[]);
        let actions = drafts.iter().map(|d| d.action.clone()).collect();
        self.apply(cell, drafts);
        actions
    }
}

fn demand(
    level: &'static str,
    app: &'static str,
    component: &'static str,
    cells: &[&'static str],
    min: u32,
    max: u32,
) -> Demand {
    Demand {
        level: id(level),
        app: id(app),
        component: component.into(),
        cells: cells.iter().map(|c| id(c)).collect(),
        extra_cells: vec![],
        min,
        max,
        cpu: 1.0,
        memory_mb: 1024,
        public: true,
        cpu_above: Some(0.75),
    }
}

#[test]
fn placement_spreads_over_sites_and_squeezes_staging_first() {
    let mut w = World::new();
    w.f.write(
        &w.mad[0].clone(),
        owner(),
        Action::LevelCreate {
            level: id("prod"),
            name: "Production".into(),
            kind: LevelKind::Production,
            priority: 10,
            servers: None,
            domain_prefix: None,
            resource_share: 100,
        },
    );
    w.f.write(
        &w.mad[0].clone(),
        owner(),
        Action::LevelCreate {
            level: id("stage"),
            name: "Staging".into(),
            kind: LevelKind::Staging { from: id("prod") },
            priority: 1,
            servers: None,
            domain_prefix: Some("stage".into()),
            resource_share: 30,
        },
    );
    let state = w.f.state();
    let mut web = demand("prod", "shop", "web", &["madrid"], 3, 6);
    let p = place(&state, std::slice::from_ref(&web));
    let sites: BTreeSet<SiteId> = p
        .assignments
        .iter()
        .map(|a| state.servers[&a.server].site.clone())
        .collect();
    assert_eq!(p.assignments.len(), 3);
    assert_eq!(sites.len(), 3);
    web.cpu = 7.0;
    web.min = 6;
    let mut stage = demand("stage", "shop", "web", &["madrid"], 6, 6);
    stage.cpu = 4.0;
    let p = place(&state, &[stage, web]);
    let prod = p
        .assignments
        .iter()
        .filter(|a| a.level.as_str() == "prod")
        .count();
    assert_eq!(prod, 6);
    assert_eq!(p.unplaced.len(), 1);
    assert_eq!(p.unplaced[0].level.as_str(), "stage");
    assert_eq!(p.unplaced[0].missing, 6);
}

#[test]
fn a_lost_voter_is_declared_dead_and_a_spare_takes_its_place() {
    let mut w = World::new();
    let spare =
        w.f.add_server("madrid-a-3", "madrid", "madrid-a", &[Role::Spare]);
    w.mad.push(spare.clone());
    w.now += 10 * 60_000;
    let dead = w.mad[0].clone();
    let mut reports = w.reports("madrid");
    reports.get_mut(&dead).unwrap().at_ms = w.now - 5 * 60_000;
    for r in reports.values_mut() {
        r.seen.insert(dead.clone(), w.now - 5 * 60_000);
    }
    let actions = w.step("madrid", &reports, &[]);
    assert!(actions.contains(&Action::ServerDead {
        server: dead.clone()
    }));
    let state = w.f.state();
    assert!(matches!(
        state.servers[&dead].state,
        ServerState::Dead { .. }
    ));
    assert!(state.servers[&spare].has(Role::Voter));
    assert!(!state.servers[&dead].has(Role::Voter));
    let again = w.step("madrid", &reports, &[]);
    assert!(
        !again
            .iter()
            .any(|a| matches!(a, Action::ServerDead { .. } | Action::ServerSetRoles { .. }))
    );
    let reports = w.reports("madrid");
    let back = w.step("madrid", &reports, &[]);
    assert!(back.contains(&Action::ServerRelease { server: dead }));
}

#[test]
fn a_bad_clock_is_quarantined_then_returns_after_ten_good_minutes() {
    let mut w = World::new();
    let s = w.mad[3].clone();
    let mut reports = w.reports("madrid");
    reports.get_mut(&s).unwrap().clock = ClockReport {
        offset_ms: 4_000,
        source: "chrony".into(),
        state: ClockState::Failed { since_ms: w.now },
    };
    let actions = w.step("madrid", &reports, &[]);
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, Action::ServerQuarantine { server, .. } if server == &s))
    );
    w.now += 60_000;
    let mut reports = w.reports("madrid");
    reports.get_mut(&s).unwrap().clock = ClockReport {
        offset_ms: 3,
        source: "chrony".into(),
        state: ClockState::GoodSince {
            since_ms: w.now - 60_000,
        },
    };
    assert!(
        !w.step("madrid", &reports, &[])
            .contains(&Action::ServerRelease { server: s.clone() })
    );
    w.now += 10 * 60_000;
    let mut reports = w.reports("madrid");
    reports.get_mut(&s).unwrap().clock = ClockReport {
        offset_ms: 3,
        source: "chrony".into(),
        state: ClockState::GoodSince {
            since_ms: w.now - 11 * 60_000,
        },
    };
    assert!(
        w.step("madrid", &reports, &[])
            .contains(&Action::ServerRelease { server: s })
    );
}

#[test]
fn a_drifting_cell_is_quarantined_by_the_cell_responsible_for_it() {
    let mut w = World::new();
    let mut reports = w.reports("frankfurt");
    for r in reports.values_mut() {
        r.cell_clock_offsets_ms.insert(id("madrid"), 5_000);
    }
    let actions = w.step("frankfurt", &reports, &[]);
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, Action::CellQuarantine { cell, .. } if cell.as_str() == "madrid"))
    );
    let mut reports = w.reports("madrid");
    for r in reports.values_mut() {
        r.cell_clock_offsets_ms.insert(id("frankfurt"), 5_000);
    }
    let drafts = w.plan("madrid", &reports, &[], &[]);
    assert!(
        !drafts
            .iter()
            .any(|d| matches!(d.action, Action::CellQuarantine { .. }))
    );
    let mut reports = w.reports("frankfurt");
    for r in reports.values_mut() {
        r.cell_clock_offsets_ms.insert(id("madrid"), 10);
    }
    assert!(
        !w.step("frankfurt", &reports, &[])
            .iter()
            .any(|a| matches!(a, Action::CellRelease { .. }))
    );
    w.now += 11 * 60_000;
    let mut reports = w.reports("frankfurt");
    for r in reports.values_mut() {
        r.cell_clock_offsets_ms.insert(id("madrid"), 10);
    }
    assert!(
        w.step("frankfurt", &reports, &[])
            .iter()
            .any(|a| matches!(a, Action::CellRelease { .. }))
    );
}

fn instance(level: &str, app: &str, version: &str, healthy: bool, errors: f32) -> InstanceReport {
    InstanceReport {
        level: LevelId::new(level).unwrap(),
        app: AppId::new(app).unwrap(),
        component: "web".into(),
        instance: "blue".into(),
        version: version.into(),
        port: 20_000,
        healthy,
        active: true,
        cpu_percent: 30.0,
        memory_mb: 200,
        requests_per_s: 100.0,
        errors_per_s: errors,
        p95_ms: 20.0,
    }
}

fn deploy(w: &mut World, version: &str) -> ObjectId {
    let s = w.mad[0].clone();
    let rel = ObjectId::generate("rel");
    w.f.write(
        &s,
        owner(),
        Action::ReleaseStart {
            release: rel.clone(),
            level: id("prod"),
            app: id("shop"),
            version: version.into(),
            from_version: Some("1".into()),
        },
    );
    w.f.write(
        &s,
        owner(),
        Action::AppDeploy {
            level: id("prod"),
            app: id("shop"),
            manifest: format!("v{version}"),
            version: version.into(),
        },
    );
    rel
}

#[test]
fn a_release_written_before_its_version_keeps_every_server_on_the_old_one() {
    let mut w = World::new();
    let s = w.mad[0].clone();
    w.f.write(
        &s,
        owner(),
        Action::LevelCreate {
            level: id("prod"),
            name: "Production".into(),
            kind: LevelKind::Production,
            priority: 10,
            servers: None,
            domain_prefix: None,
            resource_share: 100,
        },
    );
    w.f.write(
        &s,
        owner(),
        Action::AppDeploy {
            level: id("prod"),
            app: id("shop"),
            manifest: "v1".into(),
            version: "1".into(),
        },
    );
    let demands = vec![demand("prod", "shop", "web", &["madrid"], 2, 4)];
    let rel = ObjectId::generate("rel");
    w.f.write(
        &s,
        owner(),
        Action::ReleaseStart {
            release: rel.clone(),
            level: id("prod"),
            app: id("shop"),
            version: "2".into(),
            from_version: None,
        },
    );
    let mut r = w.reports("madrid");
    for rep in r.values_mut() {
        rep.instances.push(instance("prod", "shop", "1", true, 0.0));
    }
    w.step("madrid", &r, &demands);
    assert_eq!(w.f.state().releases[&rel].state, ReleaseState::Planned);
    let cells: Vec<CellId> = vec![id("madrid")];
    let rp = ReleasePolicy::default();
    let versions = |w: &World| {
        let state = w.f.state();
        let placement = place(&state, &demands);
        placement
            .app_servers(&id("prod"), &id("shop"), &id("madrid"))
            .iter()
            .map(|srv| {
                version_for(
                    &state,
                    &id("prod"),
                    &id("shop"),
                    (&id("madrid"), srv),
                    &cells,
                    &placement,
                    &rp,
                )
                .unwrap()
                .0
            })
            .collect::<Vec<_>>()
    };
    assert!(versions(&w).iter().all(|v| v == "1"));
    w.f.write(
        &s,
        owner(),
        Action::AppDeploy {
            level: id("prod"),
            app: id("shop"),
            manifest: "v2".into(),
            version: "2".into(),
        },
    );
    assert!(versions(&w).iter().all(|v| v == "1"));
    w.step("madrid", &r, &demands);
    assert!(matches!(
        w.f.state().releases[&rel].state,
        ReleaseState::Canary { .. }
    ));
    assert_eq!(versions(&w).iter().filter(|v| *v == "2").count(), 1);
}

#[test]
fn a_release_goes_canary_cell_waves_done_and_rolls_back_on_errors() {
    let mut w = World::new();
    let s = w.mad[0].clone();
    w.f.write(
        &s,
        owner(),
        Action::LevelCreate {
            level: id("prod"),
            name: "Production".into(),
            kind: LevelKind::Production,
            priority: 10,
            servers: None,
            domain_prefix: None,
            resource_share: 100,
        },
    );
    w.f.write(
        &s,
        owner(),
        Action::AppDeploy {
            level: id("prod"),
            app: id("shop"),
            manifest: "v1".into(),
            version: "1".into(),
        },
    );
    let demands = vec![demand(
        "prod",
        "shop",
        "web",
        &["madrid", "frankfurt"],
        2,
        4,
    )];
    let rel = deploy(&mut w, "2");
    let reports_with = |w: &World, cell: &str, version: &str, healthy: bool, errors: f32| {
        let mut r = w.reports(cell);
        for rep in r.values_mut() {
            rep.instances
                .push(instance("prod", "shop", version, healthy, errors));
        }
        r
    };
    let r = reports_with(&w, "madrid", "1", true, 0.0);
    w.step("madrid", &r, &demands);
    let canary = match &w.f.state().releases[&rel].state {
        ReleaseState::Canary { server } => server.clone(),
        other => panic!("{other:?}"),
    };
    let state = w.f.state();
    let placement = place(&state, &demands);
    let cells: Vec<CellId> = vec![id("madrid"), id("frankfurt")];
    let rp = ReleasePolicy::default();
    assert_eq!(
        version_for(
            &state,
            &id("prod"),
            &id("shop"),
            (&id("madrid"), &canary),
            &cells,
            &placement,
            &rp
        )
        .unwrap()
        .0,
        "2"
    );
    let other = placement.app_servers(&id("prod"), &id("shop"), &id("madrid"))[1].clone();
    assert_eq!(
        version_for(
            &state,
            &id("prod"),
            &id("shop"),
            (&id("madrid"), &other),
            &cells,
            &placement,
            &rp
        )
        .unwrap()
        .0,
        "1"
    );
    let mut seen = Vec::new();
    for _ in 0..12 {
        w.now += 61_000;
        let r = reports_with(&w, "madrid", "2", true, 0.0);
        w.step("madrid", &r, &demands);
        let r = reports_with(&w, "frankfurt", "2", true, 0.0);
        w.step("frankfurt", &r, &demands);
        seen.push(w.f.state().releases[&rel].state.clone());
    }
    assert!(seen.iter().any(|s| matches!(s, ReleaseState::Cell { .. })));
    assert!(seen.iter().any(|s| matches!(s, ReleaseState::Wave { .. })));
    assert_eq!(w.f.state().releases[&rel].state, ReleaseState::Done);

    let rel3 = deploy(&mut w, "3");
    let r = reports_with(&w, "madrid", "2", true, 0.0);
    w.step("madrid", &r, &demands);
    w.now += 5_000;
    let r = reports_with(&w, "madrid", "3", true, 50.0);
    w.step("madrid", &r, &demands);
    let state = w.f.state();
    assert!(matches!(
        state.releases[&rel3].state,
        ReleaseState::RolledBack { .. }
    ));
    let placement = place(&state, &demands);
    for s in placement.app_servers(&id("prod"), &id("shop"), &id("madrid")) {
        assert_eq!(
            version_for(
                &state,
                &id("prod"),
                &id("shop"),
                (&id("madrid"), &s),
                &cells,
                &placement,
                &rp
            )
            .unwrap()
            .0,
            "2"
        );
    }
}

#[test]
fn busy_components_scale_up_and_idle_ones_scale_down() {
    let mut w = World::new();
    let s = w.mad[0].clone();
    w.f.write(
        &s,
        owner(),
        Action::LevelCreate {
            level: id("prod"),
            name: "Production".into(),
            kind: LevelKind::Production,
            priority: 10,
            servers: None,
            domain_prefix: None,
            resource_share: 100,
        },
    );
    let demands = vec![demand("prod", "shop", "web", &["madrid"], 2, 3)];
    let busy = |w: &World, cpu: f32| {
        let mut r = w.reports("madrid");
        for rep in r.values_mut() {
            let mut i = instance("prod", "shop", "1", true, 0.0);
            i.cpu_percent = cpu;
            rep.instances.push(i);
        }
        r
    };
    let r = busy(&w, 95.0);
    assert!(
        !w.step("madrid", &r, &demands)
            .iter()
            .any(|a| matches!(a, Action::ScaleSet { .. }))
    );
    w.now += 121_000;
    let r = busy(&w, 95.0);
    let a = w.step("madrid", &r, &demands);
    assert!(
        a.iter()
            .any(|a| matches!(a, Action::ScaleSet { replicas: 3, .. }))
    );
    w.now += 121_000;
    let r = busy(&w, 95.0);
    w.step("madrid", &r, &demands);
    w.now += 121_000;
    let r = busy(&w, 95.0);
    assert!(
        !w.step("madrid", &r, &demands)
            .iter()
            .any(|a| matches!(a, Action::ScaleSet { .. }))
    );
    let r = busy(&w, 5.0);
    w.step("madrid", &r, &demands);
    w.now += 601_000;
    let r = busy(&w, 5.0);
    assert!(
        w.step("madrid", &r, &demands)
            .iter()
            .any(|a| matches!(a, Action::ScaleSet { replicas: 2, .. }))
    );
}

#[test]
fn alerts_are_raised_once_and_resolved_when_the_problem_goes() {
    let mut w = World::new();
    let disk = w.mad[2].clone();
    let full = |w: &World| {
        let mut r = w.reports("madrid");
        r.get_mut(&disk).unwrap().observation.disk_percent = 95;
        r
    };
    let r = full(&w);
    assert!(
        w.step("madrid", &r, &[]).is_empty(),
        "a short blip raises nothing"
    );
    w.now += 31_000;
    let r = full(&w);
    let a = w.step("madrid", &r, &[]);
    let keys: Vec<String> = a
        .iter()
        .filter_map(|a| match a {
            Action::AlertRaise { key, .. } => Some(key.clone()),
            _ => None,
        })
        .collect();
    assert!(keys.contains(&format!("madrid/server/{disk}/disk")));
    assert!(keys.contains(&"madrid/guardian".to_string()));
    let r = full(&w);
    let again = w.step("madrid", &r, &[]);
    assert!(again.is_empty(), "{again:?}");
    let r = w.reports("madrid");
    assert!(
        w.step("madrid", &r, &[]).is_empty(),
        "a short recovery resolves nothing"
    );
    w.now += 30_000;
    let r = full(&w);
    assert!(
        w.step("madrid", &r, &[]).is_empty(),
        "flapping back resets the clear timer"
    );
    let r = w.reports("madrid");
    w.step("madrid", &r, &[]);
    w.now += 61_000;
    let r = w.reports("madrid");
    let a = w.step("madrid", &r, &[]);
    assert_eq!(
        a.iter()
            .filter(|a| matches!(a, Action::AlertResolve { .. }))
            .count(),
        1
    );
}

#[test]
fn a_silent_cell_raises_a_takeover_proposal_in_its_guardian() {
    let mut w = World::new();
    let s = w.mad[0].clone();
    w.f.write(
        &s,
        owner(),
        Action::CellSetGuardians {
            cell: id("madrid"),
            guardians: vec![Guardian {
                cell: id("frankfurt"),
                mode: GuardianMode::Hot,
            }],
        },
    );
    let reports = w.reports("frankfurt");
    let unreachable = vec![(CellId::new("madrid").unwrap(), Some(w.now - 4 * 60_000))];
    assert!(
        w.plan("frankfurt", &reports, &[], &unreachable).is_empty(),
        "no alerts while the controller warms up"
    );
    w.now += 31_000;
    let reports = w.reports("frankfurt");
    let drafts = w.plan("frankfurt", &reports, &[], &unreachable);
    let alert = drafts
        .iter()
        .find_map(|d| match &d.action {
            Action::AlertRaise {
                key,
                text,
                severity,
                ..
            } if key == "madrid/silent" => Some((text.clone(), *severity)),
            _ => None,
        })
        .unwrap();
    assert_eq!(alert.1, Severity::Critical);
    assert!(alert.0.contains("guardian frankfurt"));
    w.apply("frankfurt", drafts);
    let drafts = w.plan("frankfurt", &reports, &[], &[]);
    assert!(
        !drafts
            .iter()
            .any(|d| matches!(d.action, Action::AlertResolve { .. }))
    );
    w.now += 61_000;
    let reports = w.reports("frankfurt");
    let drafts = w.plan("frankfurt", &reports, &[], &[]);
    assert!(
        drafts
            .iter()
            .any(|d| matches!(d.action, Action::AlertResolve { .. }))
    );
}

#[test]
fn drills_run_only_on_a_healthy_cell() {
    let mut w = World::new();
    let s = w.mad[0].clone();
    w.f.write(
        &s,
        owner(),
        Action::CellSetGuardians {
            cell: id("madrid"),
            guardians: vec![Guardian {
                cell: id("frankfurt"),
                mode: GuardianMode::Cold,
            }],
        },
    );
    let d1 = ObjectId::generate("drill");
    w.f.write(
        &s,
        owner(),
        Action::DrillSchedule {
            drill: d1.clone(),
            kind: DrillKind::KillServer {
                server: w.mad[5].clone(),
            },
            at_ms: w.now - 1,
        },
    );
    let reports = w.reports("madrid");
    let a = w.step("madrid", &reports, &[]);
    assert!(a.contains(&Action::DrillUpdate {
        drill: d1,
        state: DrillState::Running
    }));
    let d2 = ObjectId::generate("drill");
    w.f.write(
        &s,
        owner(),
        Action::DrillSchedule {
            drill: d2.clone(),
            kind: DrillKind::CutSite {
                cell: id("madrid"),
                site: id("madrid-a"),
            },
            at_ms: w.now - 1,
        },
    );
    let mut reports = w.reports("madrid");
    reports.get_mut(&w.mad[4]).unwrap().observation.disk_percent = 99;
    let a = w.step("madrid", &reports, &[]);
    assert!(a.iter().any(|a| matches!(a, Action::DrillUpdate { drill, state: DrillState::Skipped { .. } } if drill == &d2)));
}

#[test]
fn losing_a_server_moves_only_the_copies_it_ran() {
    let mut w = World::new();
    let demands: Vec<Demand> = (0..12)
        .map(|i| {
            let name: &'static str = Box::leak(format!("c{i}").into_boxed_str());
            demand("prod", "shop", name, &["madrid"], 2, 2)
        })
        .collect();
    let before = place(&w.f.state(), &demands);
    let victim = before.assignments[0].server.clone();
    let s = w.mad[0].clone();
    w.f.write(
        &s,
        owner(),
        Action::ServerQuarantine {
            server: victim.clone(),
            reason: "disk".into(),
        },
    );
    let after = place(&w.f.state(), &demands);
    let key = |a: &Assignment| (a.component.clone(), a.server.clone());
    let kept: std::collections::BTreeSet<_> = after.assignments.iter().map(key).collect();
    let moved: Vec<_> = before
        .assignments
        .iter()
        .filter(|a| a.server != victim && !kept.contains(&key(a)))
        .collect();
    let on_victim = before
        .assignments
        .iter()
        .filter(|a| a.server == victim)
        .count();
    assert!(
        moved.len() <= on_victim,
        "{} copies moved off healthy servers, {} were on the lost one",
        moved.len(),
        on_victim
    );
    let mut per_server: std::collections::BTreeMap<ServerId, usize> =
        std::collections::BTreeMap::new();
    for a in &before.assignments {
        *per_server.entry(a.server.clone()).or_default() += 1;
    }
    assert!(
        per_server.values().max().unwrap() - per_server.values().min().unwrap() <= 4,
        "{per_server:?}"
    );
}

#[test]
fn a_taken_over_cell_places_its_apps_on_the_guardian_until_it_returns() {
    let mut w = World::new();
    w.f.write(
        &w.mad[0].clone(),
        owner(),
        Action::LevelCreate {
            level: id("prod"),
            name: "Production".into(),
            kind: LevelKind::Production,
            priority: 10,
            servers: None,
            domain_prefix: None,
            resource_share: 100,
        },
    );
    let web = demand("prod", "shop", "web", &["madrid"], 2, 4);
    let before = place(&w.f.state(), std::slice::from_ref(&web));
    assert!(
        before
            .assignments
            .iter()
            .all(|a| a.cell.as_str() == "madrid")
    );
    w.f.write(
        &w.fra[0].clone(),
        owner(),
        Action::GuardianTakeover {
            cell: id("madrid"),
            guardian: id("frankfurt"),
        },
    );
    let state = w.f.state();
    let during = place(&state, std::slice::from_ref(&web));
    assert_eq!(during.assignments.len(), 2);
    assert!(
        during
            .assignments
            .iter()
            .all(|a| a.cell.as_str() == "frankfurt"
                && state.servers[&a.server].cell.as_str() == "frankfurt")
    );
    w.f.write(
        &w.fra[0].clone(),
        owner(),
        Action::GuardianReturn { cell: id("madrid") },
    );
    let after = place(&w.f.state(), std::slice::from_ref(&web));
    assert_eq!(after.assignments, before.assignments);
}
