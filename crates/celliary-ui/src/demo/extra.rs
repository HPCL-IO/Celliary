use super::*;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 3_600_000;
const DAY: u64 = 86_400_000;
const OLD: &str = "0.9.2";
const NEW: &str = "0.10.0";
const REL_STEPS: [&str; 6] = [
    "fencing",
    "exporting",
    "shipping",
    "importing",
    "activated",
    "done",
];

fn h(t: u64) -> Hlc {
    Hlc {
        wall_ms: t,
        counter: 0,
    }
}

fn rs(state: &str) -> ReleaseState {
    ReleaseState {
        state: state.into(),
        ..Default::default()
    }
}

fn hex(seed: u64, n: usize) -> String {
    let mut x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mut out = String::new();
    while out.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push_str(&format!("{x:016x}"));
    }
    out.truncate(n);
    out
}

#[derive(Default)]
pub(super) struct Extra {
    deliveries: Vec<OpsDelivery>,
    channel_secrets: BTreeMap<String, String>,
    relocations: Vec<Value>,
    units: Vec<SdkUnit>,
    names: Vec<SdkName>,
    devices: Vec<String>,
    store_versions: BTreeMap<String, u64>,
    jobs: Vec<(u64, Value)>,
    upgrade_pace: u64,
    vault_at: u64,
}

fn secret_key(level: &str, app: Option<&str>, name: &str) -> String {
    format!("{level}/{}/{name}", app.unwrap_or("-"))
}

fn backup_key(cell: &str, service: &str, repo: &str) -> String {
    format!("{cell}/{service}/{repo}")
}

pub(super) fn seed(w: &mut World) {
    let t = now();
    seed_history(w, t);
    seed_services(w);
    seed_alerts(w, t);
    seed_ops(w, t);
    seed_upgrades(w, t);
    seed_network(w, t);
    seed_secrets(w, t);
    seed_backups(w, t);
    seed_sdk(w, t);
}

fn seed_history(w: &mut World, t: u64) {
    for r in w.state.releases.values_mut() {
        let start = r.started.wall_ms;
        let end = if matches!(r.state.state.as_str(), "done" | "rolled_back") {
            r.updated.wall_ms.max(start + 1)
        } else {
            t.max(start + 1)
        };
        let mut steps: Vec<ReleaseState> = vec![rs("planned")];
        let canary = ReleaseState {
            state: "canary".into(),
            server: Some("mad-a-3".into()),
            ..Default::default()
        };
        let cell = |d: u32| ReleaseState {
            state: "cell".into(),
            cell: Some("madrid".into()),
            done: Some(d),
            total: Some(3),
            ..Default::default()
        };
        let wave = |n: u32, of: u32| ReleaseState {
            state: "wave".into(),
            wave: Some(n),
            of: Some(of),
            ..Default::default()
        };
        match r.state.state.as_str() {
            "canary" => steps.push(r.state.clone()),
            "cell" => {
                steps.push(canary);
                for d in 1..=r.state.done.unwrap_or(1) {
                    steps.push(cell(d));
                }
            }
            "wave" => {
                steps.push(canary);
                for d in 1..=3 {
                    steps.push(cell(d));
                }
                let of = r.state.of.unwrap_or(2);
                for n in 1..=r.state.wave.unwrap_or(1) {
                    steps.push(wave(n, of));
                }
            }
            "done" => {
                steps.push(canary);
                for d in 1..=3 {
                    steps.push(cell(d));
                }
                steps.push(wave(1, 2));
                steps.push(wave(2, 2));
                steps.push(rs("done"));
            }
            "rolled_back" => {
                steps.push(canary);
                steps.push(r.state.clone());
            }
            _ => {}
        }
        let n = steps.len() as u64;
        let last_at = if matches!(r.state.state.as_str(), "done" | "rolled_back") {
            end
        } else {
            r.updated.wall_ms.clamp(start, t)
        };
        r.history = steps
            .into_iter()
            .enumerate()
            .map(|(i, s)| ReleaseStep {
                at: h(if n <= 1 {
                    start
                } else {
                    start + (last_at - start) * i as u64 / (n - 1)
                }),
                state: s,
            })
            .collect();
    }
}

fn svc(name: &str, kind: &str, healthy: bool, role: &str, detail: &str) -> ServiceReport {
    ServiceReport {
        name: name.into(),
        kind: kind.into(),
        healthy,
        role: role.into(),
        detail: detail.into(),
    }
}

fn seed_services(w: &mut World) {
    let levels: Vec<String> = w.state.levels.keys().cloned().collect();
    let mut first_voter: BTreeMap<String, String> = BTreeMap::new();
    let mut first_worker: BTreeMap<String, String> = BTreeMap::new();
    for s in w.state.servers.values() {
        if s.has("voter") {
            first_voter.entry(s.cell.clone()).or_insert(s.id.clone());
        }
        if s.has("worker") && !s.has("voter") && !s.has("entry") {
            first_worker.entry(s.cell.clone()).or_insert(s.id.clone());
        }
    }
    let upgraded = ["madrid", "frankfurt", "helsinki"];
    let servers = w.state.servers.clone();
    for (id, r) in w.reports.iter_mut() {
        let Some(s) = servers.get(id) else {
            continue;
        };
        let ver = if upgraded.contains(&s.cell.as_str()) {
            NEW
        } else {
            OLD
        };
        r.version = ver.into();
        let mut out = vec![svc(
            "celliary",
            "agent",
            true,
            ver,
            &format!("running {ver}"),
        )];
        let lead = first_voter.get(&s.cell) == Some(id);
        if s.has("voter") {
            out.push(svc(
                "etcd",
                "etcd",
                true,
                "member",
                if lead {
                    "leader, 3 members"
                } else {
                    "3 members"
                },
            ));
            for l in &levels {
                if l == "internal" && s.cell != "madrid" {
                    continue;
                }
                let scope = format!("postgresql/{}-{l}", s.cell);
                let lag = id == "fra-c-1" && l == "production";
                out.push(svc(
                    &scope,
                    "postgresql",
                    !lag,
                    if lead { "primary" } else { "replica" },
                    if lag {
                        "streaming, lag 41 s, disk 91% full"
                    } else if lead {
                        "running, timeline 3"
                    } else {
                        "streaming, lag 0 s"
                    },
                ));
            }
            out.push(svc(
                "s3",
                "seaweedfs",
                true,
                "server",
                "master, volume, filer and S3 gateway",
            ));
            let sealed = id == "sao-c-1";
            out.push(svc(
                "openbao",
                "secrets",
                !sealed,
                "voter",
                if sealed {
                    "sealed: 1 of 2 key shares entered"
                } else if lead {
                    "unsealed, active"
                } else {
                    "unsealed, standby"
                },
            ));
            if lead {
                out.push(svc(
                    "greptime",
                    "greptimedb",
                    true,
                    "metasrv+datanode+frontend",
                    "storage on bundled S3",
                ));
                out.push(svc(
                    "alert-delivery",
                    "ops",
                    s.cell == "madrid",
                    "controller",
                    if s.cell == "madrid" {
                        "last round: 4 sent, 0 failed"
                    } else {
                        "standby"
                    },
                ));
            }
        }
        if s.has("worker") && !s.has("voter") {
            out.push(svc("s3", "seaweedfs", true, "volume", "volume server"));
        }
        if first_worker.get(&s.cell) == Some(id) {
            out.push(svc(
                "queue/production",
                "iggy",
                true,
                "replica",
                "3 streams",
            ));
            out.push(svc(
                "cache/production",
                "rivet",
                true,
                "instance",
                "128 MB used of 512 MB",
            ));
        }
        if s.has("entry") {
            out.push(svc("ziti-router", "ziti", true, "edge", "online"));
        }
        r.services = out;
    }
}

fn seed_alerts(w: &mut World, t: u64) {
    for a in w.state.alerts.values_mut() {
        if a.server.is_none()
            && let Some((_, rest)) = a.key.split_once("/server/")
        {
            a.server = rest.split('/').next().map(str::to_string);
        }
        match a.id.as_str() {
            "alert-fra-clock" => {
                a.acked = Some(Ack {
                    admin: "boris".into(),
                    at: h(t - 18 * MINUTE),
                });
            }
            "alert-hel-old" => {
                a.acked = Some(Ack {
                    admin: "chen".into(),
                    at: h(a.raised.wall_ms + 6 * MINUTE),
                });
            }
            _ => {}
        }
        let at = a.raised.wall_ms + 20_000;
        let mut add = |ch: &str, ok: bool, detail: &str, dt: u64| {
            a.deliveries.push(Delivery {
                channel: ch.into(),
                ok,
                detail: detail.into(),
                at: h(at + dt),
            })
        };
        match a.severity.as_str() {
            "critical" => {
                add("ch-ops", true, "sent to Ops room", 0);
                add("ch-mail", true, "250 accepted", 1200);
                add(
                    "ch-call",
                    true,
                    "called boris, answered after 4 rings",
                    15 * MINUTE,
                );
            }
            "warning" => {
                add("ch-ops", true, "sent to Ops room", 0);
                if a.id == "alert-sin-silent" {
                    add(
                        "ch-mail",
                        false,
                        "SMTP 421: service not available, try again later",
                        900,
                    );
                } else {
                    add("ch-mail", true, "250 accepted", 900);
                }
            }
            _ => add("ch-ops", true, "sent to Ops room", 0),
        }
    }
    let mut out = Vec::new();
    for a in w.state.alerts.values() {
        for d in &a.deliveries {
            out.push(OpsDelivery {
                alert: a.id.clone(),
                channel: d.channel.clone(),
                event: "raised".into(),
                ok: d.ok,
                detail: d.detail.clone(),
                at_ms: d.at.wall_ms,
                cell: a.cell.clone(),
                severity: a.severity.clone(),
                key: a.key.clone(),
                drill: None,
                server: None,
            });
        }
        if let Some(r) = a.resolved {
            out.push(OpsDelivery {
                alert: a.id.clone(),
                channel: "ch-ops".into(),
                event: "resolved".into(),
                ok: true,
                detail: "sent to Ops room".into(),
                at_ms: r.wall_ms + 15_000,
                cell: a.cell.clone(),
                severity: a.severity.clone(),
                key: a.key.clone(),
                drill: None,
                server: None,
            });
        }
    }
    out.sort_by_key(|d| std::cmp::Reverse(d.at_ms));
    w.extra.deliveries = out;
}

fn seed_ops(w: &mut World, t: u64) {
    let ch =
        |id: &str, kind: &str, name: &str, target: &str, v: Option<u32>, min: &str, on: bool| {
            AlertChannel {
                id: id.into(),
                kind: kind.into(),
                name: name.into(),
                target: target.into(),
                secret_ref: v.map(|v| format!("openbao:comb/alerting/{id}#{v}")),
                min_severity: min.into(),
                enabled: on,
            }
        };
    for c in [
        ch(
            "ch-ops",
            "messenger",
            "Ops room",
            "room/ops-duty",
            Some(2),
            "info",
            true,
        ),
        ch(
            "ch-mail",
            "email",
            "On-call mail",
            "oncall@acme.example",
            Some(1),
            "warning",
            true,
        ),
        ch(
            "ch-call",
            "call",
            "Call whoever is on duty",
            "",
            Some(1),
            "critical",
            true,
        ),
        ch(
            "ch-sms",
            "sms",
            "SMS to the duty phone",
            "",
            None,
            "critical",
            true,
        ),
        ch(
            "ch-hook",
            "webhook",
            "Status page",
            "https://status.acme.example/hooks/celliary",
            None,
            "warning",
            false,
        ),
    ] {
        w.state.channels.insert(c.id.clone(), c);
    }
    for (id, st) in [
        ("ch-ops", "set"),
        ("ch-mail", "set"),
        ("ch-call", "set"),
        ("ch-sms", "missing"),
        ("ch-hook", "not_needed"),
    ] {
        w.extra.channel_secrets.insert(id.into(), st.into());
    }
    let day0 = t - t % DAY;
    let shift = |admin: &str, phone: &str, from: u64, to: u64| DutyShift {
        admin: admin.into(),
        phone: Some(phone.into()),
        from_ms: from,
        to_ms: to,
    };
    w.state.duty = vec![
        shift(
            "chen",
            "+358 40 000 0103",
            day0 - 2 * DAY + 8 * HOUR,
            day0 - DAY + 8 * HOUR,
        ),
        shift(
            "eva",
            "+49 151 0000 0104",
            day0 - DAY + 8 * HOUR,
            day0 + 8 * HOUR,
        ),
        shift(
            "boris",
            "+34 600 000 102",
            day0 + 8 * HOUR,
            day0 + 3 * DAY + 8 * HOUR,
        ),
        shift(
            "chen",
            "+358 40 000 0103",
            day0 + 3 * DAY + 8 * HOUR,
            day0 + 5 * DAY + 8 * HOUR,
        ),
        shift(
            "dmitri",
            "+1 202 000 0105",
            day0 + 6 * DAY + 8 * HOUR,
            day0 + 10 * DAY + 8 * HOUR,
        ),
        shift(
            "eva",
            "+49 151 0000 0104",
            day0 + 10 * DAY + 8 * HOUR,
            day0 + 13 * DAY + 8 * HOUR,
        ),
    ];
    if !w.state.duty.iter().any(|s| s.from_ms <= t && t < s.to_ms)
        && let Some(s) = w.state.duty.get_mut(2)
    {
        s.from_ms = t - 2 * HOUR;
    }
}

fn artifacts(v: &str, seed: u64) -> Vec<Artifact> {
    ["x86_64-linux", "aarch64-linux"]
        .iter()
        .enumerate()
        .map(|(i, target)| Artifact {
            target: target.to_string(),
            url: format!("https://releases.acme.example/celliary/{v}/celliary-{target}.tar.zst"),
            sha256: hex(seed + i as u64, 64),
        })
        .collect()
}

fn seed_upgrades(w: &mut World, t: u64) {
    let wave = |n: u32| ReleaseState {
        state: "wave".into(),
        wave: Some(n),
        of: Some(2),
        ..Default::default()
    };
    let cell = |d: u32| ReleaseState {
        state: "cell".into(),
        cell: Some("madrid".into()),
        done: Some(d),
        total: Some(10),
        ..Default::default()
    };
    let canary = ReleaseState {
        state: "canary".into(),
        server: Some("mad-a-3".into()),
        ..Default::default()
    };
    let old_start = t - 9 * DAY;
    let old_steps = [
        rs("planned"),
        canary.clone(),
        cell(10),
        wave(1),
        wave(2),
        rs("done"),
    ];
    w.state.upgrades.insert(
        "upg-092".into(),
        Upgrade {
            id: "upg-092".into(),
            version: OLD.into(),
            artifacts: artifacts(OLD, 92),
            signature: hex(920, 128),
            state: rs("done"),
            started: h(old_start),
            updated: h(old_start + 95 * MINUTE),
            history: old_steps
                .iter()
                .enumerate()
                .map(|(i, s)| ReleaseStep {
                    at: h(old_start + i as u64 * 19 * MINUTE),
                    state: s.clone(),
                })
                .collect(),
        },
    );
    let start = t - 41 * MINUTE;
    let steps = [rs("planned"), canary, cell(4), cell(10), wave(1)];
    let times = [0, 2, 9, 22, 30];
    w.state.upgrades.insert(
        "upg-0100".into(),
        Upgrade {
            id: "upg-0100".into(),
            version: NEW.into(),
            artifacts: artifacts(NEW, 100),
            signature: hex(1000, 128),
            state: wave(1),
            started: h(start),
            updated: h(start + 30 * MINUTE),
            history: steps
                .iter()
                .zip(times)
                .map(|(s, m)| ReleaseStep {
                    at: h(start + m * MINUTE),
                    state: s.clone(),
                })
                .collect(),
        },
    );
}

fn tunnel_key(a: &str, b: &str) -> String {
    if a < b {
        format!("{a}|{b}")
    } else {
        format!("{b}|{a}")
    }
}

fn seed_network(w: &mut World, t: u64) {
    for (i, (a, b, cls)) in [
        ("mad-a-2", "fra-a-2", vec!["media", "pinned"]),
        ("fra-a-2", "hel-a-2", vec!["media"]),
        ("mad-a-1", "vir-a-1", vec!["postgres_sync"]),
        ("mad-a-1", "mad-b-1", vec!["etcd", "postgres_sync"]),
        ("fra-a-2", "sin-a-2", vec!["media", "iggy"]),
    ]
    .into_iter()
    .enumerate()
    {
        let key = tunnel_key(a, b);
        let (x, y) = key.split_once('|').unwrap_or((a, b));
        w.state.tunnels.insert(
            key.clone(),
            TunnelInfo {
                a: x.into(),
                b: y.into(),
                classes: cls.into_iter().map(str::to_string).collect(),
                set: h(t - (i as u64 + 1) * 7 * HOUR),
            },
        );
    }
    let ids: Vec<String> = w.state.servers.keys().cloned().collect();
    for (i, id) in ids.iter().enumerate() {
        if let Some(s) = w.state.servers.get_mut(id) {
            s.ziti = Some(format!("server.{id}"));
            s.wg_public = Some(format!("{}=", hex(i as u64 + 7, 43)));
        }
    }
    w.extra.devices = vec!["admin.ana.laptop".into(), "admin.boris.phone".into()];
}

fn seed_secrets(w: &mut World, t: u64) {
    let list: [(&str, Option<&str>, &str, u64, u64); 7] = [
        ("production", Some("messenger"), "db-password", 3, 12),
        ("production", Some("messenger"), "push-key", 2, 40),
        ("production", None, "smtp-password", 2, 70),
        ("production", Some("billing"), "stripe-key", 5, 3),
        ("production", Some("crm"), "api-token", 1, 120),
        ("staging", Some("messenger"), "db-password", 1, 30),
        ("internal", Some("wiki"), "oidc-client-secret", 2, 55),
    ];
    for (level, app, name, v, days) in list {
        let k = secret_key(level, app, name);
        w.state.secrets.insert(
            k.clone(),
            SecretInfo {
                level: level.into(),
                app: app.map(str::to_string),
                name: name.into(),
                version: v,
                set: h(t - days * DAY),
            },
        );
        let store = if name == "stripe-key" { v - 1 } else { v };
        w.extra.store_versions.insert(k, store);
    }
    w.state
        .secrets
        .remove(&secret_key("production", Some("crm"), "api-token"));
    w.extra.vault_at = t - 64 * DAY;
    let cells: Vec<String> = w.state.cells.keys().cloned().collect();
    for c in cells {
        let voters: Vec<String> = w
            .state
            .servers
            .values()
            .filter(|x| x.cell == c && x.has("voter"))
            .map(|x| x.id.clone())
            .collect();
        w.state.vaults.insert(
            c.clone(),
            VaultInfo {
                cell: c.clone(),
                sealed: voters
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (v.clone(), hex(i as u64 + c.len() as u64, 120)))
                    .collect(),
                by: format!("{}-a-1", &c[..3]),
                at: h(t - 64 * DAY),
            },
        );
    }
    for (d, days, issuer, srv) in [
        ("acme.example", 62u64, "Let's Encrypt R11", "mad-a-2"),
        ("crm.acme.example", 9, "Let's Encrypt R10", "fra-a-2"),
        (
            "pay.acme.example",
            203,
            "Sectigo RSA Domain Validation Secure Server CA",
            "mad-a-2",
        ),
    ] {
        w.state.cert_status.insert(
            d.into(),
            CertStatus {
                domain: d.into(),
                not_after_ms: t + days * DAY,
                fingerprint: hex(d.len() as u64, 64),
                issuer: issuer.into(),
                server: srv.into(),
                at: h(t - (90 - days.min(89)) * DAY),
            },
        );
    }
}

fn record(
    (cell, service, repo): (&str, &str, &str),
    kind: &str,
    ok: bool,
    (size, took): (u64, u64),
    detail: &str,
    at: u64,
) -> BackupRecord {
    BackupRecord {
        cell: cell.into(),
        service: service.into(),
        repo: repo.into(),
        kind: kind.into(),
        ok,
        size_bytes: size,
        duration_ms: took,
        detail: detail.into(),
        at: h(at),
    }
}

fn seed_backups(w: &mut World, t: u64) {
    let cells: Vec<(String, Vec<String>)> = w
        .state
        .cells
        .iter()
        .map(|(id, c)| {
            (
                id.clone(),
                c.guardians.iter().map(|g| g.cell.clone()).collect(),
            )
        })
        .collect();
    for (n, (cell, guards)) in cells.iter().enumerate() {
        if cell == "sao-paulo" || cell == "singapore" {
            continue;
        }
        let mut services = vec![
            "postgresql/production".to_string(),
            "postgresql/staging".to_string(),
        ];
        if cell == "madrid" {
            services.push("postgresql/internal".into());
        }
        services.push("s3".into());
        for (i, service) in services.iter().enumerate() {
            for (j, repo) in guards.iter().enumerate() {
                let k = backup_key(cell, service, repo);
                let seed = (n * 31 + i * 7 + j) as u64;
                let size = (40 + seed % 60) * 1_000_000_000 / if service == "s3" { 1 } else { 9 };
                let kind = if service == "s3" {
                    "sync"
                } else if seed.is_multiple_of(3) {
                    "full"
                } else {
                    "incr"
                };
                let at = t - (2 + seed % 9) * HOUR;
                let failing = cell == "frankfurt" && service == "postgresql/production" && j == 0;
                let ok_rec = record(
                    (cell, service, repo),
                    kind,
                    true,
                    (size, (90 + seed % 400) * 1000),
                    "",
                    at - if failing { 30 * HOUR } else { 0 },
                );
                w.state.backups_ok.insert(k.clone(), ok_rec.clone());
                let last = if failing {
                    record(
                        (cell, service, repo),
                        "incr",
                        false,
                        (0, 41_000),
                        "pgbackrest: [082]: WAL segment 0000000300000A1F00000042 was not archived before the 60000ms timeout",
                        t - 50 * MINUTE,
                    )
                } else {
                    ok_rec
                };
                w.state.backups.insert(k.clone(), last);
                if service != "s3" && j == 0 {
                    let bad = cell == "helsinki" && service == "postgresql/staging";
                    w.state.restores.insert(
                        k,
                        RestoreRecord {
                            cell: cell.clone(),
                            service: service.clone(),
                            repo: repo.clone(),
                            ok: !bad,
                            duration_ms: (200 + seed % 600) * 1000,
                            detail: if bad {
                                "restored, but table wiki.pages has 0 rows; the source has 18 402"
                                    .into()
                            } else {
                                "restored and checked: row counts match".into()
                            },
                            at: h(t - (1 + seed % 5) * DAY),
                        },
                    );
                }
            }
        }
    }
}

fn seed_sdk(w: &mut World, t: u64) {
    let homes = [
        "madrid",
        "madrid",
        "frankfurt",
        "virginia",
        "helsinki",
        "madrid",
        "virginia",
        "sao-paulo",
        "frankfurt",
        "singapore",
    ];
    for i in 0..42u64 {
        let home = homes[(i as usize * 7) % homes.len()];
        w.extra.units.push(SdkUnit {
            level: "production".into(),
            app: "messenger".into(),
            kind: if i % 3 == 0 {
                "user".into()
            } else {
                "chat".into()
            },
            unit: format!("{}-{}", if i % 3 == 0 { "u" } else { "c" }, 1000 + i * 17),
            home: home.into(),
            epoch: 1 + i % 4,
        });
    }
    for i in 0..9u64 {
        w.extra.units.push(SdkUnit {
            level: "production".into(),
            app: "crm".into(),
            kind: "account".into(),
            unit: format!("acct-{}", 300 + i),
            home: if i % 2 == 0 {
                "madrid".into()
            } else {
                "virginia".into()
            },
            epoch: 1,
        });
    }
    let handles = [
        "ana.m", "boris", "chen_w", "eva", "dmitri", "lucia", "marta.r", "nikolai", "olga",
        "pablo", "rui", "sofia",
    ];
    for (i, n) in handles.iter().enumerate() {
        let u = &w.extra.units[(i * 3) % w.extra.units.len()].clone();
        w.extra.names.push(SdkName {
            level: "production".into(),
            app: "messenger".into(),
            space: "handle".into(),
            name: n.to_string(),
            kind: "user".into(),
            unit: u.unit.clone(),
            cell: u.home.clone(),
            at_ms: t - (i as u64 + 1) * 5 * DAY,
        });
    }
    w.extra.names.push(SdkName {
        level: "production".into(),
        app: "crm".into(),
        space: "domain".into(),
        name: "acme-corp.example".into(),
        kind: "account".into(),
        unit: "acct-300".into(),
        cell: "madrid".into(),
        at_ms: t - 40 * DAY,
    });
    w.extra.relocations = vec![
        json!({ "id": "rel-u1034", "app": { "level": "production", "app": "messenger" }, "unit": { "kind": "chat", "unit": "c-1034" }, "from": "madrid", "to": "frankfurt", "epoch": 2, "new_epoch": 3, "state": "shipping", "coordinator": "mad-a-1", "target": "fra-a-1", "at_ms": t - 3 * MINUTE }),
        json!({ "id": "rel-u1102", "app": { "level": "production", "app": "messenger" }, "unit": { "kind": "user", "unit": "u-1102" }, "from": "virginia", "to": "madrid", "epoch": 1, "new_epoch": 2, "state": "done", "coordinator": "vir-a-1", "target": "mad-a-1", "at_ms": t - 2 * HOUR }),
        json!({ "id": "rel-a305", "app": { "level": "production", "app": "crm" }, "unit": { "kind": "account", "unit": "acct-305" }, "from": "madrid", "to": "singapore", "epoch": 1, "new_epoch": 2, "state": "aborted", "coordinator": "mad-a-1", "target": "sin-a-1", "error": "singapore did not answer within 10 minutes", "at_ms": t - 26 * HOUR }),
    ];
}

impl World {
    fn author(&self) -> Author {
        Author {
            kind: "admin".into(),
            id: Some(self.admin.id.clone()),
        }
    }

    fn record_action(&mut self, a: Value, cell: Option<String>) -> Value {
        self.apply(&a);
        let id = self.push_entry(a, self.author(), cell.or(Some(self.me.cell.clone())), false);
        self.version += 1;
        json!({ "entry": id, "hlc": { "wall_ms": now(), "counter": 0 }, "committed": false })
    }

    pub(super) fn latency_view(&self) -> Value {
        let t = now();
        let mut sums: BTreeMap<(String, String), (f64, u32)> = BTreeMap::new();
        for r in self.reports.values() {
            if t.saturating_sub(r.at_ms) > DEAD_AFTER_MS || self.is_unreachable(&r.cell).is_some() {
                continue;
            }
            for (to, v) in &r.cell_rtt_ms {
                if *to == r.cell {
                    continue;
                }
                let e = sums.entry((r.cell.clone(), to.clone())).or_default();
                e.0 += v;
                e.1 += 1;
            }
        }
        for f in &self.faces {
            for (a, b) in [(&f.from, &f.to), (&f.to, &f.from)] {
                if self.is_unreachable(a).is_none() && !sums.contains_key(&(a.clone(), b.clone())) {
                    sums.insert(
                        (a.clone(), b.clone()),
                        (f.rtt_ms * (0.97 + rnd() * 0.06), 1),
                    );
                }
            }
        }
        let directed: Vec<Line> = sums
            .iter()
            .map(|((a, b), (s, n))| Line {
                from: a.clone(),
                to: b.clone(),
                rtt_ms: (s / *n as f64 * 10.0).round() / 10.0,
            })
            .collect();
        let mut pairs: BTreeMap<(String, String), Vec<f64>> = BTreeMap::new();
        for d in &directed {
            let k = if d.from < d.to {
                (d.from.clone(), d.to.clone())
            } else {
                (d.to.clone(), d.from.clone())
            };
            pairs.entry(k).or_default().push(d.rtt_ms);
        }
        let cells: Vec<Line> = pairs
            .into_iter()
            .map(|((a, b), v)| Line {
                from: a,
                to: b,
                rtt_ms: (v.iter().sum::<f64>() / v.len() as f64 * 10.0).round() / 10.0,
            })
            .collect();
        let servers: Vec<Line> = self
            .reports
            .values()
            .filter(|r| r.cell == self.me.cell)
            .flat_map(|r| {
                r.rtt_ms.iter().map(move |(to, v)| Line {
                    from: r.server.clone(),
                    to: to.clone(),
                    rtt_ms: *v,
                })
            })
            .collect();
        let missing: Vec<String> = self.unreachable.iter().map(|u| u.cell.clone()).collect();
        json!({ "cells": cells, "directed": directed, "servers": servers, "missing": missing })
    }

    fn release_views(&self, q: &BTreeMap<String, String>) -> Value {
        let t = now();
        let limit: usize = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(100);
        let mut list: Vec<&Release> = self
            .state
            .releases
            .values()
            .filter(|r| q.get("level").is_none_or(|l| &r.level == l))
            .filter(|r| q.get("app").is_none_or(|a| &r.app == a))
            .collect();
        list.sort_by_key(|r| std::cmp::Reverse(r.started));
        let views: Vec<ReleaseView> = list
            .into_iter()
            .take(limit)
            .map(|r| {
                let active = !matches!(r.state.state.as_str(), "done" | "rolled_back");
                let n = r.history.len();
                let steps = r
                    .history
                    .iter()
                    .enumerate()
                    .map(|(i, s)| ReleaseStepView {
                        at: s.at,
                        state: s.state.clone(),
                        text: crate::ui::releases::state_text(&s.state),
                        took_ms: match r.history.get(i + 1) {
                            Some(next) => Some(next.at.wall_ms.saturating_sub(s.at.wall_ms)),
                            None if active && i + 1 == n => Some(t.saturating_sub(s.at.wall_ms)),
                            None => None,
                        },
                    })
                    .collect();
                ReleaseView {
                    id: r.id.clone(),
                    level: r.level.clone(),
                    app: r.app.clone(),
                    version: r.version.clone(),
                    from_version: r.from_version.clone(),
                    state: r.state.clone(),
                    started: r.started,
                    updated: r.updated,
                    active,
                    elapsed_ms: if active { t } else { r.updated.wall_ms }
                        .saturating_sub(r.started.wall_ms),
                    steps,
                }
            })
            .filter(|v| q.get("active").is_none_or(|a| a != "true") || v.active)
            .collect();
        json!(views)
    }

    fn net_status(&self) -> NetStatus {
        let t = now();
        let mut seats = Vec::new();
        let mut controllers = Vec::new();
        let mut cluster = Vec::new();
        for c in self.state.cells.keys() {
            if let Some(v) = self.cell_servers(c).find(|s| s.has("voter")) {
                let online = self.up(v);
                seats.push(NetSeat {
                    cell: c.clone(),
                    server: v.id.clone(),
                    node: format!("ctrl-{c}"),
                    host: format!("{}.ziti.acme.internal", v.id),
                });
                controllers.push(NetController {
                    name: format!("ctrl-{c}"),
                    address: format!("tls:{}:1280", v.address),
                    online,
                });
                cluster.push(NetMember {
                    id: format!("ctrl-{c}"),
                    address: format!("tls:{}:6262", v.address),
                    leader: *c == self.me.cell,
                    connected: online,
                });
            }
        }
        let mut routers = Vec::new();
        let mut identities = Vec::new();
        let mut enrolled = Vec::new();
        for s in self.state.live_servers() {
            if s.has("spare") {
                identities.push(NetIdentity {
                    name: format!("server.{}", s.id),
                    enrolled: false,
                    online: false,
                    device: false,
                });
                continue;
            }
            let up = self.up(s);
            enrolled.push(s.id.clone());
            routers.push(NetRouter {
                name: format!("router.{}", s.id),
                online: up,
                enrolled: true,
            });
            identities.push(NetIdentity {
                name: format!("server.{}", s.id),
                enrolled: true,
                online: up,
                device: false,
            });
        }
        for (i, d) in self.extra.devices.iter().enumerate() {
            identities.push(NetIdentity {
                name: d.clone(),
                enrolled: i < 2,
                online: i == 0,
                device: true,
            });
        }
        let mut services = vec!["celliary.panel".to_string()];
        for (l, m) in &self.state.apps {
            for a in m.keys() {
                services.push(format!("{}.{a}.web.8080", &l[..l.len().min(4)]));
            }
        }
        NetStatus {
            private_network: None,
            simulated: false,
            applier: Some(self.me.server.clone()),
            seats,
            controllers,
            cluster,
            routers,
            identities,
            services,
            enrolled_servers: enrolled,
            last_apply: Some(NetApply {
                at_ms: t - 47_000,
                changes: 3,
                errors: Vec::new(),
            }),
            errors: Vec::new(),
        }
    }

    fn net_tunnels(&self) -> Vec<NetTunnel> {
        self.state
            .tunnels
            .values()
            .map(|x| {
                let end = |id: &str, peer: &str| {
                    let srv = self.state.servers.get(id);
                    let reported = srv.is_some_and(|s| self.up(s));
                    let peer_up = self.state.servers.get(peer).is_some_and(|s| self.up(s));
                    TunnelEnd {
                        server: id.into(),
                        reported,
                        healthy: reported && peer_up,
                        detail: if !reported {
                            String::new()
                        } else if peer_up {
                            format!(
                                "handshake {} s ago, {:.1} ms",
                                5 + id.len() % 40,
                                10.0 + (id.len() + peer.len()) as f64 * 1.7
                            )
                        } else {
                            format!("no handshake with {peer} for 3 minutes")
                        },
                    }
                };
                NetTunnel {
                    a: x.a.clone(),
                    b: x.b.clone(),
                    classes: x.classes.clone(),
                    pinned: x.classes.iter().any(|c| c == "pinned"),
                    set: x.set,
                    ends: vec![end(&x.a, &x.b), end(&x.b, &x.a)],
                }
            })
            .collect()
    }

    fn secret_list(&self) -> Vec<SecretMeta> {
        let mut out: Vec<SecretMeta> = Vec::new();
        let cells: Vec<String> = self
            .state
            .cells
            .keys()
            .filter(|c| self.is_unreachable(c).is_none())
            .cloned()
            .collect();
        let mut declared: BTreeSet<String> = BTreeSet::new();
        for (l, a, n) in [
            ("production", Some("messenger"), "db-password"),
            ("production", Some("messenger"), "push-key"),
            ("production", Some("billing"), "stripe-key"),
            ("production", Some("crm"), "api-token"),
            ("staging", Some("messenger"), "db-password"),
        ] {
            declared.insert(secret_key(l, a, n));
        }
        for (k, s) in &self.state.secrets {
            let store = self.extra.store_versions.get(k).copied();
            out.push(SecretMeta {
                level: s.level.clone(),
                app: s.app.clone(),
                name: s.name.clone(),
                declared: declared.contains(k),
                journal_version: Some(s.version),
                set: Some(s.set),
                source: Some(if s.name.contains("password") {
                    "generated".into()
                } else {
                    "admin".into()
                }),
                version: store,
                rotated_ms: Some(s.set.wall_ms),
                present: store.is_some(),
                cells: cells.clone(),
                podman: Some(format!(
                    "celliary-{}-{}-{}",
                    s.level,
                    s.app.clone().unwrap_or_else(|| "level".into()),
                    s.name
                )),
            });
        }
        for k in &declared {
            if self.state.secrets.contains_key(k) {
                continue;
            }
            let parts: Vec<&str> = k.split('/').collect();
            out.push(SecretMeta {
                level: parts[0].into(),
                app: (parts[1] != "-").then(|| parts[1].to_string()),
                name: parts[2].into(),
                declared: true,
                present: false,
                ..Default::default()
            });
        }
        out
    }

    fn vault_status(&self) -> VaultStatus {
        let mut voters = Vec::new();
        for r in self.reports.values() {
            if let Some(x) = r.services.iter().find(|x| x.name == "openbao")
                && self
                    .state
                    .servers
                    .get(&r.server)
                    .is_some_and(|s| s.state.state != "dead" && s.state.state != "removed")
            {
                voters.push(VaultVoter {
                    server: r.server.clone(),
                    cell: r.cell.clone(),
                    healthy: x.healthy,
                    detail: x.detail.clone(),
                    at_ms: r.at_ms,
                });
            }
        }
        let mine = self.state.vaults.get(&self.me.cell);
        VaultStatus {
            server: self.me.server.clone(),
            cell: self.me.cell.clone(),
            store_ready: true,
            vault: Some(VaultSelf {
                initialized_by: mine.map(|v| v.by.clone()),
                initialized_at: mine.map(|v| v.at),
                holders: mine
                    .map(|v| v.sealed.keys().cloned().collect())
                    .unwrap_or_default(),
                healthy: true,
                detail: "unsealed, active".into(),
                initialized: Some(true),
                sealed: Some(false),
            }),
            cells: self.state.cells.keys().cloned().collect(),
            rotations: self.state.rotations.clone(),
            rotation_days: Some(RotationDays {
                certificates: 30,
                passwords: 90,
            }),
            errors: Vec::new(),
            voters,
        }
    }

    fn remote_vault_status(&self, cell: &str) -> VaultStatus {
        let mut v = self.vault_status();
        v.voters.retain(|x| x.cell == cell);
        let answering = v.voters.iter().find(|x| x.healthy).or(v.voters.first());
        let held = self.state.vaults.get(cell);
        VaultStatus {
            server: answering.map(|x| x.server.clone()).unwrap_or_default(),
            cell: cell.to_string(),
            store_ready: true,
            vault: Some(VaultSelf {
                initialized_by: held.map(|h| h.by.clone()),
                initialized_at: held.map(|h| h.at),
                holders: held
                    .map(|h| h.sealed.keys().cloned().collect())
                    .unwrap_or_default(),
                healthy: answering.is_some_and(|x| x.healthy),
                detail: answering.map(|x| x.detail.clone()).unwrap_or_default(),
                initialized: Some(held.is_some()),
                sealed: Some(answering.is_none_or(|x| !x.healthy)),
            }),
            cells: Vec::new(),
            rotations: Vec::new(),
            rotation_days: None,
            errors: Vec::new(),
            voters: v.voters,
        }
    }

    fn entry_cells(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .state
            .live_servers()
            .filter(|s| s.has("entry"))
            .map(|s| s.cell.clone())
            .collect();
        v.sort();
        v.dedup();
        v
    }

    fn cert_views(&self) -> Vec<CertView> {
        let t = now() as i64;
        let mut domains: BTreeSet<String> = self.state.certs.keys().cloned().collect();
        domains.extend(self.state.cert_status.keys().cloned());
        domains
            .into_iter()
            .map(|d| {
                let st = self.state.cert_status.get(&d);
                CertView {
                    domain: d.clone(),
                    mode: self.state.certs.get(&d).cloned(),
                    configured: self.state.certs.contains_key(&d),
                    cells: self.entry_cells(),
                    not_after_ms: st.map(|s| s.not_after_ms),
                    days_left: st.map(|s| (s.not_after_ms as i64 - t).div_euclid(DAY as i64)),
                    fingerprint: st.map(|s| s.fingerprint.clone()),
                    issuer: st.map(|s| s.issuer.clone()),
                    issued_by: st.map(|s| s.server.clone()),
                    last_error: (d == "crm.acme.example").then(|| {
                        "acme: HTTP-01 challenge for crm.acme.example failed: 404 from 203.0.113.24".to_string()
                    }),
                }
            })
            .collect()
    }

    fn dns_view(&self) -> DnsView {
        let mode = self.state.dns.clone();
        let own = mode.as_ref().map(|m| s(m, "mode")) == Some("own");
        DnsView {
            mode,
            servers: self
                .state
                .live_servers()
                .filter(|x| x.has("entry"))
                .map(|x| {
                    let up = self.up(x);
                    DnsServer {
                        server: x.id.clone(),
                        healthy: up,
                        role: if own {
                            "authoritative".into()
                        } else {
                            "sync".into()
                        },
                        detail: if !up {
                            "no report".into()
                        } else if own {
                            "answering on port 53".into()
                        } else {
                            "records in sync 2 minutes ago".into()
                        },
                    }
                })
                .collect(),
        }
    }

    fn dns_records(&self) -> DnsRecords {
        let mut records = Vec::new();
        let entries: Vec<&ServerInfo> = self
            .state
            .live_servers()
            .filter(|x| x.has("entry") && self.up(x))
            .collect();
        let mut domains: BTreeSet<String> = self.state.certs.keys().cloned().collect();
        domains.insert("panel.acme.example".into());
        for d in &domains {
            for e in &entries {
                records.push(DnsRecord {
                    name: d.clone(),
                    kind: "A".into(),
                    content: e.address.clone(),
                    ttl: 60,
                });
            }
        }
        records.push(DnsRecord {
            name: "_acme-challenge.acme.example".into(),
            kind: "TXT".into(),
            content: "\"gfj9Xq...Rg85nM\"".into(),
            ttl: 60,
        });
        DnsRecords {
            mode: self.state.dns.clone(),
            records,
            missing: Vec::new(),
            left_out: Vec::new(),
        }
    }

    fn services_view(&self, cell: Option<&String>) -> Value {
        let servers: Vec<ServerServices> = self
            .reports
            .values()
            .filter(|r| cell.is_none_or(|c| &r.cell == c))
            .filter(|r| self.is_unreachable(&r.cell).is_none())
            .map(|r| ServerServices {
                server: r.server.clone(),
                cell: r.cell.clone(),
                at_ms: r.at_ms,
                services: r.services.clone(),
            })
            .collect();
        let cells: Vec<Value> = self
            .state
            .cells
            .iter()
            .filter(|(id, _)| cell.is_none_or(|c| c == *id))
            .map(|(id, c)| {
                let voters: Vec<String> = self.cell_servers(id).filter(|s| s.has("voter") && s.state.state != "dead").map(|s| s.id.clone()).collect();
                let workers: Vec<String> = self.cell_servers(id).filter(|s| s.has("worker") && !s.has("voter")).map(|s| s.id.clone()).collect();
                let mut pg: Vec<Value> = Vec::new();
                for l in self.state.levels.keys() {
                    if l == "internal" && id != "madrid" {
                        continue;
                    }
                    pg.push(json!({
                        "source": id, "level": l, "host": id, "scope": format!("{id}-{l}"),
                        "kind": { "kind": "own" }, "role": { "role": "primary" },
                        "members": voters, "databases": [], "followers": c.guardians.iter().filter(|g| g.mode == "hot").map(|g| g.cell.clone()).collect::<Vec<_>>(), "remote": [],
                    }));
                }
                for (src, sc) in &self.state.cells {
                    if let Some(g) = sc.guardians.iter().find(|g| &g.cell == id) {
                        pg.push(json!({
                            "source": src, "level": "production", "host": id, "scope": format!("{src}-production"),
                            "kind": { "kind": "guardian", "mode": g.mode }, "role": if g.mode == "hot" { json!({ "role": "standby", "following": src }) } else { json!({ "role": "restore" }) },
                            "members": voters.iter().take(if g.mode == "hot" { 2 } else { 1 }).collect::<Vec<_>>(), "databases": [], "followers": [], "remote": [],
                        }));
                    }
                }
                json!({
                    "cell": id,
                    "etcd": voters,
                    "postgres": pg,
                    "remote_replicas": [],
                    "s3": { "cell": id, "bundled": true, "servers": voters, "volumes": workers, "buckets": [{}, {}, {}], "apps": [], "guarded": self.state.cells.iter().filter(|(_, x)| x.guardians.iter().any(|g| &g.cell == id)).map(|(k, _)| k.clone()).collect::<Vec<_>>(), "sync_from": null, "sync_to": [] },
                    "queues": [{ "cell": id, "level": "production", "key": format!("{id}-production"), "members": workers.iter().take(1).collect::<Vec<_>>(), "requested": 1, "queues": [{}, {}, {}] }],
                    "caches": [{ "cell": id, "level": "production", "key": format!("{id}-production"), "server": workers.first(), "caches": [{}] }],
                    "greptime": { "cell": id, "servers": voters.iter().take(1).collect::<Vec<_>>(), "storage": { "kind": "bundled_s3" } },
                })
            })
            .collect();
        json!({
            "servers": servers,
            "plan": { "cells": cells, "errors": [], "rivet_available": true },
        })
    }

    fn backup_views(&self, cell: Option<&String>) -> Vec<BackupView> {
        let mut keys: BTreeSet<String> = self.state.backups.keys().cloned().collect();
        keys.extend(self.state.backups_ok.keys().cloned());
        keys.extend(self.state.restores.keys().cloned());
        keys.into_iter()
            .filter_map(|k| {
                let any = self
                    .state
                    .backups
                    .get(&k)
                    .or(self.state.backups_ok.get(&k))
                    .map(|r| (r.cell.clone(), r.service.clone(), r.repo.clone()))
                    .or_else(|| {
                        self.state
                            .restores
                            .get(&k)
                            .map(|r| (r.cell.clone(), r.service.clone(), r.repo.clone()))
                    })?;
                cell.is_none_or(|c| c == &any.0).then(|| BackupView {
                    cell: any.0,
                    service: any.1,
                    repo: any.2,
                    last: self.state.backups.get(&k).cloned(),
                    last_ok: self.state.backups_ok.get(&k).cloned(),
                    restore_check: self.state.restores.get(&k).cloned(),
                })
            })
            .collect()
    }

    fn connection(&self, level: &str, app: &str, cell: Option<&String>) -> Result<Value, ApiErr> {
        if !self
            .state
            .apps
            .get(level)
            .is_some_and(|m| m.contains_key(app))
        {
            return Err(not_found(&format!("{level}/{app} is not deployed")));
        }
        let cells: Vec<String> = match cell {
            Some(c) => vec![c.clone()],
            None => self.app_cells(level, app),
        };
        let copies: Vec<ConnCopy> = cells
            .iter()
            .map(|c| {
                let voters: Vec<String> = self
                    .cell_servers(c)
                    .filter(|s| s.has("voter"))
                    .map(|s| s.address.clone())
                    .collect();
                let pg_hosts = voters
                    .iter()
                    .map(|a| format!("{a}:5433"))
                    .collect::<Vec<_>>()
                    .join(",");
                let ident = format!("{level}_{app}").replace('-', "_");
                ConnCopy {
                    cell: c.clone(),
                    env: vec![
                        ConnEnv {
                            name: "PGHOST".into(),
                            value: pg_hosts,
                        },
                        ConnEnv {
                            name: "PGDATABASE".into(),
                            value: ident.clone(),
                        },
                        ConnEnv {
                            name: "PGUSER".into(),
                            value: ident.clone(),
                        },
                        ConnEnv {
                            name: "PGTARGETSESSIONATTRS".into(),
                            value: "read-write".into(),
                        },
                        ConnEnv {
                            name: "S3_ENDPOINT".into(),
                            value: format!("http://s3.{c}.celliary.internal:8333"),
                        },
                        ConnEnv {
                            name: "S3_BUCKET".into(),
                            value: format!("{level}-{app}"),
                        },
                        ConnEnv {
                            name: "IGGY_ADDRESS".into(),
                            value: format!("queue.{c}.celliary.internal:8090"),
                        },
                    ],
                    secrets: vec![
                        ConnSecret {
                            env: "PGPASSWORD".into(),
                            podman_secret: format!("celliary-{level}-{app}-pg"),
                            store_path: format!("celliary/{level}/{app}/postgres/password"),
                        },
                        ConnSecret {
                            env: "S3_SECRET_ACCESS_KEY".into(),
                            podman_secret: format!("celliary-{level}-{app}-s3"),
                            store_path: format!("celliary/{level}/{app}/s3/secret_key"),
                        },
                        ConnSecret {
                            env: "IGGY_PASSWORD".into(),
                            podman_secret: format!("celliary-{level}-{app}-iggy"),
                            store_path: format!("celliary/{level}/{app}/iggy/password"),
                        },
                    ],
                    notes: if self.is_unreachable(c).is_some() {
                        vec![format!(
                            "{c} is unreachable; this is what its copies got last time."
                        )]
                    } else {
                        Vec::new()
                    },
                }
            })
            .collect();
        to(&AppConnection {
            level: level.into(),
            app: app.into(),
            copies,
        })
    }

    fn ops_channels(&self) -> Vec<OpsChannel> {
        self.state
            .channels
            .values()
            .map(|c| {
                let last = self.extra.deliveries.iter().find(|d| d.channel == c.id);
                let secret = self
                    .extra
                    .channel_secrets
                    .get(&c.id)
                    .cloned()
                    .unwrap_or_else(|| {
                        if c.kind == "webhook" {
                            "not_needed".into()
                        } else {
                            "missing".into()
                        }
                    });
                OpsChannel {
                    id: c.id.clone(),
                    kind: c.kind.clone(),
                    name: c.name.clone(),
                    target: c.target.clone(),
                    secret_ref: c.secret_ref.clone(),
                    min_severity: c.min_severity.clone(),
                    enabled: c.enabled,
                    secret_error: (secret == "missing")
                        .then(|| "no credentials in the secret store of this cell".to_string()),
                    secret,
                    last_delivery: last.map(|d| LastDelivery {
                        alert: d.alert.clone(),
                        event: d.event.clone(),
                        ok: d.ok,
                        detail: d.detail.clone(),
                        at_ms: d.at_ms,
                    }),
                }
            })
            .collect()
    }

    fn sdk_queues(&self) -> Value {
        let t = now();
        let active: Vec<&Value> = self
            .extra
            .relocations
            .iter()
            .filter(|r| !matches!(s(r, "state"), "done" | "aborted" | "failed"))
            .collect();
        let servers: Vec<Value> = self
            .cell_servers(&self.me.cell)
            .filter(|x| x.has("voter") || x.has("worker"))
            .filter(|x| !x.has("spare"))
            .take(4)
            .enumerate()
            .map(|(i, x)| {
                let mine = i == 0;
                let outbox = if i < 2 {
                    json!([
                        { "stream": "chat-events", "app": "messenger", "to_cell": "frankfurt", "holder": if mine { json!("fra-a-1") } else { Value::Null }, "queued": 12 + i * 5, "held": 0, "fails": 0, "last_error": "" },
                        { "stream": "chat-events", "app": "messenger", "to_cell": "singapore", "holder": null, "queued": 318 + i * 41, "held": 318 + i * 41, "fails": 27, "last_error": "connect to sin-a-1: connection timed out" },
                    ])
                } else {
                    json!([])
                };
                json!({
                    "server": x.id,
                    "cell": x.cell,
                    "outbox": outbox,
                    "feeds": if mine { json!([{ "app": "messenger", "items": 1840 }]) } else { json!([]) },
                    "relocations": if mine { json!(self.extra.relocations) } else { json!([]) },
                    "incoming": [],
                    "fences": if mine { json!(active.iter().filter(|r| s(r, "state") != "fencing").map(|r| json!({ "app": r["app"], "unit": r["unit"], "epoch": r["epoch"], "relocation": r["id"], "coordinator": r["coordinator"], "to": r["to"], "at_ms": t - 2 * MINUTE })).collect::<Vec<_>>()) } else { json!([]) },
                    "claims": if mine { json!([{ "app": { "level": "production", "app": "messenger" }, "space": "handle", "name": "tomas", "unit": { "kind": "user", "unit": "u-1204" }, "mode": "arbiter", "at_ms": t - 9_000, "settled_since": null }]) } else { json!([]) },
                    "failovers": [],
                    "unreachable": if i < 2 { json!(["singapore"]) } else { json!([]) },
                    "errors": [],
                })
            })
            .collect();
        json!({ "cell": self.me.cell, "servers": servers, "missing": [] })
    }

    fn sdk_cellmap(&self) -> Value {
        let t = now();
        let comb = self
            .state
            .comb
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "acme".into());
        let cells: Vec<Value> = self
            .state
            .cells
            .iter()
            .map(|(id, c)| {
                let voters: Vec<Value> = self
                    .cell_servers(id)
                    .filter(|s| s.has("voter"))
                    .map(|s| json!({ "server": s.id, "public_key": s.public_key }))
                    .collect();
                let entries: Vec<Value> = self
                    .cell_servers(id)
                    .filter(|s| s.has("entry"))
                    .map(|s| json!({ "server": s.id, "cell": id, "site": s.site, "address": s.address, "public_key": s.public_key }))
                    .collect();
                let silent = self.is_unreachable(id).is_some();
                let issued = if silent { t - 30 * HOUR } else { t - 40 * MINUTE };
                let sigs: Vec<Value> = voters
                    .iter()
                    .take(if id == "sao-paulo" { 1 } else { voters.len() })
                    .map(|v| json!({ "server": v["server"], "signature": hex(v["server"].as_str().unwrap_or("").len() as u64, 88) }))
                    .collect();
                json!({
                    "cell": id, "name": c.name, "zone": c.zone, "city": c.city, "geo": c.geo,
                    "guardians": c.guardians.iter().map(|g| g.cell.clone()).collect::<Vec<_>>(),
                    "proof": { "root": hex(id.len() as u64 + 3, 88) },
                    "section": { "section": { "cell": id, "issued_ms": issued, "expires_ms": issued + 24 * HOUR, "voters": voters, "entries": entries }, "signatures": sigs },
                })
            })
            .collect();
        json!({ "comb": comb, "root_public": hex(77, 64), "issued_ms": t - 40 * MINUTE, "cells": cells })
    }

    fn sdk_units(&self, q: &BTreeMap<String, String>) -> Value {
        let limit: usize = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(200);
        let units: Vec<&SdkUnit> = self
            .extra
            .units
            .iter()
            .filter(|u| q.get("level").is_none_or(|v| &u.level == v))
            .filter(|u| q.get("app").is_none_or(|v| &u.app == v))
            .filter(|u| q.get("cell").is_none_or(|v| &u.home == v))
            .filter(|u| q.get("kind").is_none_or(|v| u.kind.contains(v.as_str())))
            .take(limit)
            .collect();
        json!({ "units": units })
    }

    fn find_unit(&mut self, b: &Value) -> Result<usize, ApiErr> {
        self.extra
            .units
            .iter()
            .position(|u| {
                u.level == s(b, "level")
                    && u.app == s(b, "app")
                    && u.kind == s(b, "kind")
                    && u.unit == s(b, "unit")
            })
            .ok_or_else(|| not_found("no such unit"))
    }

    fn deliver(&mut self, a: &Alert, event: &str) {
        let t = now();
        let chans: Vec<AlertChannel> = self
            .state
            .channels
            .values()
            .filter(|c| c.enabled)
            .cloned()
            .collect();
        for c in chans {
            if severity_rank(&a.severity) < severity_rank(&c.min_severity) {
                continue;
            }
            let ok = self
                .extra
                .channel_secrets
                .get(&c.id)
                .is_none_or(|s| s != "missing");
            self.extra.deliveries.insert(
                0,
                OpsDelivery {
                    alert: a.id.clone(),
                    channel: c.id.clone(),
                    event: event.into(),
                    ok,
                    detail: if ok {
                        "delivered".into()
                    } else {
                        "no credentials in the secret store".into()
                    },
                    at_ms: t,
                    cell: a.cell.clone(),
                    severity: a.severity.clone(),
                    key: a.key.clone(),
                    drill: None,
                    server: None,
                },
            );
        }
    }

    pub(super) fn route_extra(
        &mut self,
        method: &str,
        seg: &[&str],
        q: &BTreeMap<String, String>,
        body: &Value,
    ) -> Option<Result<Value, ApiErr>> {
        let t = now();
        Some(match (method, seg) {
            ("GET", ["releases"]) => Ok(self.release_views(q)),
            ("GET", ["net", "status"]) => to(&self.net_status()),
            ("GET", ["net", "tunnels"]) => to(&self.net_tunnels()),
            ("PUT", ["net", "tunnels", a, b]) => {
                if a == b {
                    return Some(Err(ApiErr::new(
                        400,
                        "bad_request",
                        "a tunnel needs two different servers",
                    )));
                }
                for x in [a, b] {
                    if !self.state.servers.contains_key(*x) {
                        return Some(Err(not_found(&format!("no server {x}"))));
                    }
                }
                let classes = body.get("classes").cloned().unwrap_or(json!([]));
                let cell = self.state.servers.get(*a).map(|x| x.cell.clone());
                Ok(self.record_action(
                    json!({ "type": "tunnel_set", "a": a, "b": b, "classes": classes }),
                    cell,
                ))
            }
            ("POST", ["net", "devices"]) => {
                let d = s(body, "device").trim().to_lowercase().replace(' ', "-");
                if d.is_empty() {
                    return Some(Err(ApiErr::new(400, "bad_request", "name the device")));
                }
                let identity = format!("admin.{}.{d}", self.admin.id);
                self.extra.devices.push(identity.clone());
                self.version += 1;
                Ok(json!({
                    "identity": identity,
                    "jwt": format!("eyJhbGciOiJFUzI1NiIsImtpZCI6ImRlbW8ifQ.{}.{}", hex(t, 120), hex(t + 1, 86)),
                }))
            }
            ("GET", ["secrets"]) => to(&self.secret_list()),
            ("POST", ["secrets", "rotate"]) => {
                let scope = body
                    .get("scope")
                    .cloned()
                    .unwrap_or(json!({ "kind": "comb" }));
                let reason = s(body, "reason").to_string();
                for (k, v) in self.state.secrets.iter_mut() {
                    if v.name.contains("password") {
                        v.version += 1;
                        v.set = h(t);
                        self.extra.store_versions.insert(k.clone(), v.version);
                    }
                }
                Ok(self.record_action(
                    json!({ "type": "secrets_rotate", "scope": scope, "reason": reason }),
                    None,
                ))
            }
            ("PUT", ["secrets", level, app, name]) => {
                if !self.state.levels.contains_key(*level) {
                    return Some(Err(not_found(&format!("no level {level}"))));
                }
                let app = (*app != "-").then(|| app.to_string());
                let k = secret_key(level, app.as_deref(), name);
                let v = self.state.secrets.get(&k).map(|x| x.version).unwrap_or(0) + 1;
                self.extra.store_versions.insert(k, v);
                Ok(self.record_action(
                    json!({ "type": "secret_set", "level": level, "app": app, "name": name, "version": v, "source": "admin" }),
                    None,
                ))
            }
            ("DELETE", ["secrets", level, app, name]) => {
                let app = (*app != "-").then(|| app.to_string());
                let k = secret_key(level, app.as_deref(), name);
                if !self.state.secrets.contains_key(&k) {
                    return Some(Err(not_found(&format!("no secret {name}"))));
                }
                self.extra.store_versions.remove(&k);
                Ok(self.record_action(
                    json!({ "type": "secret_remove", "level": level, "app": app, "name": name }),
                    None,
                ))
            }
            ("GET", ["vault"]) => match q.get("cell").filter(|c| **c != self.me.cell) {
                Some(cell) => to(&self.remote_vault_status(cell)),
                None => to(&self.vault_status()),
            },
            ("GET", ["certs"]) => to(&self.cert_views()),
            ("PUT", ["certs", d]) => {
                let mode = if body.get("chain_pem").is_some() {
                    json!({ "mode": "uploaded", "secret_ref": format!("openbao:comb/certs/{d}") })
                } else {
                    json!({ "mode": s(body, "mode") })
                };
                if body.get("chain_pem").is_some() {
                    self.state.cert_status.insert(
                        d.to_string(),
                        CertStatus {
                            domain: d.to_string(),
                            not_after_ms: t + 365 * DAY,
                            fingerprint: hex(t, 64),
                            issuer: "Uploaded".into(),
                            server: self.me.server.clone(),
                            at: h(t),
                        },
                    );
                }
                Ok(self.record_action(
                    json!({ "type": "cert_set", "domain": d, "mode": mode }),
                    None,
                ))
            }
            ("POST", ["certs", d, "renew"]) => {
                let Some(st) = self.state.cert_status.get_mut(*d) else {
                    return Some(Err(not_found(&format!("no certificate for {d}"))));
                };
                st.not_after_ms = t + 90 * DAY;
                st.at = h(t);
                st.fingerprint = hex(t, 64);
                let srv = st.server.clone();
                let a = json!({ "type": "cert_issued", "domain": d, "not_after_ms": t + 90 * DAY, "server": srv });
                let id = self.push_entry(
                    a,
                    Author {
                        kind: "node".into(),
                        id: Some(srv),
                    },
                    Some(self.me.cell.clone()),
                    true,
                );
                self.version += 1;
                Ok(json!({ "ok": true, "entry": id }))
            }
            ("GET", ["dns"]) => to(&self.dns_view()),
            ("GET", ["dns", "records"]) => to(&self.dns_records()),
            ("PUT", ["dns"]) => {
                let mut mode = body.clone();
                if let Some(m) = mode.as_object_mut()
                    && (m.remove("token").is_some() || s(body, "mode") == "provider")
                {
                    m.insert("secret_ref".into(), json!("openbao:comb/dns/cloudflare"));
                }
                Ok(self.record_action(json!({ "type": "dns_set", "mode": mode }), None))
            }
            ("GET", ["services"]) => {
                if let Some(c) = q.get("cell")
                    && !self.state.cells.contains_key(c)
                {
                    return Some(Err(not_found(&format!("no cell {c}"))));
                }
                Ok(self.services_view(q.get("cell")))
            }
            ("GET", ["services", "backups"]) => to(&self.backup_views(q.get("cell"))),
            ("GET", ["services", "apps", level, app, "connection"]) => {
                self.connection(level, app, q.get("cell"))
            }
            ("POST", ["services", "backups", "run"])
            | ("POST", ["services", "restore-checks", "run"]) => {
                let check = seg[1] == "restore-checks";
                let cell = s(body, "cell").to_string();
                if self.is_unreachable(&cell).is_some() {
                    return Some(Err(ApiErr::new(
                        503,
                        "unavailable",
                        format!("{cell} is unreachable"),
                    )));
                }
                let writer = self
                    .cell_servers(&cell)
                    .find(|x| x.has("voter") && x.state.state == "active")
                    .map(|x| x.id.clone());
                let Some(writer) = writer else {
                    return Some(Ok(json!({ "accepted": [] })));
                };
                let mut job = body.clone();
                job["check"] = json!(check);
                job["kind"] = json!(if body.get("kind").is_some() {
                    s(body, "kind")
                } else {
                    "incr"
                });
                self.extra.jobs.push((self.ticks + 4, job));
                Ok(json!({ "accepted": [writer] }))
            }
            ("GET", ["ops", "channels"]) => to(&self.ops_channels()),
            ("PUT", ["ops", "channels", id, "secret"]) => {
                if !self.state.channels.contains_key(*id) {
                    return Some(Err(not_found(&format!("no channel {id}"))));
                }
                self.extra
                    .channel_secrets
                    .insert(id.to_string(), "set".into());
                let v = self
                    .state
                    .channels
                    .get(*id)
                    .and_then(|c| c.secret_ref.as_ref())
                    .and_then(|r| r.rsplit('#').next())
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(0)
                    + 1;
                let mut ch = self.state.channels.get(*id).cloned().unwrap_or_default();
                ch.secret_ref = Some(format!("openbao:comb/alerting/{id}#{v}"));
                self.record_action(json!({ "type": "alert_channel_set", "channel": ch }), None);
                let stored: Vec<String> = self
                    .state
                    .live_servers()
                    .filter(|x| x.has("voter") && self.up(x))
                    .map(|x| x.id.clone())
                    .collect();
                let failed: Vec<String> = self
                    .state
                    .live_servers()
                    .filter(|x| x.has("voter") && !self.up(x) && x.state.state != "dead")
                    .map(|x| x.id.clone())
                    .collect();
                Ok(json!({ "stored": stored, "failed": failed }))
            }
            ("POST", ["ops", "channels", id, "test"]) => {
                let Some(ch) = self.state.channels.get(*id).cloned() else {
                    return Some(Err(not_found(&format!("no channel {id}"))));
                };
                let ok = self
                    .extra
                    .channel_secrets
                    .get(*id)
                    .is_none_or(|s| s != "missing");
                let to_addr = if s(body, "to").is_empty() {
                    ch.target.clone()
                } else {
                    s(body, "to").to_string()
                };
                let detail = if ok {
                    format!(
                        "test sent{}",
                        if to_addr.is_empty() {
                            String::new()
                        } else {
                            format!(" to {to_addr}")
                        }
                    )
                } else {
                    "no credentials in the secret store".to_string()
                };
                self.extra.deliveries.insert(
                    0,
                    OpsDelivery {
                        alert: String::new(),
                        channel: ch.id.clone(),
                        event: "test".into(),
                        ok,
                        detail: detail.clone(),
                        at_ms: t,
                        cell: Some(self.me.cell.clone()),
                        severity: "info".into(),
                        key: "test".into(),
                        drill: None,
                        server: None,
                    },
                );
                self.version += 1;
                Ok(json!({ "ok": ok, "simulated": false, "detail": detail }))
            }
            ("POST", ["ops", "alerts", id, "ack"]) => {
                let Some(a) = self.state.alerts.get(*id).cloned() else {
                    return Some(Err(not_found(&format!("no alert {id}"))));
                };
                if let Some(k) = &a.acked {
                    return Some(Err(ApiErr::new(
                        409,
                        "already_acknowledged",
                        format!("{} acknowledged it already", k.admin),
                    )));
                }
                if a.resolved.is_some() {
                    return Some(Err(ApiErr::new(409, "resolved", "the alert is resolved")));
                }
                self.deliver(&a, "acknowledged");
                Ok(self.record_action(
                    json!({ "type": "alert_ack", "alert": id, "admin": self.admin.id }),
                    a.cell.clone(),
                ))
            }
            ("GET", ["ops", "deliveries"]) => {
                let limit: usize = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(100);
                let list: Vec<&OpsDelivery> = self
                    .extra
                    .deliveries
                    .iter()
                    .filter(|d| q.get("channel").is_none_or(|c| &d.channel == c))
                    .filter(|d| q.get("alert").is_none_or(|c| &d.alert == c))
                    .take(limit)
                    .collect();
                to(&list)
            }
            ("GET", ["sdk", "units"]) => Ok(self.sdk_units(q)),
            ("GET", ["sdk", "names"]) => Ok(json!({ "names": self.extra.names })),
            ("GET", ["sdk", "queues"]) => Ok(self.sdk_queues()),
            ("GET", ["sdk", "cellmap"]) => Ok(self.sdk_cellmap()),
            ("POST", ["sdk", "relocate"]) => {
                let i = match self.find_unit(body) {
                    Ok(i) => i,
                    Err(e) => return Some(Err(e)),
                };
                let u = self.extra.units[i].clone();
                let to_cell = s(body, "to").to_string();
                if to_cell == u.home {
                    return Some(Err(ApiErr::new(
                        400,
                        "bad_request",
                        "the unit already lives there",
                    )));
                }
                if self.is_unreachable(&to_cell).is_some() {
                    return Some(Err(ApiErr::new(
                        503,
                        "unavailable",
                        format!("{to_cell} is unreachable"),
                    )));
                }
                let id = format!("rel-{}", hex(t, 8));
                self.extra.relocations.insert(
                    0,
                    json!({ "id": id, "app": { "level": u.level, "app": u.app }, "unit": { "kind": u.kind, "unit": u.unit }, "from": u.home, "to": to_cell, "epoch": u.epoch, "new_epoch": u.epoch + 1, "state": "fencing", "coordinator": self.me.server, "target": format!("{}-a-1", &to_cell[..3]), "at_ms": t }),
                );
                self.version += 1;
                Ok(json!({ "relocation": id, "state": "fencing" }))
            }
            ("POST", ["sdk", "failover"]) => {
                let i = match self.find_unit(body) {
                    Ok(i) => i,
                    Err(e) => return Some(Err(e)),
                };
                let to_cell = s(body, "to").to_string();
                let home = self.extra.units[i].home.clone();
                let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);
                if self.is_unreachable(&home).is_none()
                    && self
                        .state
                        .cells
                        .get(&home)
                        .is_none_or(|c| c.quarantined.is_none())
                    && !force
                    && home != "sao-paulo"
                {
                    return Some(Err(ApiErr::new(
                        409,
                        "home_alive",
                        format!("{home} still answers; relocate the unit or force the failover"),
                    )));
                }
                let u = &mut self.extra.units[i];
                u.home = to_cell.clone();
                u.epoch += 1;
                let a = json!({ "type": "unit_home_set", "app": { "level": u.level, "app": u.app }, "unit": { "kind": u.kind, "unit": u.unit }, "cell": to_cell, "epoch": u.epoch });
                Ok({
                    let mut r = self.record_action(a, Some(to_cell));
                    r["place"] = json!("here");
                    r
                })
            }
            ("POST", ["sdk", "relocations", id, "abort"]) => {
                let Some(r) = self
                    .extra
                    .relocations
                    .iter_mut()
                    .find(|r| s(r, "id") == *id)
                else {
                    return Some(Err(not_found(&format!("no relocation {id}"))));
                };
                if matches!(s(r, "state"), "activated" | "done") {
                    return Some(Err(ApiErr::new(
                        409,
                        "too_late",
                        "the target has activated the unit",
                    )));
                }
                r["state"] = json!("aborted");
                r["error"] = json!(format!("aborted by {}", self.admin.id));
                self.version += 1;
                Ok(json!({ "state": "aborted" }))
            }
            ("POST", ["sdk", "names", "release"]) => {
                let before = self.extra.names.len();
                self.extra.names.retain(|n| {
                    !(n.level == s(body, "level")
                        && n.app == s(body, "app")
                        && n.space == s(body, "space")
                        && n.name == s(body, "name"))
                });
                if before == self.extra.names.len() {
                    return Some(Err(not_found("no such name")));
                }
                Ok(self.record_action(
                    json!({ "type": "name_release", "app": { "level": s(body, "level"), "app": s(body, "app") }, "space": s(body, "space"), "name": s(body, "name") }),
                    None,
                ))
            }
            _ => return None,
        })
    }

    pub(super) fn tick_extra(&mut self) -> bool {
        let t = now();
        let mut changed = false;
        let ticks = self.ticks;
        let due: Vec<Value> = self
            .extra
            .jobs
            .iter()
            .filter(|(at, _)| *at <= ticks)
            .map(|(_, j)| j.clone())
            .collect();
        self.extra.jobs.retain(|(at, _)| *at > ticks);
        for job in due {
            let cell = s(&job, "cell").to_string();
            let check = job.get("check").and_then(Value::as_bool).unwrap_or(false);
            let scope_level = s(&job, "scope").rsplit_once('-').map(|x| x.1.to_string());
            let keys: Vec<String> = self
                .state
                .backups
                .iter()
                .filter(|(_, r)| r.cell == cell && r.service.starts_with("postgresql"))
                .filter(|(_, r)| {
                    scope_level
                        .as_ref()
                        .is_none_or(|l| r.service.ends_with(l.as_str()))
                })
                .filter(|(_, r)| job.get("repo").is_none() || r.repo == s(&job, "repo"))
                .map(|(k, _)| k.clone())
                .collect();
            let author = Author {
                kind: "node".into(),
                id: self
                    .cell_servers(&cell)
                    .find(|x| x.has("voter"))
                    .map(|x| x.id.clone()),
            };
            for k in keys {
                let Some(r) = self.state.backups.get(&k).cloned() else {
                    continue;
                };
                let a = if check {
                    json!({ "type": "restore_checked", "cell": r.cell, "service": r.service, "repo": r.repo, "ok": true, "duration_ms": 180_000 + (rnd() * 300_000.0) as u64, "detail": "restored and checked: row counts match" })
                } else {
                    let kind = s(&job, "kind").to_string();
                    let size = if kind == "full" {
                        5_400_000_000 + (rnd() * 1e9) as u64
                    } else {
                        120_000_000 + (rnd() * 3e8) as u64
                    };
                    json!({ "type": "backup_done", "cell": r.cell, "service": r.service, "repo": r.repo, "kind": kind, "ok": true, "size_bytes": size, "duration_ms": 30_000 + (rnd() * 200_000.0) as u64, "detail": "" })
                };
                self.apply(&a);
                self.push_entry(a, author.clone(), Some(cell.clone()), true);
                changed = true;
            }
        }
        for r in self.extra.relocations.iter_mut() {
            let st = s(r, "state").to_string();
            if let Some(i) = REL_STEPS.iter().position(|x| *x == st)
                && st != "done"
                && rnd() < 0.35
            {
                r["state"] = json!(REL_STEPS[i + 1]);
                r["at_ms"] = json!(t);
                changed = true;
                if REL_STEPS[i + 1] == "done" {
                    let unit = s(&r["unit"], "unit").to_string();
                    let to_cell = s(r, "to").to_string();
                    if let Some(u) = self.extra.units.iter_mut().find(|u| u.unit == unit) {
                        u.home = to_cell;
                        u.epoch += 1;
                    }
                }
            }
        }
        self.extra.upgrade_pace += 1;
        if self.extra.upgrade_pace >= 30 {
            self.extra.upgrade_pace = 0;
            if let Some(u) = self
                .state
                .upgrades
                .values_mut()
                .find(|u| !matches!(u.state.state.as_str(), "done" | "rolled_back"))
            {
                let next = match (u.state.state.as_str(), u.state.wave, u.state.of) {
                    ("wave", Some(w), Some(of)) if w < of => ReleaseState {
                        state: "wave".into(),
                        wave: Some(w + 1),
                        of: Some(of),
                        ..Default::default()
                    },
                    _ => rs("done"),
                };
                u.state = next.clone();
                u.updated = h(t);
                u.history.push(ReleaseStep {
                    at: h(t),
                    state: next.clone(),
                });
                let id = u.id.clone();
                let version = u.version.clone();
                if next.state == "wave" || next.state == "done" {
                    let servers = self.state.servers.clone();
                    for (sid, rep) in self.reports.iter_mut() {
                        let cell = servers.get(sid).map(|x| x.cell.as_str()).unwrap_or("");
                        if next.state == "done" || cell == "virginia" || cell == "sao-paulo" {
                            rep.version = version.clone();
                            for x in rep.services.iter_mut().filter(|x| x.name == "celliary") {
                                x.role = version.clone();
                                x.detail = format!("running {version}");
                            }
                        }
                    }
                }
                let a = json!({ "type": "upgrade_progress", "upgrade": id, "state": next });
                self.push_entry(
                    a,
                    Author {
                        kind: "controller".into(),
                        id: Some(self.me.cell.clone()),
                    },
                    Some(self.me.cell.clone()),
                    true,
                );
                changed = true;
            }
        }
        changed
    }

    pub(super) fn apply_extra(&mut self, a: &Value, at: Hlc) {
        let st = &mut self.state;
        match s(a, "type") {
            "tunnel_set" => {
                let key = tunnel_key(s(a, "a"), s(a, "b"));
                let classes: Vec<String> = a
                    .get("classes")
                    .and_then(|c| serde_json::from_value(c.clone()).ok())
                    .unwrap_or_default();
                if classes.is_empty() {
                    st.tunnels.remove(&key);
                } else {
                    let (x, y) = key.split_once('|').unwrap_or(("", ""));
                    st.tunnels.insert(
                        key.clone(),
                        TunnelInfo {
                            a: x.into(),
                            b: y.into(),
                            classes,
                            set: at,
                        },
                    );
                }
            }
            "secret_set" => {
                let app = a.get("app").and_then(Value::as_str).map(str::to_string);
                let k = secret_key(s(a, "level"), app.as_deref(), s(a, "name"));
                st.secrets.insert(
                    k,
                    SecretInfo {
                        level: s(a, "level").into(),
                        app,
                        name: s(a, "name").into(),
                        version: a.get("version").and_then(Value::as_u64).unwrap_or(1),
                        set: at,
                    },
                );
            }
            "secret_remove" => {
                let app = a.get("app").and_then(Value::as_str);
                st.secrets
                    .remove(&secret_key(s(a, "level"), app, s(a, "name")));
            }
            "backup_done" => {
                if let Ok(mut r) = serde_json::from_value::<BackupRecord>(a.clone()) {
                    r.at = at;
                    let k = backup_key(&r.cell, &r.service, &r.repo);
                    if r.ok {
                        st.backups_ok.insert(k.clone(), r.clone());
                    }
                    st.backups.insert(k, r);
                }
            }
            "restore_checked" => {
                if let Ok(mut r) = serde_json::from_value::<RestoreRecord>(a.clone()) {
                    r.at = at;
                    st.restores
                        .insert(backup_key(&r.cell, &r.service, &r.repo), r);
                }
            }
            "guardian_return" => {
                let cell = s(a, "cell").to_string();
                st.takeovers.retain(|x| x.cell != cell);
            }
            "alert_ack" => {
                if let Some(x) = st.alerts.get_mut(s(a, "alert")) {
                    x.acked = Some(Ack {
                        admin: s(a, "admin").into(),
                        at,
                    });
                }
            }
            "alert_channel_set" => {
                if let Some(c) = a
                    .get("channel")
                    .and_then(|c| serde_json::from_value::<AlertChannel>(c.clone()).ok())
                {
                    if c.secret_ref.is_none() && !self.extra.channel_secrets.contains_key(&c.id) {
                        self.extra.channel_secrets.insert(
                            c.id.clone(),
                            if c.kind == "webhook" {
                                "not_needed".into()
                            } else {
                                "missing".into()
                            },
                        );
                    }
                    st.channels.insert(c.id.clone(), c);
                }
            }
            "alert_channel_remove" => {
                st.channels.remove(s(a, "channel"));
            }
            "on_duty_set" => {
                st.duty = a
                    .get("shifts")
                    .and_then(|x| serde_json::from_value(x.clone()).ok())
                    .unwrap_or_default();
            }
            "upgrade_start" => {
                let id = s(a, "upgrade").to_string();
                st.upgrades.insert(
                    id.clone(),
                    Upgrade {
                        id,
                        version: s(a, "version").into(),
                        artifacts: a
                            .get("artifacts")
                            .and_then(|x| serde_json::from_value(x.clone()).ok())
                            .unwrap_or_default(),
                        signature: s(a, "signature").into(),
                        state: rs("planned"),
                        started: at,
                        updated: at,
                        history: vec![ReleaseStep {
                            at,
                            state: rs("planned"),
                        }],
                    },
                );
                self.extra.upgrade_pace = 20;
            }
            "cert_issued" => {
                if let Some(c) = st.cert_status.get_mut(s(a, "domain")) {
                    c.at = at;
                }
            }
            _ => {}
        }
    }

    pub(super) fn describe_extra(&self, a: &Value) -> Vec<String> {
        match s(a, "type") {
            "guardian_return" => {
                let cell = s(a, "cell");
                vec![
                    format!("{cell} serves its own users again."),
                    "The guardian hands back what it wrote while serving, then keeps a copy as before.".into(),
                ]
            }
            "alert_channel_set" => {
                let c = a.get("channel").cloned().unwrap_or(Value::Null);
                let exists = self.state.channels.contains_key(s(&c, "id"));
                vec![
                    format!(
                        "{} {} gets alerts of {} and above.",
                        if exists { "Channel" } else { "New channel" },
                        s(&c, "name"),
                        s(&c, "min_severity")
                    ),
                    if c.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
                        "It is used from the next alert.".into()
                    } else {
                        "It is disabled: nothing is sent through it.".into()
                    },
                ]
            }
            "alert_channel_remove" => vec![
                format!("Channel {} stops getting alerts.", s(a, "channel")),
                "Its credentials stay in the secret store until you rotate them.".into(),
            ],
            "on_duty_set" => {
                let n = a
                    .get("shifts")
                    .and_then(Value::as_array)
                    .map(|x| x.len())
                    .unwrap_or(0);
                vec![
                    format!(
                        "The on-duty schedule has {} from now on.",
                        fmt::plural(n as u64, "shift", "shifts")
                    ),
                    "Unacknowledged critical alerts escalate to whoever is on duty at the time."
                        .into(),
                ]
            }
            "upgrade_start" => vec![
                format!("Celliary {} starts on one server first.", s(a, "version")),
                "Then the rest of its cell, then the other cells in waves.".into(),
                "Any server that fails its health check rolls back and stops the upgrade.".into(),
            ],
            _ => Vec::new(),
        }
    }
}
