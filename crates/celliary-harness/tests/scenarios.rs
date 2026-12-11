use celliary_core::*;
use celliary_harness::*;

fn running_versions(sim: &Sim) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (id, n) in &sim.nodes {
        for (spec, _) in n.runner.units.lock().values() {
            if let Some(v) = spec.labels.get("celliary.version") {
                out.push((id.to_string(), v.clone()));
            }
        }
    }
    out
}

async fn comb_with_shop(cells: &[CellSpec]) -> Sim {
    let sim = Sim::build(cells, false);
    assert!(
        sim.until(60_000, 1_000, |s| s.converged()
            && s.state_of("madrid-a-1").servers.len() == 6 * cells.len())
            .await
    );
    sim.write("madrid-a-1", level("prod")).unwrap();
    sim.write("madrid-a-1", deploy("prod", SHOP, "1")).unwrap();
    assert!(
        sim.until(60_000, 1_000, |s| running_versions(s).len() == 2)
            .await,
        "{:?}",
        sim.running()
    );
    sim
}

#[tokio::test(start_paused = true)]
async fn new_servers_bootstrap_from_one_seed_and_converge() {
    let sim = Sim::build(&[MADRID, FRANKFURT], false);
    assert!(sim.until(60_000, 1_000, |s| s.converged()).await);
    let a = sim.state_of("madrid-a-1");
    let b = sim.state_of("frankfurt-c-2");
    assert_eq!(a.servers.len(), 12);
    assert_eq!(
        serde_json::to_string(&a.servers).unwrap(),
        serde_json::to_string(&b.servers).unwrap()
    );
    sim.write(
        "frankfurt-b-1",
        Action::Note {
            text: "hello".into(),
        },
    )
    .unwrap();
    assert!(sim.until(10_000, 500, |s| s.converged()).await);
    assert!(
        sim.state_of("madrid-c-2")
            .notes
            .iter()
            .any(|n| n.2 == "hello")
    );
    let controllers: Vec<_> = sim
        .nodes
        .values()
        .filter(|n| n.node.is_controller())
        .map(|n| n.id.to_string())
        .collect();
    assert_eq!(controllers, vec!["frankfurt-a-1", "madrid-a-1"]);
}

#[tokio::test(start_paused = true)]
async fn an_application_is_placed_on_two_sites_and_served_through_envoy_routes() {
    let sim = comb_with_shop(&[MADRID]).await;
    let placed = sim.running();
    let sites: std::collections::BTreeSet<String> = placed
        .keys()
        .map(|s| s.as_str().split('-').nth(1).unwrap().to_string())
        .collect();
    assert_eq!(sites.len(), 2, "{placed:?}");
    sim.run_for(15_000, 1_000).await;
    for id in placed.keys() {
        let report = sim.node("madrid-a-1").node.reports.read()[id].clone();
        assert!(
            report
                .instances
                .iter()
                .any(|i| i.active && i.healthy && i.version == "1"),
            "{report:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_release_goes_canary_then_the_cell_then_waves() {
    let sim = comb_with_shop(&[MADRID]).await;
    sim.write("madrid-a-1", deploy("prod", SHOP, "2")).unwrap();
    let release = ObjectId::generate("rel");
    sim.write(
        "madrid-a-1",
        Action::ReleaseStart {
            release: release.clone(),
            level: LevelId::new("prod").unwrap(),
            app: AppId::new("shop").unwrap(),
            version: "2".into(),
            from_version: Some("1".into()),
        },
    )
    .unwrap();
    let mut saw_canary = false;
    let done = sim
        .until(20 * 60_000, 2_000, |s| {
            let st = s.state_of("madrid-a-1");
            let state = &st.releases[&release].state;
            if matches!(state, ReleaseState::Canary { .. }) {
                let v = running_versions(s);
                if v.iter().any(|(_, v)| v == "2") && v.iter().any(|(_, v)| v == "1") {
                    saw_canary = true;
                }
            }
            matches!(state, ReleaseState::Done)
        })
        .await;
    assert!(done, "{:?}", sim.state_of("madrid-a-1").releases[&release]);
    assert!(saw_canary);
    sim.run_for(30_000, 1_000).await;
    assert!(
        running_versions(&sim).iter().all(|(_, v)| v == "2"),
        "{:?}",
        running_versions(&sim)
    );
}

#[tokio::test(start_paused = true)]
async fn a_failing_release_rolls_back() {
    let sim = comb_with_shop(&[MADRID]).await;
    for n in sim.nodes.values() {
        n.runner.fail_version("2");
    }
    sim.write("madrid-a-1", deploy("prod", SHOP, "2")).unwrap();
    let release = ObjectId::generate("rel");
    sim.write(
        "madrid-a-1",
        Action::ReleaseStart {
            release: release.clone(),
            level: LevelId::new("prod").unwrap(),
            app: AppId::new("shop").unwrap(),
            version: "2".into(),
            from_version: Some("1".into()),
        },
    )
    .unwrap();
    let rolled = sim
        .until(10 * 60_000, 2_000, |s| {
            matches!(
                s.state_of("madrid-a-1").releases[&release].state,
                ReleaseState::RolledBack { .. }
            )
        })
        .await;
    assert!(
        rolled,
        "{:?}",
        sim.state_of("madrid-a-1").releases[&release]
    );
    sim.run_for(30_000, 1_000).await;
    assert!(
        running_versions(&sim).iter().all(|(_, v)| v == "1"),
        "{:?}",
        running_versions(&sim)
    );
}

#[tokio::test(start_paused = true)]
async fn a_dead_server_is_declared_by_its_cell_and_its_work_moves() {
    let sim = comb_with_shop(&[MADRID]).await;
    let victim = sim
        .running()
        .keys()
        .find(|s| s.as_str() != "madrid-a-1")
        .unwrap()
        .clone();
    sim.stop(victim.as_str());
    let moved = sim
        .until(6 * 60_000, 2_000, |s| {
            let st = s.state_of("madrid-a-1");
            matches!(st.servers[&victim].state, ServerState::Dead { .. })
                && s.running()
                    .iter()
                    .filter(|(id, _)| **id != victim)
                    .map(|(_, v)| v.len())
                    .sum::<usize>()
                    == 2
        })
        .await;
    assert!(moved, "{:?}", sim.running());
    sim.start(victim.as_str());
    let back = sim
        .until(5 * 60_000, 2_000, |s| {
            s.state_of("madrid-a-1").servers[&victim].state == ServerState::Active
        })
        .await;
    assert!(back);
}

#[tokio::test(start_paused = true)]
async fn losing_a_whole_site_keeps_the_cell_working_in_danger() {
    let sim = comb_with_shop(&[MADRID]).await;
    sim.stop("madrid-b-1");
    sim.stop("madrid-b-2");
    let ok = sim
        .until(6 * 60_000, 2_000, |s| {
            let st = s.state_of("madrid-a-1");
            let dead = ["madrid-b-1", "madrid-b-2"].iter().all(|id| {
                matches!(
                    st.servers[&ServerId::new(*id).unwrap()].state,
                    ServerState::Dead { .. }
                )
            });
            let alive_copies: usize = s
                .running()
                .iter()
                .filter(|(id, _)| !id.as_str().starts_with("madrid-b"))
                .map(|(_, v)| v.len())
                .sum();
            dead && alive_copies == 2
        })
        .await;
    assert!(ok, "{:?}", sim.running());
    sim.run_for(40_000, 2_000).await;
    let st = sim.state_of("madrid-a-1");
    let alerts: Vec<_> = st.active_alerts().map(|a| a.key.clone()).collect();
    assert!(
        alerts.iter().any(|k| k.starts_with("madrid/")),
        "{alerts:?}"
    );
    sim.write(
        "madrid-c-1",
        Action::Note {
            text: "still writable".into(),
        },
    )
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_split_shows_on_both_sides_and_merges_with_conflicts_listed() {
    let sim = Sim::build(&[MADRID, FRANKFURT], true);
    sim.run_for(10_000, 1_000).await;
    let (mad, fra) = (sim.cell("madrid"), sim.cell("frankfurt"));
    sim.net.cut(&mad, &fra);
    sim.run_for(30_000, 1_000).await;
    let view = sim
        .node("madrid-a-1")
        .node
        .journal
        .split_view(sim.node("madrid-a-1").clock.now_ms());
    assert!(view.split);
    assert_eq!(view.unreachable[0].cell, fra);
    let claim = |cell: &str| Action::NameClaim {
        name: "alice".into(),
        unit: format!("u-{cell}"),
        cell: CellId::new(cell).unwrap(),
    };
    assert!(matches!(
        sim.write("madrid-a-1", claim("madrid")),
        Err(celliary_journal::WriteError::SplitConfirmationNeeded(_))
    ));
    let mut d = celliary_core::action::Draft::new(claim("madrid"));
    d.split_confirmed = true;
    sim.write_draft("madrid-a-1", d).unwrap();
    let mut d = celliary_core::action::Draft::new(claim("frankfurt"));
    d.split_confirmed = true;
    sim.write_draft("frankfurt-a-1", d).unwrap();
    sim.run_for(5_000, 1_000).await;
    assert!(!sim.converged());
    sim.net.heal_all();
    assert!(sim.until(60_000, 1_000, |s| s.converged()).await);
    let a = sim.state_of("madrid-b-2");
    let b = sim.state_of("frankfurt-c-1");
    assert_eq!(a.names, b.names);
    assert!(
        a.conflicts.iter().any(|c| c.key.contains("alice")),
        "{:?}",
        a.conflicts
    );
    let view = sim
        .node("madrid-a-1")
        .node
        .journal
        .split_view(sim.node("madrid-a-1").clock.now_ms());
    assert!(!view.split);
}

#[tokio::test(start_paused = true)]
async fn a_drifting_clock_is_repaired_or_quarantined_and_comes_back() {
    let sim = Sim::build(&[MADRID], true);
    sim.run_for(15_000, 1_000).await;
    let bad = sim.node("madrid-c-2");
    bad.clock.set_skew(5_000);
    let quarantined = sim
        .until(5 * 60_000, 5_000, |s| matches!(&s.state_of("madrid-a-1").servers[&bad.id].state, ServerState::Quarantined { reason, .. } if reason.starts_with("clock")))
        .await;
    assert!(quarantined);
    assert!(
        bad.runner
            .commands
            .lock()
            .iter()
            .any(|c| c == "chronyc makestep")
    );
    assert!(
        bad.node
            .journal
            .write(
                celliary_core::action::Draft::new(Action::Note { text: "x".into() }),
                Author::Node(bad.id.clone()),
                bad.clock.now_ms()
            )
            .is_err()
    );
    let clock = bad.clock.clone();
    bad.runner
        .set_hook(std::sync::Arc::new(move |program, args| {
            if program == "chronyc" && args == ["makestep"] {
                clock.set_skew(0);
            }
            Ok(String::new())
        }));
    let released = sim
        .until(20 * 60_000, 5_000, |s| {
            s.state_of("madrid-a-1").servers[&bad.id].state == ServerState::Active
        })
        .await;
    assert!(released);
    sim.run_for(15_000, 5_000).await;
    assert_eq!(bad.node.clock_report().state, ClockState::Good);
    bad.node
        .journal
        .write(
            celliary_core::action::Draft::new(Action::Note {
                text: "back".into(),
            }),
            Author::Node(bad.id.clone()),
            bad.clock.now_ms(),
        )
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_panel_of_one_cell_reads_live_data_of_another() {
    let sim = Sim::build(&[MADRID, FRANKFURT], true);
    sim.run_for(15_000, 1_000).await;
    let remote = celliary_agent::NodeRemote(sim.node("madrid-b-2").node.clone());
    let reports = celliary_panel::RemoteLive::reports_of(&remote, &sim.cell("frankfurt"))
        .await
        .unwrap();
    assert_eq!(reports.len(), 6);
    let fra = sim.node("frankfurt-a-1").node.reports.read()
        [&ServerId::new("frankfurt-a-1").unwrap()]
        .clone();
    assert!(fra.cell_rtt_ms.contains_key(&sim.cell("madrid")));
}

#[tokio::test(start_paused = true)]
async fn a_cell_whose_clocks_all_drift_is_taken_out_and_let_back() {
    let sim = Sim::build(&[MADRID, FRANKFURT], true);
    sim.run_for(15_000, 1_000).await;
    let mad = sim.cell("madrid");
    for n in sim.nodes.values().filter(|n| n.cell == mad) {
        n.clock.set_skew(3_000);
    }
    let out = sim
        .until(5 * 60_000, 5_000, |s| {
            s.state_of("frankfurt-b-1").cells[&mad]
                .quarantined
                .as_deref()
                .is_some_and(|r| r.starts_with("clock"))
        })
        .await;
    assert!(out);
    sim.run_for(20_000, 5_000).await;
    let refused = sim.write(
        "madrid-a-1",
        Action::SettingSet {
            key: "x".into(),
            value: serde_json::json!(1),
        },
    );
    assert!(
        matches!(refused, Err(celliary_journal::WriteError::Rejected(r)) if r.contains("quarantined"))
    );
    sim.write(
        "madrid-a-1",
        Action::Note {
            text: "still here".into(),
        },
    )
    .unwrap();
    sim.run_for(20_000, 5_000).await;
    assert!(
        sim.state_of("frankfurt-b-1")
            .notes
            .iter()
            .any(|n| n.2 == "still here")
    );
    for n in sim.nodes.values().filter(|n| n.cell == mad) {
        n.clock.set_skew(0);
    }
    let back = sim
        .until(20 * 60_000, 10_000, |s| {
            s.state_of("frankfurt-b-1").cells[&mad]
                .quarantined
                .is_none()
        })
        .await;
    assert!(back);
}

#[tokio::test(start_paused = true)]
async fn a_silent_cell_raises_an_outage_alert_and_its_guardian_takes_over_with_confirmation() {
    let sim = Sim::build(&[MADRID, FRANKFURT, VIRGINIA], true);
    let (mad, fra) = (sim.cell("madrid"), sim.cell("frankfurt"));
    sim.write(
        "frankfurt-a-1",
        Action::CellSetGuardians {
            cell: mad.clone(),
            guardians: vec![Guardian {
                cell: fra.clone(),
                mode: GuardianMode::Hot,
            }],
        },
    )
    .unwrap();
    sim.run_for(15_000, 1_000).await;
    for n in sim.nodes.values().filter(|n| n.cell == mad) {
        sim.stop(n.id.as_str());
    }
    let alerted = sim
        .until(10 * 60_000, 5_000, |s| {
            s.state_of("virginia-a-1")
                .active_alerts()
                .any(|a| a.key == "madrid/silent" && a.severity == Severity::Critical)
        })
        .await;
    assert!(alerted);
    let takeover = Action::GuardianTakeover {
        cell: mad.clone(),
        guardian: fra.clone(),
    };
    assert!(matches!(
        sim.write("frankfurt-a-1", takeover.clone()),
        Err(celliary_journal::WriteError::SplitConfirmationNeeded(_))
    ));
    let mut d = celliary_core::action::Draft::new(takeover);
    d.split_confirmed = true;
    sim.write_draft("frankfurt-a-1", d).unwrap();
    sim.run_for(10_000, 1_000).await;
    assert!(
        sim.state_of("virginia-c-2")
            .takeovers
            .iter()
            .any(|t| t.cell == mad && t.guardian == fra)
    );
}

#[tokio::test(start_paused = true)]
async fn agents_move_to_openziti_and_fall_back_while_a_server_cannot_use_it() {
    let mut on = settings();
    on.overlay = true;
    let sim = Sim::build_with(&[MADRID, FRANKFURT], false, on);
    assert!(
        sim.until(60_000, 1_000, |s| s.converged()
            && s.state_of("madrid-a-1").servers.len() == 12)
            .await
    );
    assert!(sim.nodes.values().all(|n| !n.node.on_overlay()));
    let first = &sim.node("madrid-a-1").node;
    let direct = first
        .firewall_input(&sim.state_of("madrid-a-1"), first.now())
        .unwrap();
    assert!(!direct.overlay);
    sim.enrol_in_overlay();
    assert!(
        sim.until(60_000, 1_000, |s| s.converged()
            && s.state_of("madrid-a-1").servers.values().all(|i| i.overlay))
            .await
    );
    sim.run_for(5_000, 1_000).await;
    assert!(sim.nodes.values().all(|n| n.node.on_overlay()));
    let before = sim
        .net
        .overlay_calls
        .load(std::sync::atomic::Ordering::Relaxed);
    sim.run_for(10_000, 1_000).await;
    let after = sim
        .net
        .overlay_calls
        .load(std::sync::atomic::Ordering::Relaxed);
    assert!(after > before + 100, "{before} {after}");
    let a = sim.node("madrid-a-1");
    let fw = a
        .node
        .firewall_input(&sim.state_of("madrid-a-1"), a.node.now())
        .unwrap();
    assert!(fw.overlay && fw.bootstrap_peers.is_empty());

    let lost = sim.overlay_endpoint("madrid-b-1");
    sim.net.set_down(&lost, true);
    sim.run_for(90_000, 1_000).await;
    assert!(!sim.node("madrid-b-1").node.on_overlay());
    assert!(
        a.node
            .overlay_fallbacks()
            .contains(&ServerId::new("madrid-b-1").unwrap())
    );
    let fw = a
        .node
        .firewall_input(&sim.state_of("madrid-a-1"), a.node.now())
        .unwrap();
    let b_ip = celliary_net::server_ip(
        &sim.state_of("madrid-a-1").servers[&ServerId::new("madrid-b-1").unwrap()],
    )
    .unwrap();
    assert!(fw.overlay && fw.bootstrap_peers.contains(&b_ip));
    let b = sim.node("madrid-b-1");
    assert!(
        !b.node
            .firewall_input(&sim.state_of("madrid-b-1"), b.node.now())
            .unwrap()
            .overlay
    );
    sim.write(
        "madrid-b-1",
        Action::Note {
            text: "still here".into(),
        },
    )
    .unwrap();
    assert!(sim.until(20_000, 1_000, |s| s.converged()).await);
    assert!(
        sim.state_of("frankfurt-c-2")
            .notes
            .iter()
            .any(|n| n.2 == "still here")
    );

    sim.net.set_down(&lost, false);
    sim.run_for(30_000, 1_000).await;
    assert!(sim.node("madrid-b-1").node.on_overlay());
    assert!(a.node.overlay_fallbacks().is_empty());
}

#[tokio::test(start_paused = true)]
async fn every_server_runs_envoy_with_its_bootstrap() {
    let sim = Sim::build(&[MADRID], true);
    assert!(sim.until(60_000, 1_000, |s| s.converged()).await);
    sim.run_for(5_000, 1_000).await;
    for n in sim.nodes.values() {
        let names = n.runner.names();
        assert!(
            names.iter().any(|x| x == celliary_agent::node::ENVOY_UNIT),
            "{}: {names:?}",
            n.id
        );
        let files = n.runner.files.lock();
        let bootstrap = files
            .iter()
            .find(|(p, _)| p.ends_with("envoy.json"))
            .map(|(_, c)| c.clone())
            .expect("bootstrap written");
        assert!(
            bootstrap.contains("/etc/celliary-envoy/lds.json"),
            "{bootstrap}"
        );
    }
}

#[tokio::test(start_paused = true)]
#[ignore = "writes the Quadlet units of a small comb to CELLIARY_QUADLET_SAMPLE_DIR for a real Quadlet dry run"]
async fn write_sample_quadlet_units() {
    let Some(dir) = std::env::var_os("CELLIARY_QUADLET_SAMPLE_DIR").map(std::path::PathBuf::from)
    else {
        return;
    };
    let sim = comb_with_shop(&[MADRID]).await;
    std::fs::create_dir_all(&dir).unwrap();
    for n in sim.nodes.values() {
        for (spec, _) in n.runner.units.lock().values() {
            std::fs::write(dir.join(format!("{}.container", spec.name)), &spec.unit).unwrap();
        }
    }
}
