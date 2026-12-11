mod sample_chat;

use celliary_core::action::Draft;
use celliary_core::*;
use celliary_harness::*;
use celliary_sdk::cellmap::{EntryChooser, Pins, verify};
use celliary_sdk::client::{Client, ClientError, Env, RouterTransport};
use celliary_sdk::core::PlaceKind;
use celliary_sdk::duty::{Config, duties};
use celliary_sdk::ids::Recipient;
use celliary_sdk::relocation::RelState;
use sample_chat::*;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn chat_manifest(cells: &[CellSpec]) -> String {
    let list: Vec<String> = cells.iter().map(|c| format!("\"{}\"", c.id)).collect();
    format!(
        r#"
[app]
name = "chat"
cells = [{}]

[component.web]
image = "registry.example/chat@sha256:01"
ports = {{ http = 8080 }}
health = {{ http = "/ready" }}

[component.web.unit]
kind = "room"
key = "header:x-room"

[component.web.scale]
min = 2
max = 2
"#,
        list.join(", ")
    )
}

fn cfg() -> Config {
    Config {
        tick_ms: 1_000,
        lease_ms: 5_000,
        ..Config::default()
    }
}

fn chat_server(sim: &Sim, cell: &str) -> Option<String> {
    sim.nodes
        .values()
        .filter(|n| n.cell.as_str() == cell)
        .find(|n| {
            n.runner.units.lock().values().any(|(s, _)| {
                s.unit.contains("CELLIARY_APP=chat") && s.unit.contains("CELLIARY_APP_TOKEN=")
            })
        })
        .map(|n| n.id.to_string())
}

fn env_on(sim: &Sim, server: &str) -> Env {
    let files = sim.unit_files(server);
    let unit = files
        .iter()
        .find(|u| u.contains("CELLIARY_APP=chat"))
        .expect("the chat app runs here");
    Env::from_unit_lines(unit.lines()).expect("the agent injected the environment")
}

fn client_on(sim: &Sim, server: &str) -> Client {
    Client::new(
        env_on(sim, server),
        Arc::new(RouterTransport::new(sim.app_router(server))),
    )
}

async fn comb(cells: &[CellSpec]) -> Sim {
    let c = cfg();
    let sim = Sim::build_full(cells, false, settings(), &move |_, _| duties(&c));
    assert!(
        sim.until(60_000, 1_000, |s| s.converged()
            && s.state_of("madrid-a-1").servers.len() == 6 * cells.len())
            .await
    );
    sim.write("madrid-a-1", level("prod")).unwrap();
    sim.write("madrid-a-1", deploy("prod", &chat_manifest(cells), "1"))
        .unwrap();
    let ids: Vec<&str> = cells.iter().map(|c| c.id).collect();
    assert!(
        sim.until(120_000, 1_000, |s| ids
            .iter()
            .all(|c| chat_server(s, c).is_some()))
            .await,
        "{:?}",
        sim.running()
    );
    sim
}

async fn drive(
    sim: &Sim,
    apps: &[&Arc<ChatApp>],
    max_ms: u64,
    mut done: impl FnMut(&Sim) -> bool,
) -> bool {
    let workers: Vec<_> = apps.iter().map(|a| a.worker()).collect();
    let end = tokio::time::Instant::now() + Duration::from_millis(max_ms);
    while tokio::time::Instant::now() < end {
        sim.round().await;
        for w in &workers {
            let _ = w.step().await;
        }
        if done(sim) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

fn home(sim: &Sim, at: &str, unit: &str) -> Option<(String, u64)> {
    sim.state_of(at)
        .units
        .get(&format!("prod/chat/{unit}"))
        .map(|u| (u.cell.to_string(), u.epoch))
}

fn cell_create_entries(sim: &Sim) -> Vec<Entry> {
    sim.node("madrid-a-1").node.journal.page(None, 10_000, |e| {
        matches!(e.action, Action::CellCreate { .. })
    })
}

#[tokio::test(start_paused = true)]
async fn the_duty_runs_everywhere_and_serves_applications() {
    let sim = comb(&[MADRID, FRANKFURT]).await;
    for n in sim.nodes.values() {
        let q = n.node.duty_local("sdk", "queues", json!({})).await.unwrap();
        assert_eq!(q["server"], json!(n.id));
    }
    let ms = chat_server(&sim, "madrid").unwrap();
    let fs = chat_server(&sim, "frankfurt").unwrap();
    let mad = client_on(&sim, &ms);
    let fra = client_on(&sim, &fs);
    let me = mad.whoami().await.unwrap();
    assert_eq!(
        (me.level.as_str(), me.app.as_str(), me.cell.as_str()),
        ("prod", "chat", "madrid")
    );

    let roaming = Client::new(
        env_on(&sim, &ms),
        Arc::new(RouterTransport::new(sim.app_router(&fs))),
    );
    let there = roaming.whoami().await.unwrap();
    assert_eq!(there.server.as_str(), fs);
    assert_eq!(there.issuer.as_str(), ms);
    let mut forged = env_on(&sim, &ms);
    forged.token = forged.token.replace("chat", "shop");
    let bad = Client::new(forged, Arc::new(RouterTransport::new(sim.app_router(&ms))));
    match bad.whoami().await {
        Err(ClientError::Api { status: 401, .. }) => {}
        other => panic!("{other:?}"),
    }

    let r1 = room("r1");
    let made = mad.create(&r1).await.unwrap();
    assert_eq!(made.place, PlaceKind::Here);
    let epoch = made.home.unwrap().epoch;
    assert!(matches!(
        mad.create(&r1).await,
        Err(ClientError::Exists { .. })
    ));
    assert_eq!(mad.guard(&r1, epoch).await.unwrap(), epoch);
    assert!(matches!(
        mad.guard(&r1, epoch - 1).await,
        Err(ClientError::Moved { .. })
    ));
    assert!(matches!(
        mad.guard(&r1, epoch + 1).await,
        Err(ClientError::Behind { .. })
    ));
    assert!(
        sim.until(10_000, 500, |s| home(s, &fs, "room/r1").is_some())
            .await
    );
    let seen = fra.unit(&r1).await.unwrap();
    assert_eq!(seen.place, PlaceKind::Elsewhere);
    match fra.guard(&r1, epoch).await {
        Err(ClientError::Moved { home }) => assert_eq!(home.cell.as_str(), "madrid"),
        other => panic!("{other:?}"),
    }
    match fra.failover(&r1).await {
        Err(ClientError::Api { status: 403, .. }) => {}
        other => panic!("{other:?}"),
    }

    let a1 = account("a1");
    let a2 = account("a2");
    mad.create(&a1).await.unwrap();
    fra.create(&a2).await.unwrap();
    assert!(sim.until(10_000, 500, |s| s.converged()).await);
    assert_eq!(mad.claim("user", "ann", &a1).await.unwrap().state, "held");
    assert!(sim.until(10_000, 500, |s| s.converged()).await);
    match fra.claim("user", "ann", &a2).await {
        Err(ClientError::Taken { holder }) => assert_eq!(holder.unit, "a1"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        fra.release("user", "ann", &a2).await,
        Err(ClientError::Taken { .. })
    ));
    assert_eq!(fra.name("user", "ann").await.unwrap().holder.unit, "a1");
    mad.release("user", "ann", &a1).await.unwrap();
    assert!(sim.until(10_000, 500, |s| s.converged()).await);
    assert!(matches!(
        fra.name("user", "ann").await,
        Err(ClientError::Api { status: 404, .. })
    ));
    assert_eq!(fra.claim("user", "ann", &a2).await.unwrap().state, "held");

    let added = sim
        .node(&ms)
        .node
        .duty_local(
            "sdk",
            "root_proofs",
            json!({ "proofs": cell_create_entries(&sim) }),
        )
        .await
        .unwrap();
    assert!(added["added"].as_u64().unwrap() <= 2);
    let map = mad.cellmap().await.unwrap();
    let mut pins = Pins::default();
    let now = sim.node(&ms).clock.now_ms();
    let root = sim.root.public_b64();
    let trusted = verify(&map, &root, &mut pins, now).unwrap();
    for c in ["madrid", "frankfurt"] {
        let cell = trusted.cell(&CellId::new(c).unwrap()).unwrap();
        assert!(cell.problem.is_none(), "{c}: {:?}", cell.problem);
        assert!(!cell.entries.is_empty());
    }
    let mut chooser = EntryChooser::new();
    let first = trusted.entries().next().unwrap().address.clone();
    chooser.observe(&first, Duration::from_millis(5));
    assert_eq!(chooser.choose(&trusted, now).unwrap().address, first);
    assert!(pins.voters.contains_key(&CellId::new("madrid").unwrap()));
    let mut tampered = map.clone();
    tampered.cells[0].proof = None;
    assert!(verify(&tampered, &root, &mut pins, now).is_err());
}

#[tokio::test(start_paused = true)]
async fn a_sample_app_moves_rooms_between_cells_and_hands_off_exactly_once() {
    let sim = comb(&[MADRID, FRANKFURT]).await;
    let ms = chat_server(&sim, "madrid").unwrap();
    let fs = chat_server(&sim, "frankfurt").unwrap();
    let mad = ChatApp::new("madrid", client_on(&sim, &ms));
    let fra = ChatApp::new("frankfurt", client_on(&sim, &fs));
    let e0 = mad.create_room("r1", &["ann", "bob"]).await.unwrap();
    assert_eq!(mad.post("r1", "m1", "hello").await.unwrap(), "local");
    assert_eq!(mad.post("r1", "m2", "again").await.unwrap(), "local");
    assert!(
        sim.until(10_000, 500, |s| home(s, &fs, "room/r1").is_some())
            .await
    );

    let rel = mad
        .client
        .relocate(&room("r1"), &CellId::new("frankfurt").unwrap())
        .await
        .unwrap();
    assert!(rel.new_epoch > e0);
    let moved = drive(&sim, &[&mad, &fra], 60_000, |s| {
        home(s, &fs, "room/r1").is_some_and(|(c, _)| c == "frankfurt") && fra.holds("r1").is_some()
    })
    .await;
    if !moved {
        let r = mad.client.relocation(&rel.id).await;
        let q = sim
            .node(&ms)
            .node
            .duty_local("sdk", "cell_queues", json!({}))
            .await;
        panic!(
            "{r:?}
{q:?}
{:?} {:?}",
            mad.log.lock(),
            fra.log.lock()
        );
    }
    assert_eq!(fra.messages("r1"), ["m1", "m2"]);
    let mut done = false;
    for _ in 0..40 {
        sim.round().await;
        if mad.client.relocation(&rel.id).await.unwrap().state == RelState::Done {
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(done);
    let q = sim
        .node(&ms)
        .node
        .duty_local("sdk", "queues", json!({}))
        .await
        .unwrap();
    assert_eq!(q["fences"], json!([]));
    assert_eq!(
        home(&sim, &ms, "room/r1"),
        Some(("frankfurt".into(), rel.new_epoch))
    );

    assert_eq!(
        mad.post("r1", "m3", "from madrid").await.unwrap(),
        "handed off"
    );
    assert!(mad.holds("r1").is_none());
    let again = mad
        .client
        .handoff(
            &Recipient::Unit(room("r1")),
            "msg/m3",
            json!({ "id": "m3", "text": "from madrid" }),
        )
        .await
        .unwrap();
    assert!(again.duplicate);
    assert!(
        drive(&sim, &[&mad, &fra], 30_000, |_| fra
            .messages("r1")
            .contains(&"m3".to_string()))
        .await
    );
    drive(&sim, &[&mad, &fra], 10_000, |_| false).await;
    assert_eq!(fra.messages("r1"), ["m1", "m2", "m3"]);

    let back = fra
        .client
        .relocate(&room("r1"), &CellId::new("madrid").unwrap())
        .await
        .unwrap();
    let returned = drive(&sim, &[&mad, &fra], 60_000, |s| {
        home(s, &ms, "room/r1").is_some_and(|(c, _)| c == "madrid") && mad.holds("r1").is_some()
    })
    .await;
    assert!(returned);
    assert_eq!(mad.messages("r1"), ["m1", "m2", "m3"]);
    assert!(back.new_epoch > rel.new_epoch);
    let aborted = mad
        .client
        .relocate(&room("r1"), &CellId::new("frankfurt").unwrap())
        .await
        .unwrap();
    let after = mad.client.abort(&aborted.id).await.unwrap();
    assert!(matches!(
        after.state,
        RelState::Aborting | RelState::Aborted
    ));
    drive(&sim, &[&mad, &fra], 20_000, |_| false).await;
    assert_eq!(
        mad.client.relocation(&aborted.id).await.unwrap().state,
        RelState::Aborted
    );
    assert_eq!(home(&sim, &ms, "room/r1").unwrap().0, "madrid");
    assert_eq!(mad.post("r1", "m4", "still here").await.unwrap(), "local");
}

#[tokio::test(start_paused = true)]
async fn both_sides_fail_over_during_a_split_and_the_merge_follows_the_app_rules() {
    let sim = comb(&[MADRID, FRANKFURT, VIRGINIA]).await;
    let ms = chat_server(&sim, "madrid").unwrap();
    let fs = chat_server(&sim, "frankfurt").unwrap();
    let vs = chat_server(&sim, "virginia").unwrap();
    let mad = ChatApp::new("madrid", client_on(&sim, &ms));
    let fra = ChatApp::new("frankfurt", client_on(&sim, &fs));
    let vir = ChatApp::new("virginia", client_on(&sim, &vs));
    mad.create_room("r1", &["ann", "bob"]).await.unwrap();
    mad.post("r1", "m1", "before").await.unwrap();
    mad.post("r1", "m2", "the split").await.unwrap();
    let snapshot = mad.rooms.lock()["r1"].1.clone();
    fra.client.create(&account("u-fra")).await.unwrap();
    vir.client.create(&account("u-vir")).await.unwrap();
    assert!(sim.until(20_000, 500, |s| s.converged()).await);

    let madrid: Vec<String> = sim
        .nodes
        .values()
        .filter(|n| n.cell.as_str() == "madrid")
        .map(|n| n.id.to_string())
        .collect();
    for id in &madrid {
        sim.stop(id);
    }
    sim.net.cut(&sim.cell("frankfurt"), &sim.cell("virginia"));
    sim.run_for(5_000, 500).await;

    let takeover = |guardian: &str| {
        let mut d = Draft::new(Action::GuardianTakeover {
            cell: sim.cell("madrid"),
            guardian: sim.cell(guardian),
        });
        d.split_confirmed = true;
        d
    };
    sim.write_draft("frankfurt-a-1", takeover("frankfurt"))
        .unwrap();
    assert!(
        drive(&sim, &[&fra, &vir], 30_000, |s| home(s, &fs, "room/r1")
            .is_some_and(|(c, _)| c == "frankfurt"))
        .await
    );
    fra.adopt("r1", snapshot.clone(), &["ann", "bob"])
        .await
        .unwrap();
    assert_eq!(
        fra.post("r1", "f1", "frankfurt side").await.unwrap(),
        "local"
    );
    assert_eq!(
        fra.client
            .claim("user", "ann", &account("u-fra"))
            .await
            .unwrap()
            .cell
            .as_str(),
        "frankfurt"
    );
    sim.run_for(5_000, 500).await;

    sim.write_draft("virginia-a-1", takeover("virginia"))
        .unwrap();
    assert!(
        drive(&sim, &[&fra, &vir], 30_000, |s| home(s, &vs, "room/r1")
            .is_some_and(|(c, _)| c == "virginia"))
        .await
    );
    vir.adopt("r1", snapshot, &["bob", "cid"]).await.unwrap();
    assert_eq!(
        vir.post("r1", "v1", "virginia side").await.unwrap(),
        "local"
    );
    vir.client
        .claim("user", "ann", &account("u-vir"))
        .await
        .unwrap();
    let fra_epoch = home(&sim, &fs, "room/r1").unwrap().1;
    let vir_epoch = home(&sim, &vs, "room/r1").unwrap().1;
    assert!(vir_epoch > fra_epoch);

    sim.net.heal_all();
    let merged = drive(&sim, &[&fra, &vir], 120_000, |_| {
        vir.messages("r1").len() == 4 && fra.holds("r1").is_none() && !fra.notices.lock().is_empty()
    })
    .await;
    assert!(
        merged,
        "vir {:?} {:?}; fra {:?} {:?} {:?}",
        vir.messages("r1"),
        vir.log.lock(),
        fra.messages("r1"),
        fra.log.lock(),
        fra.notices.lock()
    );
    assert_eq!(
        home(&sim, &fs, "room/r1"),
        Some(("virginia".into(), vir_epoch))
    );
    let mut ids = vir.messages("r1");
    ids.sort();
    assert_eq!(ids, ["f1", "m1", "m2", "v1"]);
    assert_eq!(vir.rooms.lock()["r1"].1.rejoin, ["ann"]);
    assert_eq!(
        fra.notices.lock().as_slice(),
        ["u-fra lost user/ann to u-vir"]
    );
    assert_eq!(
        vir.client.name("user", "ann").await.unwrap().holder.unit,
        "u-vir"
    );
    assert!(vir.notices.lock().is_empty());

    for id in &madrid {
        sim.start(id);
    }
    let mut ret = Draft::new(Action::GuardianReturn {
        cell: sim.cell("madrid"),
    });
    ret.split_confirmed = true;
    sim.write_draft("virginia-a-1", ret).unwrap();
    let back = drive(&sim, &[&mad, &fra, &vir], 180_000, |s| {
        home(s, &vs, "room/r1").is_some_and(|(c, _)| c == "madrid")
            && mad.holds("r1").is_some_and(|e| e > vir_epoch)
    })
    .await;
    if !back {
        let q = sim
            .node(&vs)
            .node
            .duty_local("sdk", "cell_queues", json!({}))
            .await;
        let st = sim.state_of(&vs);
        let servers: Vec<_> = st
            .cell_servers(&sim.cell("madrid"))
            .map(|s| (s.id.to_string(), format!("{:?}", s.state)))
            .collect();
        panic!(
            "mad {:?}; vir {:?}
takeovers {:?}
madrid {:?}
home {:?}
{q:?}",
            mad.log.lock(),
            vir.log.lock(),
            st.takeovers,
            servers,
            home(&sim, &vs, "room/r1")
        );
    }
    drive(&sim, &[&mad, &fra, &vir], 10_000, |_| false).await;
    let mut ids = mad.messages("r1");
    ids.sort();
    assert_eq!(ids, ["f1", "m1", "m2", "v1"]);
    assert_eq!(vir.post("r1", "m5", "late").await.unwrap(), "handed off");
    assert!(vir.holds("r1").is_none());
    assert_eq!(mad.post("r1", "m6", "home").await.unwrap(), "local");
    assert!(
        drive(&sim, &[&mad, &fra, &vir], 30_000, |_| mad
            .messages("r1")
            .contains(&"m5".to_string()))
        .await
    );
    assert_eq!(mad.messages("r1").len(), 6);
}

#[tokio::test(start_paused = true)]
#[ignore = "binds 127.0.0.1:23401; run with: cargo test -p celliary-harness --test sdk -- --ignored"]
async fn the_app_api_answers_over_real_http() {
    let sim = comb(&[MADRID, FRANKFURT]).await;
    let ms = chat_server(&sim, "madrid").unwrap();
    let fs = chat_server(&sim, "frankfurt").unwrap();
    tokio::time::resume();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:23401")
        .await
        .expect("port 23401 is free");
    let router = sim.app_router(&ms);
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut env = env_on(&sim, &ms);
    env.agent_url = "http://127.0.0.1:23401".into();
    let client = Client::http(env.clone()).unwrap();
    let me = client.whoami().await.unwrap();
    assert_eq!(me.cell.as_str(), "madrid");
    let raw = curl_get("http://127.0.0.1:23401/app/v1/openapi.json").await;
    assert!(raw.contains("\"/app/v1/handoff\""));
    let mut wrong = env.clone();
    wrong.token = "cat1.prod.chat.madrid-a-1.AAAA".into();
    match Client::http(wrong).unwrap().whoami().await {
        Err(ClientError::Api {
            status: 401, code, ..
        }) => assert_eq!(code, "unauthorized"),
        other => panic!("{other:?}"),
    }
    let r = room("http-room");
    let info = client.create(&r).await.unwrap();
    let epoch = info.home.unwrap().epoch;
    assert_eq!(client.guard(&r, epoch).await.unwrap(), epoch);
    assert!(matches!(
        client.guard(&r, epoch - 1).await,
        Err(ClientError::Moved { .. })
    ));
    let sent = client
        .handoff(
            &Recipient::Unit(r.clone()),
            "msg/h1",
            json!({ "id": "h1", "text": "over http" }),
        )
        .await
        .unwrap();
    assert!(!sent.duplicate);
    let mut got = Vec::new();
    for _ in 0..40 {
        sim.round().await;
        got = client.feed(10).await.unwrap();
        if !got.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].op, "msg/h1");
    let acked = client
        .ack(&[(got[0].server.clone(), got[0].id)])
        .await
        .unwrap();
    assert_eq!(acked, 1);
    let rtt = celliary_sdk::cellmap::probe_tcp("127.0.0.1", 23401, Duration::from_secs(1)).await;
    assert!(rtt.is_some());
    let roaming = Client::new(
        env.clone(),
        Arc::new(RouterTransport::new(sim.app_router(&fs))),
    );
    assert_eq!(roaming.whoami().await.unwrap().server.as_str(), fs);
    server.abort();
}

async fn curl_get(url: &str) -> String {
    let out = tokio::process::Command::new("curl")
        .args(["-s", url])
        .output()
        .await
        .expect("curl runs");
    String::from_utf8_lossy(&out.stdout).to_string()
}
