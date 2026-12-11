mod support;

use celliary_core::*;
use celliary_duty::{Duty, NodeHandle};
use celliary_ops::AlertsConfig;
use celliary_ops::alerts::AlertsDuty;
use celliary_ops::sink::{Sent, SimSink};
use parking_lot::Mutex;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use support::*;

fn id(s: &str) -> ObjectId {
    ObjectId::new(s).unwrap()
}

fn sid(s: &str) -> ServerId {
    ServerId::new(s).unwrap()
}

fn cid(s: &str) -> CellId {
    CellId::new(s).unwrap()
}

pub fn channel(name: &str, kind: ChannelKind, target: &str, min: Severity) -> AlertChannel {
    AlertChannel {
        id: id(name),
        kind,
        name: name.into(),
        target: target.into(),
        secret_ref: None,
        min_severity: min,
        enabled: true,
    }
}

type Sinks = Arc<Mutex<BTreeMap<ServerId, Arc<SimSink>>>>;

fn simulated(cells: &[&str], cfg: AlertsConfig) -> (Arc<Mesh>, Sinks) {
    let sinks: Sinks = Arc::new(Mutex::new(BTreeMap::new()));
    let s2 = sinks.clone();
    let mesh = Mesh::new(Mesh::fixture(cells), true, move |server| {
        let d = Arc::new(AlertsDuty::new(cfg.clone()));
        s2.lock().insert(server.clone(), d.simulated_sink());
        vec![d as Arc<dyn Duty>]
    });
    (mesh, sinks)
}

fn sent(sinks: &Sinks) -> Vec<(ServerId, Sent)> {
    let mut out = Vec::new();
    for (s, sink) in sinks.lock().iter() {
        for x in sink.take() {
            out.push((s.clone(), x));
        }
    }
    out
}

fn raise(mesh: &Mesh, by: &str, alert: &str, cell: &str, severity: Severity) {
    mesh.controller_write(
        by,
        Action::AlertRaise {
            alert: id(alert),
            cell: Some(cid(cell)),
            severity,
            key: format!("{cell}/disk"),
            text: "disk 93% full".into(),
            server: None,
        },
    );
}

fn base_channels(mesh: &Mesh) {
    for ch in [
        channel(
            "hook",
            ChannelKind::Webhook,
            "https://hooks.example.net/x",
            Severity::Warning,
        ),
        channel("tg", ChannelKind::Telegram, "-1001", Severity::Critical),
        channel("sms", ChannelKind::Sms, "", Severity::Info),
        AlertChannel {
            enabled: false,
            ..channel(
                "mail",
                ChannelKind::Email,
                "ops@example.net",
                Severity::Info,
            )
        },
    ] {
        mesh.write_admin(Action::AlertChannelSet { channel: ch });
    }
}

#[tokio::test]
async fn an_alert_goes_once_to_each_channel_it_reaches_and_its_resolution_follows() {
    let (mesh, sinks) = simulated(&["ams", "fra"], AlertsConfig::default());
    base_channels(&mesh);
    raise(&mesh, "ams-a-1", "a1", "ams", Severity::Warning);
    mesh.run(1, 5_000).await;
    let out = sent(&sinks);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].0, sid("ams-a-1"));
    assert_eq!(out[0].1.channel, id("hook"));
    assert!(out[0].1.message.text.contains("disk 93% full"));
    mesh.run(4, 5_000).await;
    assert!(sent(&sinks).is_empty());
    let a = &mesh.state().alerts[&id("a1")];
    assert_eq!(a.deliveries.len(), 1);
    assert!(a.deliveries[0].ok);
    assert!(a.deliveries[0].detail.starts_with("alert"));

    mesh.controller_write("ams-a-1", Action::AlertResolve { alert: id("a1") });
    mesh.run(3, 5_000).await;
    let out = sent(&sinks);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].1.message.event.as_str(), "resolved");
    assert!(out[0].1.message.text.starts_with("RESOLVED"));
    let a = &mesh.state().alerts[&id("a1")];
    assert_eq!(a.deliveries.len(), 2);
    assert!(mesh.state().conflicts.is_empty());
}

#[tokio::test]
async fn a_critical_alert_nobody_acknowledges_calls_the_admin_on_duty() {
    let cfg = AlertsConfig::default();
    let (mesh, sinks) = simulated(&["ams", "fra"], cfg.clone());
    base_channels(&mesh);
    let now = mesh.now();
    mesh.write_admin(Action::OnDutySet {
        shifts: vec![
            DutyShift {
                admin: owner(),
                phone: Some("+15550100".into()),
                from_ms: now - 3_600_000,
                to_ms: now + 86_400_000,
            },
            DutyShift {
                admin: AdminId::new("later").unwrap(),
                phone: Some("+15550199".into()),
                from_ms: now + 86_400_000,
                to_ms: now + 2 * 86_400_000,
            },
        ],
    });
    raise(&mesh, "fra-a-1", "c1", "fra", Severity::Critical);
    raise(&mesh, "fra-a-1", "c2", "fra", Severity::Critical);
    mesh.run(1, 5_000).await;
    let out = sent(&sinks);
    let mut chans: Vec<String> = out.iter().map(|(_, s)| s.channel.to_string()).collect();
    chans.sort();
    assert_eq!(chans, ["hook", "hook", "tg", "tg"]);
    assert!(out.iter().all(|(s, _)| s == &sid("fra-a-1")));

    mesh.write_admin(Action::AlertAck { alert: id("c2") });
    mesh.time.advance(cfg.escalate_after_ms);
    mesh.run(3, 5_000).await;
    let out = sent(&sinks);
    assert_eq!(out.len(), 1, "{out:?}");
    let call = &out[0].1;
    assert_eq!(call.channel, id("sms"));
    assert_eq!(call.to, "+15550100");
    assert_eq!(call.message.event.as_str(), "escalation");
    assert!(call.message.text.contains("not been acknowledged"));
    let c1 = &mesh.state().alerts[&id("c1")];
    assert!(
        c1.deliveries
            .iter()
            .any(|d| d.channel == id("sms") && d.detail.starts_with("escalation to owner"))
    );
}

#[tokio::test]
async fn escalation_without_a_phone_is_reported_not_sent() {
    let cfg = AlertsConfig::default();
    let (mesh, sinks) = simulated(&["ams"], cfg.clone());
    base_channels(&mesh);
    raise(&mesh, "ams-a-1", "c1", "ams", Severity::Critical);
    mesh.run(1, 5_000).await;
    sent(&sinks);
    mesh.time.advance(cfg.escalate_after_ms);
    mesh.run(1, 5_000).await;
    assert!(sent(&sinks).is_empty());
    let errors = mesh.errors("ams-a-1");
    assert!(
        errors.iter().any(|e| e.contains("no admin on duty")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn the_responsible_cell_speaks_for_a_silent_cell() {
    let (mesh, sinks) = simulated(&["ams", "fra", "par"], AlertsConfig::default());
    base_channels(&mesh);
    raise(&mesh, "fra-a-1", "f1", "fra", Severity::Critical);
    let state = mesh.state();
    let responsible = celliary_cell::responsible_for(&state, &cid("fra")).unwrap();
    let by = state
        .cell_servers(&responsible)
        .filter(|s| s.has(Role::Voter))
        .map(|s| s.id.clone())
        .min()
        .unwrap();
    for s in [
        "fra-a-1", "fra-a-2", "fra-b-1", "fra-b-2", "fra-c-1", "fra-c-2",
    ] {
        mesh.set_down(s, true);
    }
    *mesh.unreachable.write() = vec![(cid("fra"), Some(mesh.now()))];
    mesh.controller_write(
        by.as_str(),
        Action::AlertRaise {
            alert: id("silent"),
            cell: Some(responsible.clone()),
            severity: Severity::Critical,
            key: "fra/silent".into(),
            text: "cell fra has been silent for 5 min".into(),
            server: None,
        },
    );
    mesh.run(2, 5_000).await;
    let out = sent(&sinks);
    assert_eq!(out.len(), 4, "{out:?}");
    assert!(out.iter().all(|(s, _)| s == &by));
    let mut alerts: Vec<String> = out.iter().map(|(_, x)| x.message.id.clone()).collect();
    alerts.sort();
    alerts.dedup();
    assert_eq!(alerts, ["f1", "silent"]);
}

#[tokio::test]
async fn drills_are_announced_in_chat_and_reported_once() {
    let cfg = AlertsConfig::default();
    let (mesh, sinks) = simulated(&["ams", "fra"], cfg.clone());
    base_channels(&mesh);
    mesh.write_admin(Action::AlertChannelSet {
        channel: channel(
            "bot",
            ChannelKind::Messenger,
            "https://bot.example.net/hook",
            Severity::Critical,
        ),
    });
    let at = mesh.now() + 2 * 86_400_000;
    mesh.write_admin(Action::DrillSchedule {
        drill: id("d1"),
        kind: DrillKind::KillServer {
            server: sid("fra-b-2"),
        },
        at_ms: at,
    });
    mesh.run(2, 5_000).await;
    assert!(sent(&sinks).is_empty(), "announced too early");
    mesh.time.set(at - cfg.drill_notice_ms + 1);
    mesh.run(3, 5_000).await;
    let out = sent(&sinks);
    let mut chans: Vec<String> = out.iter().map(|(_, s)| s.channel.to_string()).collect();
    chans.sort();
    assert_eq!(chans, ["bot", "tg"]);
    assert!(out.iter().all(|(s, x)| s == &sid("fra-a-1")
        && x.message.event.as_str() == "drill_announce"
        && x.message.text.contains("fra-b-2")));
    let state = mesh.state();
    let notices = &state.drills[&id("d1")].notices;
    assert!(
        notices
            .iter()
            .any(|n| n.event == "drill_announce" && n.channel == id("tg") && n.ok),
        "{notices:?}"
    );
    assert!(
        !state
            .notes
            .iter()
            .any(|(_, _, t)| t.starts_with("ops: drill")),
        "drill notices are their own entries, not notes"
    );

    mesh.time.set(at + 60_000);
    mesh.controller_write(
        "fra-a-1",
        Action::DrillUpdate {
            drill: id("d1"),
            state: DrillState::Done {
                report: "fra-b-2 stopped; its 4 instances moved in 41 s".into(),
            },
        },
    );
    mesh.run(3, 5_000).await;
    let out = sent(&sinks);
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(out.iter().all(
        |(_, x)| x.message.event.as_str() == "drill_report" && x.message.text.contains("41 s")
    ));
}

#[tokio::test]
async fn channel_credentials_reach_every_voter_and_never_the_journal() {
    let mesh = Mesh::new(Mesh::fixture(&["ams", "fra"]), false, |_| {
        vec![Arc::new(AlertsDuty::new(AlertsConfig::default())) as Arc<dyn Duty>]
    });
    mesh.write_admin(Action::AlertChannelSet {
        channel: channel("tg", ChannelKind::Telegram, "-1001", Severity::Warning),
    });
    let token = format!("7000000:{}", test_token());
    let duty = mesh.duty("ams-a-1", "ops-alerts");
    let node = mesh.node("ams-a-1");
    let r = duty
        .local(
            node.as_ref(),
            "secret_set",
            json!({ "channel": "tg", "version": "v1", "fields": { "token": token } }),
        )
        .await
        .unwrap();
    assert_eq!(r["secret_ref"], "ops/channels/tg#v1");
    assert_eq!(r["stored"].as_array().unwrap().len(), 6, "{r}");
    assert!(r["failed"].as_array().unwrap().is_empty());
    let bad = duty
        .local(
            node.as_ref(),
            "secret_set",
            json!({ "channel": "tg", "version": "v1", "fields": { "token": "x", "password": "y" } }),
        )
        .await;
    assert!(bad.is_err());
    let mut ch = mesh.state().channels[&id("tg")].clone();
    ch.secret_ref = Some("ops/channels/tg#v1".into());
    mesh.write_admin(Action::AlertChannelSet {
        channel: ch.clone(),
    });
    for s in [
        "ams-a-1", "ams-b-1", "ams-c-1", "fra-a-1", "fra-b-1", "fra-c-1",
    ] {
        let n = mesh.node(s);
        let held = n
            .secrets()
            .unwrap()
            .read("ops/channels/tg")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(held["token"], token, "{s}");
        assert_eq!(held["_version"], "v1");
    }
    assert!(
        mesh.node("ams-a-2")
            .secrets()
            .unwrap()
            .read("ops/channels/tg")
            .await
            .unwrap()
            .is_none()
    );

    mesh.set_down("fra-b-1", true);
    let token2 = format!("7000001:{}", test_token());
    let r = duty
        .local(
            node.as_ref(),
            "secret_set",
            json!({ "channel": "tg", "version": "v2", "fields": { "token": token2 } }),
        )
        .await
        .unwrap();
    assert_eq!(r["failed"][0]["server"], "fra-b-1");
    ch.secret_ref = Some("ops/channels/tg#v2".into());
    mesh.write_admin(Action::AlertChannelSet { channel: ch });
    mesh.set_down("fra-b-1", false);
    mesh.sync();
    mesh.run(1, 5_000).await;
    let held = mesh
        .node("fra-b-1")
        .secrets()
        .unwrap()
        .read("ops/channels/tg")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held["token"], token2);
    assert_eq!(held["_version"], "v2");

    let status = mesh
        .duty("fra-b-1", "ops-alerts")
        .local(mesh.node("fra-b-1").as_ref(), "secret_status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["channels"][0]["secret"], "set");

    let journal =
        serde_json::to_string(&mesh.node("ams-a-1").journal.store().load_entries().unwrap())
            .unwrap();
    assert!(!journal.contains(&token));
    assert!(!journal.contains(&token2));

    let worker = mesh.state().servers[&sid("ams-a-2")].clone();
    let put = celliary_ops::secrets::seal_for(
        &mesh.state().servers[&sid("ams-b-1")].public_key,
        &id("tg"),
        "v3",
        &BTreeMap::from([("token".to_string(), "1:x".to_string())]),
    )
    .unwrap();
    let refused = mesh
        .duty("ams-b-1", "ops-alerts")
        .handle(
            mesh.node("ams-b-1").as_ref(),
            &worker,
            "secret_put",
            &serde_json::to_vec(&put).unwrap(),
        )
        .await;
    assert!(refused.is_err());
}

fn test_token() -> String {
    celliary_core::crypto::KeyPair::generate()
        .public_b64()
        .replace(['-', '_', '='], "")
}
