use crate::dto::*;
use crate::fmt;
use crate::store::*;
use leptos::prelude::*;
use serde_json::{Value, json};

fn opts(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn get<'a>(v: &'a Values, k: &str) -> &'a str {
    v.get(k).map(|s| s.trim()).unwrap_or("")
}

pub fn role_opts() -> Vec<(String, String)> {
    opts(&[
        ("voter", "Voter"),
        ("worker", "Worker"),
        ("entry", "Entry"),
        ("spare", "Spare"),
    ])
}

pub fn quarantine_server(id: &str) -> ActionSpec {
    let id = id.to_string();
    ActionSpec::form(
        &format!("Quarantine {id}"),
        "Quarantine",
        true,
        vec![
            Field::new("reason", "Reason", FieldKind::Text, "")
                .hint("Shown to other admins and kept in the audit log."),
        ],
        move |v| {
            let r = get(v, "reason");
            if r.is_empty() {
                return Err("Give a reason.".into());
            }
            Ok(json!({ "type": "server_quarantine", "server": id, "reason": r }))
        },
    )
}

pub fn release_server(id: &str) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Release {id}"),
        "Release",
        false,
        json!({ "type": "server_release", "server": id }),
    )
}

pub fn set_roles(id: &str, roles: &[String]) -> ActionSpec {
    let id = id.to_string();
    ActionSpec::form(
        &format!("Roles of {id}"),
        "Set roles",
        false,
        vec![Field::new(
            "roles",
            "Roles",
            FieldKind::Checks(role_opts()),
            roles.join(","),
        )],
        move |v| {
            let roles: Vec<&str> = get(v, "roles")
                .split(',')
                .filter(|x| !x.is_empty())
                .collect();
            if roles.is_empty() {
                return Err("Pick at least one role.".into());
            }
            Ok(json!({ "type": "server_set_roles", "server": id, "roles": roles }))
        },
    )
}

pub fn currency_opts() -> Vec<(String, String)> {
    opts(&[
        ("EUR", "EUR"),
        ("USD", "USD"),
        ("GBP", "GBP"),
        ("CHF", "CHF"),
    ])
}

fn cents(s: &str) -> Result<i64, String> {
    let t = s.replace([',', ' '], "");
    let v: f64 = t
        .parse()
        .map_err(|_| "Enter an amount such as 189.00.".to_string())?;
    if v < 0.0 || !v.is_finite() {
        return Err("The amount cannot be negative.".into());
    }
    Ok((v * 100.0).round() as i64)
}

pub fn set_price(id: &str, price: Option<&Money>) -> ActionSpec {
    let id = id.to_string();
    let amount = price
        .map(|p| format!("{:.2}", p.cents as f64 / 100.0))
        .unwrap_or_default();
    let cur = price
        .map(|p| p.currency.clone())
        .unwrap_or_else(|| "EUR".into());
    ActionSpec::form(
        &format!("Price of {id}"),
        "Set price",
        false,
        vec![
            Field::new("amount", "Monthly amount", FieldKind::Number, amount)
                .hint("Leave empty to remove the price."),
            Field::new(
                "currency",
                "Currency",
                FieldKind::Select(currency_opts()),
                cur,
            ),
        ],
        move |v| {
            let a = get(v, "amount");
            if a.is_empty() {
                return Ok(json!({ "type": "server_set_price", "server": id, "price": null }));
            }
            Ok(
                json!({ "type": "server_set_price", "server": id, "price": { "cents": cents(a)?, "currency": get(v, "currency") } }),
            )
        },
    )
}

pub fn remove_server(id: &str) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Remove {id}"),
        "Remove server",
        true,
        json!({ "type": "server_remove", "server": id }),
    )
    .intro("The server is drained, then leaves the comb. Join it again to bring it back.")
    .then(Route::Map)
}

fn hours_from_now(h: u64) -> String {
    fmt::local_input(fmt::now_ms() + h * 3_600_000)
}

pub fn open_port(target: Value, label: &str) -> ActionSpec {
    ActionSpec::form(
        &format!("Open a port on {label}"),
        "Open port",
        true,
        vec![
            Field::new("port", "Port", FieldKind::Number, ""),
            Field::new(
                "proto",
                "Protocol",
                FieldKind::Select(opts(&[("tcp", "TCP"), ("udp", "UDP")])),
                "tcp",
            ),
            Field::new("note", "Why", FieldKind::Text, ""),
            Field::new("until", "Close at", FieldKind::DateTime, hours_from_now(2))
                .hint("Leave empty to keep it open until someone closes it."),
        ],
        move |v| {
            let port: u64 = get(v, "port")
                .parse()
                .map_err(|_| "Enter a port number.".to_string())?;
            if port == 0 || port > 65535 {
                return Err("The port must be between 1 and 65535.".into());
            }
            let until = fmt::parse_local(get(v, "until"));
            if until.is_some_and(|u| u <= fmt::now_ms()) {
                return Err("The end time is in the past.".into());
            }
            Ok(json!({
                "type": "port_open",
                "rule": { "id": fmt::new_id("port"), "target": target, "port": port, "proto": get(v, "proto"), "until_ms": until, "note": get(v, "note") }
            }))
        },
    )
}

pub fn close_port(p: &PortRule) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Close {}/{}", p.proto, p.port),
        "Close port",
        false,
        json!({ "type": "port_close", "rule": p.id }),
    )
}

pub fn drill_kill(server: &str) -> ActionSpec {
    let server = server.to_string();
    ActionSpec::form(
        &format!("Drill: kill {server}"),
        "Schedule drill",
        false,
        vec![Field::new(
            "at",
            "When",
            FieldKind::DateTime,
            hours_from_now(24),
        )],
        move |v| {
            let at = fmt::parse_local(get(v, "at")).ok_or("Pick a time.")?;
            Ok(
                json!({ "type": "drill_schedule", "drill": fmt::new_id("drill"), "kind": { "kind": "kill_server", "server": server }, "at_ms": at }),
            )
        },
    )
}

pub fn drill_any(state: &CombState, preset_cell: Option<&str>) -> ActionSpec {
    let servers: Vec<(String, String)> = state
        .live_servers()
        .map(|s| (s.id.clone(), format!("{} ({})", s.id, s.cell)))
        .collect();
    let sites: Vec<(String, String)> = state
        .sites
        .values()
        .map(|s| {
            (
                format!("{}|{}", s.cell, s.id),
                format!("{} · {} ({})", s.id, s.name, s.cell),
            )
        })
        .collect();
    let mut pairs = Vec::new();
    for c in state.cells.values() {
        for g in &c.guardians {
            pairs.push((
                format!("{}|{}", c.id, g.cell),
                format!("{} → {} ({})", c.id, g.cell, g.mode),
            ));
        }
    }
    let first_server = servers
        .iter()
        .find(|(id, _)| {
            preset_cell.is_none_or(|c| state.servers.get(id).is_some_and(|s| s.cell == c))
        })
        .map(|s| s.0.clone())
        .unwrap_or_default();
    let first_site = sites
        .iter()
        .find(|(k, _)| preset_cell.is_none_or(|c| k.starts_with(&format!("{c}|"))))
        .map(|s| s.0.clone())
        .unwrap_or_default();
    let first_pair = pairs
        .iter()
        .find(|(k, _)| preset_cell.is_none_or(|c| k.starts_with(&format!("{c}|"))))
        .map(|s| s.0.clone())
        .unwrap_or_default();
    ActionSpec::form(
        "Schedule a drill",
        "Schedule drill",
        false,
        vec![
            Field::new(
                "kind",
                "Drill",
                FieldKind::Select(opts(&[
                    ("kill_server", "Kill a server"),
                    ("cut_site", "Cut a site"),
                    ("cell_failover", "Fail a cell over and back"),
                ])),
                "kill_server",
            ),
            Field::new(
                "server",
                "Server (kill a server)",
                FieldKind::Select(servers),
                first_server,
            ),
            Field::new(
                "site",
                "Site (cut a site)",
                FieldKind::Select(sites),
                first_site,
            ),
            Field::new(
                "pair",
                "Cell and guardian (failover)",
                FieldKind::Select(pairs),
                first_pair,
            ),
            Field::new("at", "When", FieldKind::DateTime, hours_from_now(24))
                .hint("Admins are told in the chat beforehand."),
        ],
        |v| {
            let at = fmt::parse_local(get(v, "at")).ok_or("Pick a time.")?;
            let kind = match get(v, "kind") {
                "cut_site" => {
                    let (cell, site) = get(v, "site").split_once('|').ok_or("Pick a site.")?;
                    json!({ "kind": "cut_site", "cell": cell, "site": site })
                }
                "cell_failover" => {
                    let (cell, g) = get(v, "pair")
                        .split_once('|')
                        .ok_or("Pick a cell and a guardian.")?;
                    json!({ "kind": "cell_failover", "cell": cell, "guardian": g })
                }
                _ => {
                    let s = get(v, "server");
                    if s.is_empty() {
                        return Err("Pick a server.".into());
                    }
                    json!({ "kind": "kill_server", "server": s })
                }
            };
            Ok(
                json!({ "type": "drill_schedule", "drill": fmt::new_id("drill"), "kind": kind, "at_ms": at }),
            )
        },
    )
}

pub fn cancel_drill(id: &str) -> ActionSpec {
    ActionSpec::fixed(
        "Cancel the drill",
        "Cancel drill",
        false,
        json!({ "type": "drill_update", "drill": id, "state": { "state": "stopped", "reason": "cancelled" } }),
    )
}

pub fn quarantine_cell(id: &str) -> ActionSpec {
    let id = id.to_string();
    ActionSpec::form(
        &format!("Quarantine {id}"),
        "Quarantine cell",
        true,
        vec![Field::new("reason", "Reason", FieldKind::Text, "")],
        move |v| {
            let r = get(v, "reason");
            if r.is_empty() {
                return Err("Give a reason.".into());
            }
            Ok(json!({ "type": "cell_quarantine", "cell": id, "reason": r }))
        },
    )
}

pub fn release_cell(id: &str) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Release {id}"),
        "Release cell",
        false,
        json!({ "type": "cell_release", "cell": id }),
    )
}

pub fn spare_rule(id: &str, current: u32) -> ActionSpec {
    let id = id.to_string();
    ActionSpec::form(
        &format!("Spare rule of {id}"),
        "Set rule",
        false,
        vec![
            Field::new(
                "n",
                "Spare servers per site",
                FieldKind::Number,
                current.to_string(),
            )
            .hint("Celliary alerts when a site has fewer."),
        ],
        move |v| {
            let n: u32 = get(v, "n")
                .parse()
                .map_err(|_| "Enter a number.".to_string())?;
            if n > 10 {
                return Err("At most 10 per site.".into());
            }
            Ok(json!({ "type": "cell_set_spare_rule", "cell": id, "spares_per_site": n }))
        },
    )
}

pub fn set_guardians(cell: &str, guardians: &[Guardian]) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Guardians of {cell}"),
        "Set guardians",
        false,
        json!({ "type": "cell_set_guardians", "cell": cell, "guardians": guardians }),
    )
}

pub fn failover(cell: &str, choices: Vec<(String, String)>, best: &str) -> ActionSpec {
    let cell = cell.to_string();
    ActionSpec::form(
        &format!("Fail {cell} over to a guardian"),
        "Take over",
        true,
        vec![Field::new("guardian", "Guardian", FieldKind::Select(choices), best)],
        move |v| {
            let g = get(v, "guardian");
            if g.is_empty() {
                return Err("Pick a guardian.".into());
            }
            Ok(json!({ "type": "guardian_takeover", "cell": cell, "guardian": g }))
        },
    )
    .intro("The guardian starts serving this cell's users from its copies. Decide this only when the cell is really lost.")
}

pub fn level_create(state: &CombState, from: Option<&str>) -> ActionSpec {
    let levels: Vec<(String, String)> =
        std::iter::once(("".to_string(), "No: a new empty level".to_string()))
            .chain(
                state
                    .levels
                    .values()
                    .map(|l| (l.id.clone(), format!("Copy of {}", l.name))),
            )
            .collect();
    let staging = from.is_some();
    let id0 = from
        .map(|f| {
            if f == "production" {
                "staging".to_string()
            } else {
                format!("{f}-staging")
            }
        })
        .unwrap_or_default();
    let name0 = from.map(|f| format!("Staging of {f}")).unwrap_or_default();
    ActionSpec::form(
        if staging {
            "Create staging from production"
        } else {
            "Create a level"
        },
        "Create level",
        false,
        vec![
            Field::new("id", "Level id", FieldKind::Mono, id0)
                .hint("Lowercase letters, digits and '-'."),
            Field::new("name", "Name", FieldKind::Text, name0),
            Field::new(
                "from",
                "Staging of",
                FieldKind::Select(levels),
                from.unwrap_or(""),
            ),
            Field::new(
                "share",
                "Resource share, %",
                FieldKind::Number,
                if staging { "25" } else { "100" },
            ),
            Field::new(
                "priority",
                "Priority",
                FieldKind::Number,
                if staging { "10" } else { "50" },
            )
            .hint("When resources run short, lower priority is squeezed first."),
        ],
        |v| {
            let id = get(v, "id");
            if !fmt::valid_id(id) {
                return Err("The id must start with a letter and use a-z, 0-9 and '-'.".into());
            }
            let name = if get(v, "name").is_empty() {
                id
            } else {
                get(v, "name")
            };
            let share: u8 = get(v, "share")
                .parse()
                .map_err(|_| "Enter a share from 1 to 100.".to_string())?;
            let priority: i32 = get(v, "priority")
                .parse()
                .map_err(|_| "Enter a priority.".to_string())?;
            let from = get(v, "from");
            let kind = if from.is_empty() {
                json!({ "kind": "production" })
            } else {
                json!({ "kind": "staging", "from": from })
            };
            Ok(json!({
                "type": "level_create", "level": id, "name": name, "kind": kind, "priority": priority, "servers": null,
                "domain_prefix": if from.is_empty() { Value::Null } else { json!("stage") }, "resource_share": share.clamp(1, 100)
            }))
        },
    )
}

pub fn remove_level(id: &str) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Remove level {id}"),
        "Remove level",
        true,
        json!({ "type": "level_remove", "level": id }),
    )
}

pub fn remove_app(level: &str, app: &str) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Remove {app} from {level}"),
        "Remove application",
        true,
        json!({ "type": "app_remove", "level": level, "app": app }),
    )
}

pub fn deploy_released(level: &str, app: &str, manifest: &str, version: &str) -> ActionSpec {
    let c = ctx();
    let deploy = json!({ "type": "app_deploy", "level": level, "app": app, "manifest": manifest, "version": version });
    let (name, ver) = (app.to_string(), version.to_string());
    let note = format!(
        "Then version {version} is deployed. A server switches to it only when the release reaches it."
    );
    ActionSpec::fixed(
        &format!("Release {app} {version}"),
        "Start release",
        false,
        json!({ "type": "release_start", "release": fmt::new_id("rel"), "level": level, "app": app, "version": version, "from_version": null }),
    )
    .notes(&[note.as_str()])
    .then(Route::Releases)
    .done(move |_| {
        let (deploy, name, ver) = (deploy.clone(), name.clone(), ver.clone());
        leptos::task::spawn_local(async move {
            let body = json!({ "action": deploy, "split_confirmed": false });
            match crate::api::post::<ActionResult>("/actions", &body).await {
                Ok(_) => c.toast(
                    Tone::Good,
                    format!("Release of {name} {ver} started"),
                    Some("It moves on by itself: one server first, then the rest.".into()),
                    None,
                ),
                Err(e) => c.toast(
                    Tone::Bad,
                    format!("{name} {ver} was not deployed"),
                    Some(format!("The release waits for this version. {}", e.text())),
                    None,
                ),
            }
            c.bump();
            refresh_overview();
            refresh_state();
        });
    })
}

pub fn deploy(level: &str, app: &str, manifest: &str, version: &str) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Deploy {app} {version}"),
        "Deploy",
        false,
        json!({ "type": "app_deploy", "level": level, "app": app, "manifest": manifest, "version": version }),
    )
}

pub fn admin_grant(state: &CombState) -> ActionSpec {
    let mut scopes = vec![("comb".to_string(), "Whole comb".to_string())];
    let zones: std::collections::BTreeSet<String> =
        state.cells.values().map(|c| c.zone.clone()).collect();
    scopes.extend(
        zones
            .into_iter()
            .map(|z| (format!("zone:{z}"), format!("Zone {z}"))),
    );
    scopes.extend(
        state
            .levels
            .values()
            .map(|l| (format!("level:{}", l.id), format!("Level {}", l.name))),
    );
    ActionSpec::form(
        "Grant an admin",
        "Grant",
        false,
        vec![
            Field::new("id", "Admin id", FieldKind::Mono, ""),
            Field::new("name", "Name", FieldKind::Text, ""),
            Field::new(
                "role",
                "Role",
                FieldKind::Select(opts(&[
                    ("viewer", "Viewer: sees everything in scope"),
                    ("operator", "Operator: runs actions"),
                    ("admin", "Admin: also grants rights"),
                ])),
                "operator",
            ),
            Field::new("scope", "Scope", FieldKind::Select(scopes), "comb"),
            Field::new(
                "adapters",
                "Sign-in adapters",
                FieldKind::Checks(opts(&[
                    ("passkey", "Passkey"),
                    ("hardware_key", "Hardware key"),
                    ("key_file", "Key file"),
                    ("password", "Password"),
                    ("otp", "One-time code"),
                ])),
                "passkey",
            )
            .hint("Password with a one-time code is the weakest choice."),
        ],
        |v| {
            let id = get(v, "id");
            if !fmt::valid_id(id) {
                return Err("The id must start with a letter and use a-z, 0-9 and '-'.".into());
            }
            let name = get(v, "name");
            if name.is_empty() {
                return Err("Enter a name.".into());
            }
            let scope = match get(v, "scope").split_once(':') {
                Some((k, i)) => json!({ "kind": k, "id": i }),
                None => json!({ "kind": "comb" }),
            };
            let adapters: Vec<&str> = get(v, "adapters")
                .split(',')
                .filter(|x| !x.is_empty())
                .collect();
            if adapters.is_empty() {
                return Err("Pick at least one adapter.".into());
            }
            Ok(
                json!({ "type": "admin_grant", "admin": id, "name": name, "role": get(v, "role"), "scope": scope, "public_key": null, "adapters": adapters }),
            )
        },
    )
}

pub fn admin_revoke(id: &str) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Revoke {id}"),
        "Revoke",
        true,
        json!({ "type": "admin_revoke", "admin": id }),
    )
}

pub fn cost_set(state: &CombState, item: Option<&CostItem>, cell: Option<&str>) -> ActionSpec {
    let scopes: Vec<(String, String)> =
        std::iter::once(("comb".to_string(), "Whole comb".to_string()))
            .chain(
                state
                    .cells
                    .values()
                    .map(|c| (c.id.clone(), format!("Cell {}", c.name))),
            )
            .collect();
    let id = item
        .map(|i| i.id.clone())
        .unwrap_or_else(|| fmt::new_id("cost"));
    let scope0 = item
        .and_then(|i| i.scope.cell.clone())
        .or(cell.map(str::to_string))
        .unwrap_or_else(|| "comb".into());
    let name0 = item.map(|i| i.name.clone()).unwrap_or_default();
    let amount0 = item
        .map(|i| format!("{:.2}", i.monthly.cents as f64 / 100.0))
        .unwrap_or_default();
    let cur0 = item
        .map(|i| i.monthly.currency.clone())
        .unwrap_or_else(|| "EUR".into());
    ActionSpec::form(
        if item.is_some() {
            "Edit a cost item"
        } else {
            "Add a cost item"
        },
        "Save",
        false,
        vec![
            Field::new("name", "What", FieldKind::Text, name0),
            Field::new("scope", "Paid by", FieldKind::Select(scopes), scope0),
            Field::new("amount", "Monthly amount", FieldKind::Number, amount0)
                .hint("For a yearly item, divide by 12."),
            Field::new(
                "currency",
                "Currency",
                FieldKind::Select(currency_opts()),
                cur0,
            ),
        ],
        move |v| {
            let name = get(v, "name");
            if name.is_empty() {
                return Err("Say what it is.".into());
            }
            let a = get(v, "amount");
            if a.is_empty() {
                return Err("Enter a monthly amount.".into());
            }
            let scope = match get(v, "scope") {
                "comb" | "" => json!({ "kind": "comb" }),
                c => json!({ "kind": "cell", "cell": c }),
            };
            Ok(
                json!({ "type": "cost_set", "item": { "id": id, "scope": scope, "name": name, "monthly": { "cents": cents(a)?, "currency": get(v, "currency") } } }),
            )
        },
    )
}

pub fn cost_remove(item: &CostItem) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Remove {}", item.name),
        "Remove",
        false,
        json!({ "type": "cost_remove", "item": item.id }),
    )
}

pub fn dns_set(current: Option<&Value>) -> ActionSpec {
    let mode0 = current
        .and_then(|m| m.get("mode"))
        .and_then(Value::as_str)
        .unwrap_or("manual")
        .to_string();
    let had_token = mode0 == "provider";
    ActionSpec::call(
        "DNS mode",
        "Set DNS mode",
        false,
        vec![
            Field::new(
                "mode",
                "Mode",
                FieldKind::Select(opts(&[
                    ("provider", "Through Cloudflare's API"),
                    ("manual", "Records created by hand"),
                    ("own", "Celliary's own DNS on entry servers"),
                ])),
                mode0,
            ),
            Field::new("token", "Cloudflare API token", FieldKind::Secret, "").hint(if had_token {
                "Leave empty to keep the token already stored. It goes to OpenBao and is never shown again."
            } else {
                "Needed for the provider mode. It goes to OpenBao and is never shown again."
            }),
        ],
        move |v| {
            let body = match get(v, "mode") {
                "provider" => {
                    let t = get(v, "token");
                    if t.is_empty() && !had_token {
                        return Err("Paste the API token.".into());
                    }
                    if t.is_empty() {
                        json!({ "mode": "provider", "provider": "cloudflare" })
                    } else {
                        json!({ "mode": "provider", "provider": "cloudflare", "token": t })
                    }
                }
                "own" => json!({ "mode": "own" }),
                _ => json!({ "mode": "manual" }),
            };
            Ok(request("PUT", "/dns", body))
        },
    )
    .notes(&[
        "Celliary keeps the records of every public domain in the chosen mode.",
        "Existing records stay until the new mode has written its own.",
    ])
}

pub fn cert_set(domain: Option<&str>, mode: Option<&str>) -> ActionSpec {
    let m0 = mode.unwrap_or("acme_http").to_string();
    let fixed = domain.map(str::to_string);
    let mut fields = Vec::new();
    if fixed.is_none() {
        fields.push(
            Field::new("domain", "Domain", FieldKind::Mono, "")
                .hint("Such as app.example.org, or *.example.org for a wildcard."),
        );
    }
    fields.push(Field::new(
        "mode",
        "How",
        FieldKind::Select(opts(&[
            ("acme_http", "Let's Encrypt over HTTP"),
            ("acme_dns", "Let's Encrypt through DNS (wildcards)"),
            ("uploaded", "Upload a certificate and key"),
        ])),
        m0,
    ));
    fields.push(
        Field::new(
            "chain",
            "Certificate chain (upload only)",
            FieldKind::Area,
            "",
        )
        .hint("PEM, leaf first, then the intermediates."),
    );
    fields.push(
        Field::new("key", "Private key (upload only)", FieldKind::Secret, "")
            .hint("PEM. Stored in OpenBao; the panel never shows it again."),
    );
    ActionSpec::call(
        &match &fixed {
            Some(d) => format!("Certificate of {d}"),
            None => "Add a certificate".into(),
        },
        "Save",
        false,
        fields,
        move |v| {
            let d = fixed
                .clone()
                .unwrap_or_else(|| get(v, "domain").to_lowercase());
            if d.is_empty() || !d.contains('.') {
                return Err("Enter a domain such as app.example.org.".into());
            }
            let body = match get(v, "mode") {
                "uploaded" => {
                    let (chain, key) = (get(v, "chain"), get(v, "key"));
                    if !chain.contains("BEGIN CERTIFICATE") {
                        return Err("Paste the certificate chain in PEM.".into());
                    }
                    if !key.contains("PRIVATE KEY") {
                        return Err("Paste the private key in PEM.".into());
                    }
                    json!({ "chain_pem": chain, "key_pem": key })
                }
                m => {
                    if d.starts_with("*.") && m != "acme_dns" {
                        return Err("A wildcard needs Let's Encrypt through DNS.".into());
                    }
                    json!({ "mode": m })
                }
            };
            Ok(request(
                "PUT",
                format!("/certs/{}", crate::api::q(&d)),
                body,
            ))
        },
    )
    .notes(&[
        "Entry servers serve the new certificate as soon as it is issued or stored.",
        "Let's Encrypt certificates renew by themselves before they expire.",
    ])
}

pub fn cert_renew(domain: &str) -> ActionSpec {
    let d = domain.to_string();
    ActionSpec::call(
        &format!("Renew {d}"),
        "Renew now",
        false,
        Vec::new(),
        move |_| {
            Ok(request(
                "POST",
                format!("/certs/{}/renew", crate::api::q(&d)),
                json!({}),
            ))
        },
    )
    .notes(&[
        "An entry server asks Let's Encrypt for a new certificate now.",
        "The old certificate stays in use until the new one is stored.",
    ])
}

fn scope_opts(state: &CombState) -> Vec<(String, String)> {
    let mut scopes = vec![("comb".to_string(), "Whole comb".to_string())];
    scopes.extend(
        state
            .levels
            .values()
            .map(|l| (format!("level:{}", l.id), format!("Level {}", l.name))),
    );
    scopes
}

pub fn rotate(state: &CombState) -> ActionSpec {
    ActionSpec::call(
        "Rotate secrets",
        "Rotate now",
        true,
        vec![
            Field::new(
                "scope",
                "Scope",
                FieldKind::Select(scope_opts(state)),
                "comb",
            ),
            Field::new("reason", "Reason", FieldKind::Text, "")
                .hint("Kept in the audit log, for example: a laptop was lost."),
        ],
        |v| {
            let r = get(v, "reason");
            if r.is_empty() {
                return Err("Give a reason.".into());
            }
            let scope = match get(v, "scope").split_once(':') {
                Some((k, i)) => json!({ "kind": k, "id": i }),
                None => json!({ "kind": "comb" }),
            };
            Ok(request(
                "POST",
                "/secrets/rotate",
                json!({ "scope": scope, "reason": r }),
            ))
        },
    )
    .notes(&[
        "Generated passwords, internal certificates, OpenBao tokens and public certificates get new values.",
        "Services restart one copy at a time to pick them up.",
        "Secrets an admin set by hand keep their values.",
    ])
}

fn secret_path(level: &str, app: Option<&str>, name: &str) -> String {
    format!(
        "/secrets/{}/{}/{}",
        crate::api::q(level),
        crate::api::q(app.filter(|a| !a.is_empty()).unwrap_or("-")),
        crate::api::q(name)
    )
}

fn valid_secret(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

fn secret_value(v: &Values) -> Result<String, String> {
    let val = v.get("value").cloned().unwrap_or_default();
    if val.is_empty() {
        return Err("Enter the value.".into());
    }
    if val.len() > 65_536 {
        return Err("The value is longer than 64 KiB.".into());
    }
    Ok(val)
}

pub fn secret_set(state: &CombState, preset: Option<&SecretMeta>) -> ActionSpec {
    let value_field = Field::new("value", "Value", FieldKind::Secret, "")
        .hint("Up to 64 KiB. The panel sends it once and never shows it again.");
    let notes = [
        "The value goes to OpenBao in every cell where it is used, then its version to the journal.",
        "Copies of the application pick it up when they restart.",
    ];
    if let Some(m) = preset {
        let (level, app, name) = (m.level.clone(), m.app.clone(), m.name.clone());
        let scope = match &app {
            Some(a) => format!("{a} in {level}"),
            None => format!("level {level}"),
        };
        return ActionSpec::call(
            &format!("New value for {name}"),
            "Set value",
            false,
            vec![value_field],
            move |v| {
                let val = secret_value(v)?;
                Ok(request(
                    "PUT",
                    secret_path(&level, app.as_deref(), &name),
                    json!({ "value": val }),
                ))
            },
        )
        .intro(format!("Secret {} of {scope}.", m.name))
        .notes(&notes);
    }
    let levels: Vec<(String, String)> = state
        .levels
        .values()
        .map(|l| (l.id.clone(), l.name.clone()))
        .collect();
    let first = levels.first().map(|l| l.0.clone()).unwrap_or_default();
    let mut apps = vec![(
        "-".to_string(),
        "Every application of the level".to_string(),
    )];
    for (l, m) in &state.apps {
        for a in m.keys() {
            apps.push((format!("{l}/{a}"), format!("{a} in {l}")));
        }
    }
    ActionSpec::call(
        "Set a secret",
        "Set secret",
        false,
        vec![
            Field::new("level", "Level", FieldKind::Select(levels), first),
            Field::new("app", "Application", FieldKind::Select(apps), "-"),
            Field::new("name", "Name", FieldKind::Mono, "")
                .hint("Lowercase letters, digits, '-', '_' and '.', such as smtp-password."),
            value_field,
        ],
        |v| {
            let level = get(v, "level");
            let app = match get(v, "app").split_once('/') {
                Some((l, a)) => {
                    if l != level {
                        return Err(format!("{a} lives in {l}, not in {level}."));
                    }
                    Some(a.to_string())
                }
                None => None,
            };
            let name = get(v, "name");
            if !valid_secret(name) {
                return Err("Give a name of lowercase letters, digits, '-', '_' or '.'.".into());
            }
            let val = secret_value(v)?;
            Ok(request(
                "PUT",
                secret_path(level, app.as_deref(), name),
                json!({ "value": val }),
            ))
        },
    )
    .notes(&notes)
}

pub fn secret_remove(m: &SecretMeta) -> ActionSpec {
    let (level, app, name) = (m.level.clone(), m.app.clone(), m.name.clone());
    let spec = ActionSpec::call(
        &format!("Remove secret {name}"),
        "Remove",
        true,
        Vec::new(),
        move |_| {
            Ok(request(
                "DELETE",
                secret_path(&level, app.as_deref(), &name),
                Value::Null,
            ))
        },
    )
    .note("Deleted from OpenBao in every reachable cell and from the journal.")
    .typed(m.name.clone());
    if m.declared {
        spec.note("The application declares it, so Celliary generates a new value right away.")
    } else {
        spec.note("Copies that read it fail to start until it is set again.")
    }
}

pub fn tunnel_class_opts() -> Vec<(String, String)> {
    opts(&[
        ("etcd", "etcd"),
        ("postgres_sync", "PostgreSQL sync"),
        ("iggy", "Iggy queues"),
        ("media", "Media"),
        ("pinned", "Pinned: the controller leaves it alone"),
    ])
}

fn tunnel_path(a: &str, b: &str) -> String {
    format!("/net/tunnels/{}/{}", crate::api::q(a), crate::api::q(b))
}

fn class_list(v: &Values) -> Vec<String> {
    get(v, "classes")
        .split(',')
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn tunnel_set(a: &str, b: &str, classes: &[String]) -> ActionSpec {
    let (a, b) = (a.to_string(), b.to_string());
    ActionSpec::call(
        &format!("Tunnel {a} – {b}"),
        "Set classes",
        false,
        vec![
            Field::new(
                "classes",
                "Traffic it carries",
                FieldKind::Checks(tunnel_class_opts()),
                classes.join(","),
            )
            .hint("Pin it to keep the controller from changing what you chose."),
        ],
        move |v| {
            let list = class_list(v);
            if list.is_empty() {
                return Err("Pick at least one class, or remove the tunnel.".into());
            }
            Ok(request(
                "PUT",
                tunnel_path(&a, &b),
                json!({ "classes": list }),
            ))
        },
    )
    .notes(&[
        "Both ends bring the WireGuard tunnel up or change it within a minute.",
        "Traffic of the chosen classes moves to the tunnel when both ends report it healthy.",
    ])
}

pub fn tunnel_new(servers: Vec<(String, String)>) -> ActionSpec {
    let first = servers.first().map(|s| s.0.clone()).unwrap_or_default();
    let second = servers.get(1).map(|s| s.0.clone()).unwrap_or_default();
    ActionSpec::call(
        "Add a tunnel",
        "Add tunnel",
        false,
        vec![
            Field::new("a", "One end", FieldKind::Select(servers.clone()), first),
            Field::new("b", "Other end", FieldKind::Select(servers), second),
            Field::new(
                "classes",
                "Traffic it carries",
                FieldKind::Checks(tunnel_class_opts()),
                "media,pinned",
            ),
        ],
        |v| {
            let (a, b) = (get(v, "a"), get(v, "b"));
            if a.is_empty() || b.is_empty() {
                return Err("Pick both ends.".into());
            }
            if a == b {
                return Err("A tunnel needs two different servers.".into());
            }
            let list = class_list(v);
            if list.is_empty() {
                return Err("Pick at least one class.".into());
            }
            Ok(request(
                "PUT",
                tunnel_path(a, b),
                json!({ "classes": list }),
            ))
        },
    )
    .notes(&[
        "Both servers set up a WireGuard tunnel to each other.",
        "Each end reports its health here once the tunnel is up.",
    ])
}

pub fn tunnel_pin(a: &str, b: &str, classes: &[String], pin: bool) -> ActionSpec {
    let mut list: Vec<String> = classes
        .iter()
        .filter(|c| c.as_str() != "pinned")
        .cloned()
        .collect();
    if pin {
        list.push("pinned".into());
    }
    let (a2, b2) = (a.to_string(), b.to_string());
    ActionSpec::call(
        &format!("{} the tunnel {a} – {b}", if pin { "Pin" } else { "Unpin" }),
        if pin { "Pin" } else { "Unpin" },
        false,
        Vec::new(),
        move |_| {
            Ok(request(
                "PUT",
                tunnel_path(&a2, &b2),
                json!({ "classes": list }),
            ))
        },
    )
    .note(if pin {
        "The cell controller stops changing the classes of this tunnel."
    } else {
        "The cell controller may change or remove this tunnel after its next measurements."
    })
}

pub fn tunnel_remove(a: &str, b: &str) -> ActionSpec {
    let (a2, b2) = (a.to_string(), b.to_string());
    ActionSpec::call(
        &format!("Remove the tunnel {a} – {b}"),
        "Remove",
        true,
        Vec::new(),
        move |_| {
            Ok(request(
                "PUT",
                tunnel_path(&a2, &b2),
                json!({ "classes": [] }),
            ))
        },
    )
    .notes(&[
        "Both ends take the WireGuard tunnel down.",
        "Its traffic goes back over OpenZiti.",
        "The cell controller may set it up again later unless you pin another choice.",
    ])
}

pub fn device_token() -> ActionSpec {
    let c = ctx();
    ActionSpec::call(
        "Enrol a device",
        "Create token",
        false,
        vec![
            Field::new("device", "Device name", FieldKind::Mono, "laptop").hint(
                "Lowercase, such as laptop or phone. The identity is named after you and the device.",
            ),
        ],
        |v| {
            let d = get(v, "device");
            if !fmt::valid_id(d) {
                return Err("Use a-z, 0-9 and '-', starting with a letter.".into());
            }
            Ok(request("POST", "/net/devices", json!({ "device": d })))
        },
    )
    .notes(&[
        "OpenZiti creates an identity for this device that only you can use.",
        "You get a one-time token. It is shown once and never written to the journal.",
    ])
    .done(move |v| {
        let tok: DeviceToken = serde_json::from_value(v).unwrap_or_default();
        c.reveal.set(Some(Reveal {
            title: format!("Token for {}", tok.identity),
            label: "One-time enrolment token (JWT)".into(),
            value: tok.jwt,
            note: "Copy it now and enrol the device with an OpenZiti tunneler. The panel does not keep it and cannot show it again; it works once.".into(),
        }));
    })
}

fn accepted(v: &Value) -> Vec<String> {
    v.get("accepted")
        .and_then(|a| serde_json::from_value(a.clone()).ok())
        .unwrap_or_default()
}

pub fn backup_run(cell: &str, scopes: Vec<String>, repos: Vec<String>) -> ActionSpec {
    let c = ctx();
    let cell = cell.to_string();
    let mut so = vec![("".to_string(), "Every PostgreSQL cluster".to_string())];
    so.extend(scopes.into_iter().map(|s| (s.clone(), s)));
    let mut ro = vec![("".to_string(), "Every repository".to_string())];
    ro.extend(repos.into_iter().map(|s| (s.clone(), s)));
    let cell2 = cell.clone();
    ActionSpec::call(
        &format!("Back up {cell} now"),
        "Start backup",
        false,
        vec![
            Field::new(
                "kind",
                "Kind",
                FieldKind::Select(opts(&[
                    ("full", "Full"),
                    ("diff", "Differential"),
                    ("incr", "Incremental"),
                ])),
                "incr",
            ),
            Field::new("scope", "Cluster", FieldKind::Select(so), ""),
            Field::new("repo", "Repository", FieldKind::Select(ro), ""),
        ],
        move |v| {
            let mut body = json!({ "cell": cell2, "kind": get(v, "kind") });
            if !get(v, "scope").is_empty() {
                body["scope"] = json!(get(v, "scope"));
            }
            if !get(v, "repo").is_empty() {
                body["repo"] = json!(get(v, "repo"));
            }
            Ok(request("POST", "/services/backups/run", body))
        },
    )
    .notes(&[
        "The PostgreSQL writer of the cell runs the backup with pgBackRest.",
        "Applications keep running; the result shows up here when it ends.",
    ])
    .done(move |v| {
        let list = accepted(&v);
        if list.is_empty() {
            c.toast(
                Tone::Info,
                "No writer took the job",
                Some("No PostgreSQL cluster of this cell matches.".into()),
                None,
            );
        } else {
            c.toast(
                Tone::Good,
                "Backup started",
                Some(format!("Accepted by {}.", list.join(", "))),
                None,
            );
        }
    })
}

pub fn restore_check(cell: &str, scope: Option<&str>, repo: Option<&str>) -> ActionSpec {
    let c = ctx();
    let mut body = json!({ "cell": cell });
    if let Some(s) = scope {
        body["scope"] = json!(s);
    }
    if let Some(r) = repo {
        body["repo"] = json!(r);
    }
    let what = match (scope, repo) {
        (Some(s), Some(r)) => format!("{s} from {r}"),
        (Some(s), None) => s.to_string(),
        _ => format!("every cluster of {cell}"),
    };
    ActionSpec::call(
        &format!("Check a restore of {what}"),
        "Start check",
        false,
        Vec::new(),
        move |_| {
            Ok(request(
                "POST",
                "/services/restore-checks/run",
                body.clone(),
            ))
        },
    )
    .notes(&[
        "The latest backup is restored into a scratch instance and checked.",
        "Live data is not touched; the scratch copy is deleted afterwards.",
    ])
    .done(move |v| {
        let list = accepted(&v);
        c.toast(
            Tone::Good,
            "Restore check started",
            (!list.is_empty()).then(|| format!("Accepted by {}.", list.join(", "))),
            None,
        );
    })
}

pub fn guardian_return(cell: &str, guardian: &str) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Return {cell} home"),
        "Return",
        true,
        json!({ "type": "guardian_return", "cell": cell }),
    )
    .intro(format!(
        "{guardian} stops serving {cell}'s users; {cell} serves them again from its own servers."
    ))
}

pub fn channel_kind_opts() -> Vec<(String, String)> {
    opts(&[
        ("messenger", "Messenger"),
        ("telegram", "Telegram"),
        ("email", "E-mail"),
        ("sms", "SMS"),
        ("call", "Phone call"),
        ("webhook", "Webhook"),
    ])
}

pub fn severity_opts() -> Vec<(String, String)> {
    opts(&[
        ("info", "Info and above"),
        ("warning", "Warning and above"),
        ("critical", "Critical only"),
    ])
}

pub fn channel_set(ch: Option<&AlertChannel>) -> ActionSpec {
    let old = ch.cloned();
    let o = old.clone().unwrap_or(AlertChannel {
        kind: "telegram".into(),
        min_severity: "warning".into(),
        enabled: true,
        ..Default::default()
    });
    ActionSpec::form(
        if old.is_some() {
            "Edit alert channel"
        } else {
            "Add an alert channel"
        },
        "Save channel",
        false,
        vec![
            Field::new(
                "kind",
                "Kind",
                FieldKind::Select(channel_kind_opts()),
                o.kind.clone(),
            ),
            Field::new("name", "Name", FieldKind::Text, o.name.clone()),
            Field::new("target", "Target", FieldKind::Mono, o.target.clone()).hint(
                "Chat id, e-mail address, phone number or webhook URL. Leave empty for SMS and calls used only to reach whoever is on duty.",
            ),
            Field::new(
                "min",
                "Sends",
                FieldKind::Select(severity_opts()),
                o.min_severity.clone(),
            ),
            Field::new(
                "on",
                "State",
                FieldKind::Checks(opts(&[("on", "Enabled")])),
                if o.enabled { "on" } else { "" },
            ),
        ],
        move |v| {
            let name = get(v, "name");
            if name.is_empty() {
                return Err("Give the channel a name.".into());
            }
            let kind = get(v, "kind");
            let target = get(v, "target");
            if target.is_empty() && !matches!(kind, "sms" | "call") {
                return Err("Enter where alerts go.".into());
            }
            if kind == "email" && !target.contains('@') {
                return Err("Enter an e-mail address.".into());
            }
            if kind == "webhook"
                && !target.starts_with("https://")
                && !target.starts_with("http://")
            {
                return Err("Enter the webhook URL.".into());
            }
            let id = old
                .as_ref()
                .map(|c| c.id.clone())
                .unwrap_or_else(|| fmt::new_id("ch"));
            Ok(json!({ "type": "alert_channel_set", "channel": {
                "id": id,
                "kind": kind,
                "name": name,
                "target": target,
                "secret_ref": old.as_ref().and_then(|c| c.secret_ref.clone()),
                "min_severity": get(v, "min"),
                "enabled": get(v, "on") == "on",
            } }))
        },
    )
}

pub fn channel_toggle(ch: &AlertChannel) -> ActionSpec {
    let mut next = ch.clone();
    next.enabled = !ch.enabled;
    let verb = if next.enabled { "Enable" } else { "Disable" };
    ActionSpec::fixed(
        &format!("{verb} {}", ch.name),
        verb,
        !next.enabled,
        json!({ "type": "alert_channel_set", "channel": next }),
    )
}

pub fn channel_remove(ch: &AlertChannel) -> ActionSpec {
    ActionSpec::fixed(
        &format!("Remove {}", ch.name),
        "Remove channel",
        true,
        json!({ "type": "alert_channel_remove", "channel": ch.id }),
    )
}

pub fn channel_fields(kind: &str) -> Vec<(&'static str, &'static str, bool, bool)> {
    match kind {
        "messenger" => vec![
            ("token", "Bot token", true, true),
            ("chat", "Chat", false, false),
        ],
        "telegram" => vec![
            ("token", "Bot token", true, true),
            ("api", "API address (optional)", false, false),
        ],
        "email" => vec![
            ("host", "SMTP host", true, false),
            ("port", "Port", false, false),
            ("from", "From address", true, false),
            ("username", "User name", false, false),
            ("password", "Password", false, true),
            ("tls", "TLS", false, false),
            ("ca_pem", "CA certificate, PEM (optional)", false, false),
        ],
        "sms" | "call" => vec![
            ("account_sid", "Account SID", true, false),
            ("auth_token", "Auth token", true, true),
            ("from", "From number", true, false),
            ("api", "API address (optional)", false, false),
        ],
        _ => vec![
            ("token", "Bearer token (optional)", false, true),
            ("signing_key", "Signing key (optional)", false, true),
        ],
    }
}

pub fn channel_secret(ch: &AlertChannel) -> ActionSpec {
    let c = ctx();
    let id = ch.id.clone();
    let spec = channel_fields(&ch.kind);
    let fields: Vec<Field> = spec
        .iter()
        .map(|(k, l, _, secret)| {
            let kind = if *secret {
                FieldKind::Secret
            } else if *k == "ca_pem" {
                FieldKind::Area
            } else if *k == "tls" {
                FieldKind::Select(opts(&[
                    ("starttls", "STARTTLS, usually port 587"),
                    ("tls", "TLS from the start, usually port 465"),
                ]))
            } else {
                FieldKind::Mono
            };
            Field::new(k, l, kind, if *k == "tls" { "starttls" } else { "" })
        })
        .collect();
    ActionSpec::call(
        &format!("Credentials of {}", ch.name),
        "Store credentials",
        false,
        fields,
        move |v| {
            let mut out = serde_json::Map::new();
            for (k, l, required, _) in &spec {
                let val = v.get(*k).map(|s| s.trim().to_string()).unwrap_or_default();
                if val.is_empty() {
                    if *required {
                        return Err(format!("Enter the {}.", l.to_lowercase()));
                    }
                    continue;
                }
                out.insert(k.to_string(), json!(val));
            }
            Ok(request(
                "PUT",
                format!("/ops/channels/{}/secret", crate::api::q(&id)),
                json!({ "fields": out }),
            ))
        },
    )
    .notes(&[
        "The credentials go to the secret store of every voter; the journal gets only their version.",
        "The panel never shows them again. Store them again to change them.",
    ])
    .done(move |v| {
        let stored = v
            .get("stored")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        let failed = v
            .get("failed")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        let detail = if failed > 0 {
            format!(
                "{stored} servers hold them; {failed} could not be reached and fetch them from a peer later."
            )
        } else {
            format!("{stored} servers hold them.")
        };
        c.toast(Tone::Good, "Credentials stored", Some(detail), None);
    })
}

pub fn channel_test(ch: &AlertChannel) -> ActionSpec {
    let c = ctx();
    let id = ch.id.clone();
    let name = ch.name.clone();
    ActionSpec::call(
        &format!("Test {}", ch.name),
        "Send test",
        false,
        vec![
            Field::new("to", "Send to (optional)", FieldKind::Mono, "")
                .hint("Leave empty to use the channel's own target."),
        ],
        move |v| {
            let to = get(v, "to");
            let body = if to.is_empty() {
                json!({})
            } else {
                json!({ "to": to })
            };
            Ok(request(
                "POST",
                format!("/ops/channels/{}/test", crate::api::q(&id)),
                body,
            ))
        },
    )
    .notes(&["Sends a test message now. It is not an alert and nobody is escalated."])
    .done(move |v| {
        let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let sim = v.get("simulated").and_then(Value::as_bool).unwrap_or(false);
        let detail = v
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let detail = if sim {
            format!("{detail} (simulated: nothing left this comb)")
        } else {
            detail
        };
        c.toast(
            if ok { Tone::Good } else { Tone::Bad },
            if ok {
                format!("{name}: test delivered")
            } else {
                format!("{name}: test failed")
            },
            (!detail.trim().is_empty()).then_some(detail),
            None,
        );
    })
}

pub fn duty_add(state: &CombState) -> ActionSpec {
    let admins: Vec<(String, String)> = state
        .admins
        .values()
        .filter(|a| a.revoked.is_none())
        .map(|a| (a.id.clone(), format!("{} ({})", a.name, a.id)))
        .collect();
    let first = admins.first().map(|a| a.0.clone()).unwrap_or_default();
    let shifts = state.duty.clone();
    let now = fmt::now_ms();
    let from0 = shifts.iter().map(|s| s.to_ms).max().unwrap_or(0).max(now);
    ActionSpec::form(
        "Add a shift",
        "Add shift",
        false,
        vec![
            Field::new("admin", "Admin", FieldKind::Select(admins), first),
            Field::new("phone", "Phone for calls and SMS", FieldKind::Mono, "")
                .hint("Optional, in international form such as +34 600 000 000."),
            Field::new("from", "From", FieldKind::DateTime, fmt::local_input(from0)),
            Field::new(
                "to",
                "To",
                FieldKind::DateTime,
                fmt::local_input(from0 + 7 * 86_400_000),
            ),
        ],
        move |v| {
            let from = fmt::parse_local(get(v, "from")).ok_or("Pick when the shift starts.")?;
            let to = fmt::parse_local(get(v, "to")).ok_or("Pick when the shift ends.")?;
            if to <= from {
                return Err("The shift must end after it starts.".into());
            }
            let admin = get(v, "admin");
            if admin.is_empty() {
                return Err("Pick an admin.".into());
            }
            let phone = get(v, "phone");
            let mut list = shifts.clone();
            list.push(DutyShift {
                admin: admin.to_string(),
                phone: (!phone.is_empty()).then(|| phone.to_string()),
                from_ms: from,
                to_ms: to,
            });
            list.sort_by_key(|s| s.from_ms);
            Ok(json!({ "type": "on_duty_set", "shifts": list }))
        },
    )
}

pub fn duty_remove(state: &CombState, i: usize) -> ActionSpec {
    let mut list = state.duty.clone();
    let gone = (i < list.len()).then(|| list.remove(i));
    let label = gone
        .map(|g| {
            format!(
                "{}, from {} to {}.",
                g.admin,
                fmt::stamp(g.from_ms, 0),
                fmt::stamp(g.to_ms, 0)
            )
        })
        .unwrap_or_default();
    ActionSpec::fixed(
        "Remove the shift",
        "Remove shift",
        true,
        json!({ "type": "on_duty_set", "shifts": list }),
    )
    .intro(label)
}

pub fn upgrade_start() -> ActionSpec {
    ActionSpec::form(
        "Upgrade Celliary",
        "Start upgrade",
        true,
        vec![
            Field::new("version", "Version", FieldKind::Mono, "").hint("Such as 0.2.0."),
            Field::new("artifacts", "Artifacts", FieldKind::Area, "").hint(
                "One per line: target, URL and SHA-256, separated by spaces, such as x86_64-linux https://dl.example.org/celliary-0.2.0 3f5a…",
            ),
            Field::new("signature", "Root signature", FieldKind::Area, "").hint(
                "Made with celliary upgrade --sign-only. With a threshold root, join the signatures with commas.",
            ),
        ],
        |v| {
            let version = get(v, "version");
            if version.is_empty() {
                return Err("Enter the version.".into());
            }
            let mut arts = Vec::new();
            for (n, line) in get(v, "artifacts").lines().enumerate() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.is_empty() {
                    continue;
                }
                if parts.len() != 3 {
                    return Err(format!(
                        "Line {}: give a target, a URL and a SHA-256.",
                        n + 1
                    ));
                }
                if !parts[1].starts_with("https://") && !parts[1].starts_with("http://") {
                    return Err(format!("Line {}: the URL must start with https://.", n + 1));
                }
                if parts[2].len() != 64 || !parts[2].chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(format!("Line {}: a SHA-256 has 64 hex digits.", n + 1));
                }
                arts.push(json!({ "target": parts[0], "url": parts[1], "sha256": parts[2].to_lowercase() }));
            }
            if arts.is_empty() {
                return Err("Add at least one artifact.".into());
            }
            let sig: String = get(v, "signature").split_whitespace().collect();
            if sig.is_empty() {
                return Err("Paste the root signature.".into());
            }
            Ok(json!({
                "type": "upgrade_start",
                "upgrade": fmt::new_id("upg"),
                "version": version,
                "artifacts": arts,
                "signature": sig,
            }))
        },
    )
    .intro("Every server checks the signature and the checksum, then replaces Celliary: one server first, then its cell, then the other cells in waves.")
}

fn unit_body(u: &SdkUnit, to: &str) -> Value {
    json!({ "level": u.level, "app": u.app, "kind": u.kind, "unit": u.unit, "to": to })
}

pub fn unit_relocate(u: &SdkUnit, cells: Vec<(String, String)>) -> ActionSpec {
    let c = ctx();
    let unit = u.clone();
    let choices: Vec<(String, String)> = cells.into_iter().filter(|x| x.0 != u.home).collect();
    let first = choices.first().map(|x| x.0.clone()).unwrap_or_default();
    ActionSpec::call(
        &format!("Move {}/{}", u.kind, u.unit),
        "Move",
        true,
        vec![Field::new("to", "To cell", FieldKind::Select(choices), first)],
        move |v| {
            let to = get(v, "to");
            if to.is_empty() {
                return Err("Pick a cell.".into());
            }
            Ok(request("POST", "/sdk/relocate", unit_body(&unit, to)))
        },
    )
    .intro(format!(
        "{} of {} in {} lives in {} at epoch {}.",
        u.unit, u.app, u.level, u.home, u.epoch
    ))
    .notes(&[
        "The unit is fenced at home: its writes wait for a few seconds.",
        "Its data is exported, shipped and imported in the new cell, which then takes over with a new epoch.",
        "You can abort until the new cell has activated it.",
    ])
    .done(move |v| {
        let state = v
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        c.toast(
            Tone::Good,
            format!("Relocation {}", fmt::words(&state)),
            Some(format!("{id}. Follow it under Relocations.")),
            None,
        );
    })
}

pub fn unit_failover(u: &SdkUnit, cells: Vec<(String, String)>) -> ActionSpec {
    let c = ctx();
    let unit = u.clone();
    let choices: Vec<(String, String)> = cells.into_iter().filter(|x| x.0 != u.home).collect();
    let first = choices.first().map(|x| x.0.clone()).unwrap_or_default();
    ActionSpec::call(
        &format!("Fail {}/{} over", u.kind, u.unit),
        "Fail over",
        true,
        vec![
            Field::new("to", "To guardian cell", FieldKind::Select(choices), first),
            Field::new(
                "force",
                "Force",
                FieldKind::Checks(opts(&[("force", "Even if the home cell still answers")])),
                "",
            ),
        ],
        move |v| {
            let to = get(v, "to");
            if to.is_empty() {
                return Err("Pick a guardian.".into());
            }
            let mut body = unit_body(&unit, to);
            body["force"] = json!(get(v, "force") == "force");
            Ok(request("POST", "/sdk/failover", body))
        },
    )
    .intro(format!(
        "{} of {} in {} lives in {}. Decide this only when {} is really lost.",
        u.unit, u.app, u.level, u.home, u.home
    ))
    .notes(&[
        "The guardian starts serving the unit from its copy, with a new epoch.",
        "Writes the home cell made after its last copy are lost.",
        "When the home cell returns, it is fenced and hands the unit over.",
    ])
    .typed(u.unit.clone())
    .done(move |v| {
        let place = v
            .get("place")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let text = match place.as_str() {
            "here" => "The guardian serves the unit now.",
            "fenced" => "The unit is fenced.",
            "elsewhere" => "The unit is served elsewhere.",
            _ => "Where the unit lives is not known yet.",
        };
        c.toast(Tone::Good, "Failover done", Some(text.into()), None);
    })
}

pub fn relocation_abort(id: &str, what: &str) -> ActionSpec {
    let id = id.to_string();
    ActionSpec::call(
        &format!("Abort moving {what}"),
        "Abort",
        true,
        Vec::new(),
        move |_| {
            Ok(request(
                "POST",
                format!("/sdk/relocations/{}/abort", crate::api::q(&id)),
                json!({}),
            ))
        },
    )
    .notes(&[
        "The unit stays in its home cell and the fence is lifted.",
        "Data already shipped to the target is dropped.",
        "A relocation the target has activated cannot be aborted.",
    ])
}

pub fn name_release(n: &SdkName) -> ActionSpec {
    let c = ctx();
    let body = json!({ "level": n.level, "app": n.app, "space": n.space, "name": n.name });
    ActionSpec::call(
        &format!("Release the name {}", n.name),
        "Release name",
        true,
        Vec::new(),
        move |_| Ok(request("POST", "/sdk/names/release", body.clone())),
    )
    .intro(format!(
        "{} in {} of {}/{} is held by {}/{} in {}.",
        n.name, n.space, n.level, n.app, n.kind, n.unit, n.cell
    ))
    .notes(&[
        "The name becomes free; any unit can claim it again.",
        "The unit that held it keeps running but loses the name.",
    ])
    .typed(n.name.clone())
    .done(move |v| {
        let holder = v
            .get("holder")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        c.toast(
            Tone::Good,
            "Name released",
            (!holder.is_empty()).then(|| format!("It was held by {holder}.")),
            None,
        );
    })
}

pub fn resolve_alert(a: &Alert) -> ActionSpec {
    ActionSpec::fixed(
        "Resolve the alert",
        "Resolve",
        false,
        json!({ "type": "alert_resolve", "alert": a.id }),
    )
    .intro(a.text.clone())
}

pub fn note() -> ActionSpec {
    ActionSpec::form(
        "Add a note",
        "Add note",
        false,
        vec![Field::new("text", "Note", FieldKind::Text, "")],
        |v| {
            let t = get(v, "text");
            if t.is_empty() {
                return Err("Write something.".into());
            }
            Ok(json!({ "type": "note", "text": t }))
        },
    )
}
