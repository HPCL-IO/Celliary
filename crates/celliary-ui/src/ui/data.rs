use crate::api;
use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::parts::*;
use crate::ui::shell::Page;
use leptos::prelude::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const SERVICE_KINDS: &[&str] = &[
    "app_deploy",
    "app_remove",
    "server_set_roles",
    "server_join",
    "server_remove",
    "server_dead",
    "guardian_takeover",
    "guardian_return",
    "cell_set_guardians",
    "cell_set_s3",
];
const BACKUP_KINDS: &[&str] = &["backup_done", "restore_checked", "app_deploy", "app_remove"];
const STALE_MS: u64 = 26 * 3_600_000;

fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "etcd" => "layers",
        "postgresql" => "database",
        "seaweedfs" | "s3-external" => "box",
        "iggy" => "queue",
        "rivet" => "zap",
        "greptimedb" => "activity",
        "agent" => "hex",
        "config" => "edit",
        "secrets" => "lock",
        "wireguard" => "tunnel",
        "alert-delivery" => "bell",
        _ => "cpu",
    }
}

fn with_cell(path: &str, cell: &str) -> String {
    if cell.is_empty() {
        path.to_string()
    } else {
        format!("{path}?cell={}", api::q(cell))
    }
}

fn plan_cell<'a>(plan: &'a Option<Value>, cell: &str) -> Option<&'a Value> {
    plan.as_ref()?
        .get("cells")?
        .as_array()?
        .iter()
        .find(|c| c.get("cell").and_then(Value::as_str) == Some(cell))
}

fn scopes_of(plan: &Option<Value>, cell: &str) -> Vec<(String, String)> {
    plan_cell(plan, cell)
        .and_then(|c| c.get("postgres"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|p| p.get("host").and_then(Value::as_str).unwrap_or(cell) == cell)
                .map(|p| (text(p, &["scope"]), text(p, &["level"])))
                .filter(|(s, _)| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

#[component]
pub fn DataPage() -> impl IntoView {
    let c = ctx();
    let cell = RwSignal::new(String::new());
    let tab = routed_tab(Route::Data, "services");
    let services = fetch_on::<ServicesOverview>(
        move || Some(with_cell("/services", &cell.get())),
        Every::SlowOr(SERVICE_KINDS),
    );
    let backups = fetch_on::<Vec<BackupView>>(
        move || Some(with_cell("/services/backups", &cell.get())),
        Every::SlowOr(BACKUP_KINDS),
    );
    view! {
        <Page
            title="Data services and backups"
            sub="What each cell runs for its applications, how it is backed up to its guardians, and whether those backups restore."
            actions=ViewFn::from(move || view! {
                <Picker id="data-cell" label="Cell" value=cell opts=Signal::derive(move || cell_opts(c, "All cells")) />
            })
        >
            <BackupKpis backups=backups />
            <Tabs
                label="Data services and backups"
                tabs=vec![("services", "Services".to_string()), ("backups", "Backups".to_string()), ("guardians", "Guardians".to_string()), ("connections", "App connections".to_string())]
                active=tab
            />
            {move || match tab.get() {
                "backups" => view! { <BackupsTab backups=backups services=services /> }.into_any(),
                "guardians" => view! { <GuardiansTab cell=cell /> }.into_any(),
                "connections" => view! { <ConnectionsTab cell=cell /> }.into_any(),
                _ => view! { <ServicesTab services=services /> }.into_any(),
            }}
        </Page>
    }
}

#[component]
fn BackupKpis(backups: RwSignal<Load<Vec<BackupView>>>) -> impl IntoView {
    let c = ctx();
    let stats = Memo::new(move |_| {
        backups.with(|l| {
            let list = l.data.clone().unwrap_or_default();
            let now = c.clock.get();
            let ok = list
                .iter()
                .filter(|b| b.last.as_ref().is_some_and(|x| x.ok))
                .count();
            let failing = list
                .iter()
                .filter(|b| b.last.as_ref().is_some_and(|x| !x.ok))
                .count();
            let stale = list
                .iter()
                .filter(|b| {
                    b.last_ok
                        .as_ref()
                        .is_none_or(|x| now.saturating_sub(x.at.wall_ms) > STALE_MS)
                })
                .count();
            let size: u64 = list
                .iter()
                .filter_map(|b| b.last_ok.as_ref().map(|x| x.size_bytes))
                .sum();
            let checks = list.iter().filter(|b| b.restore_check.is_some()).count();
            let checks_ok = list
                .iter()
                .filter(|b| b.restore_check.as_ref().is_some_and(|x| x.ok))
                .count();
            (list.len(), ok, failing, stale, size, checks, checks_ok)
        })
    });
    view! {
        <div class="kpis four">
            <Kpi label="Backups" icon="database" value=Signal::derive(move || { let s = stats.get(); format!("{} of {}", s.1, s.0) }) sub=Signal::derive(|| "last run succeeded".to_string()) tone=Signal::derive(move || if stats.get().2 > 0 { "bad".to_string() } else { String::new() }) />
            <Kpi label="Stale" icon="clock" value=Signal::derive(move || stats.get().3.to_string()) sub=Signal::derive(|| "no good backup in 26 h".to_string()) tone=Signal::derive(move || if stats.get().3 > 0 { "warn".to_string() } else { String::new() }) />
            <Kpi label="Restore checks" icon="restore" value=Signal::derive(move || { let s = stats.get(); format!("{} of {}", s.6, s.5) }) sub=Signal::derive(|| "restored and verified".to_string()) tone=Signal::derive(move || { let s = stats.get(); if s.6 < s.5 { "warn".to_string() } else { String::new() } }) />
            <Kpi label="Stored" icon="box" value=Signal::derive(move || fmt::bytes(stats.get().4)) sub=Signal::derive(|| "latest good backups".to_string()) />
        </div>
    }
}

#[component]
fn ServicesTab(services: RwSignal<Load<ServicesOverview>>) -> impl IntoView {
    let c = ctx();
    move || {
        services.with(|l| {
            loaded(l, "This panel cannot reach its server's services duty.", |o| {
                let now = c.clock.get_untracked();
                let mut by_cell: BTreeMap<String, Vec<ServerServices>> = BTreeMap::new();
                for s in o.servers.iter().filter(|s| !s.services.is_empty()) {
                    by_cell.entry(s.cell.clone()).or_default().push(s.clone());
                }
                for pc in o
                    .plan
                    .as_ref()
                    .and_then(|p| p.get("cells"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(id) = pc.get("cell").and_then(Value::as_str) {
                        by_cell.entry(id.to_string()).or_default();
                    }
                }
                let plan_errors: Vec<String> = o
                    .plan
                    .as_ref()
                    .and_then(|p| p.get("errors"))
                    .and_then(|e| serde_json::from_value(e.clone()).ok())
                    .unwrap_or_default();
                let no_rivet = o
                    .plan
                    .as_ref()
                    .and_then(|p| p.get("rivet_available"))
                    .and_then(Value::as_bool)
                    == Some(false);
                if by_cell.is_empty() {
                    return view! { <Empty title="No service reports" text="Servers report their services every few seconds. None has reached this panel yet." icon="database" /> }.into_any();
                }
                let mut by_cell: Vec<(String, Vec<ServerServices>)> = by_cell.into_iter().collect();
                by_cell.sort_by_key(|(_, v)| v.is_empty());
                view! {
                    {o.plan.is_none().then(|| view! { <div class="note info"><Icon name="info" /><p>"The services plan is not available from this panel. Showing what the servers report."</p></div> })}
                    {(!plan_errors.is_empty()).then(|| view! {
                        <div class="note warn"><Icon name="danger" /><div><p class="strong">"Parts of the plan were skipped"</p><ul class="plain">{plan_errors.iter().map(|e| view! { <li>{e.clone()}</li> }).collect_view()}</ul></div></div>
                    })}
                    {no_rivet.then(|| view! { <div class="note info"><Icon name="info" /><p>"No RIVET image is configured, so caches are not available."</p></div> })}
                    {by_cell.into_iter().map(|(cell, mut servers)| {
                        servers.sort_by(|a, b| a.server.cmp(&b.server));
                        let mut names: BTreeMap<String, String> = BTreeMap::new();
                        for s in &servers {
                            for x in &s.services {
                                names.entry(x.name.clone()).or_insert_with(|| x.kind.clone());
                            }
                        }
                        let plan = plan_cell(&o.plan, &cell).cloned();
                        if servers.is_empty() {
                            return view! {
                                <section class="card flush">
                                    <header class="card-head pad">
                                        <span class="dot s-unknown"></span>
                                        <h2><CellLink id=cell.clone() /></h2>
                                        <span class="muted small">"No reports here. Servers of this cell report to their own panel."</span>
                                    </header>
                                    {plan.map(|p| view! { <PlanView p=p /> })}
                                </section>
                            }.into_any();
                        }
                        let total: usize = servers.iter().map(|s| s.services.len()).sum();
                        let bad: usize = servers.iter().map(|s| s.services.iter().filter(|x| !x.healthy).count()).sum();
                        let oldest = servers.iter().map(|s| s.at_ms).min().unwrap_or(0);
                        view! {
                            <section class="card flush">
                                <header class="card-head pad">
                                    <span class=format!("dot s-{}", if bad > 0 { "danger" } else { "healthy" })></span>
                                    <h2><CellLink id=cell.clone() /></h2>
                                    <span class="muted small">{format!("{} of {} healthy · reports from {}", total - bad, total, fmt::ago(oldest, now))}</span>
                                </header>
                                <div class="table-wrap">
                                    <table class="table compact matrix">
                                        <thead>
                                            <tr>
                                                <th>"Service"</th>
                                                {servers.iter().map(|s| view! { <th class="mono small"><ServerLink id=s.server.clone() /></th> }).collect_view()}
                                            </tr>
                                        </thead>
                                        <tbody>
                                            {names.into_iter().map(|(name, kind)| view! {
                                                <tr>
                                                    <th scope="row" class="svc-head"><Icon name=kind_icon(&kind) /><span class="mono">{name.clone()}</span></th>
                                                    {servers.iter().map(|s| match s.services.iter().find(|x| x.name == name) {
                                                        None => view! { <td class="muted">"·"</td> }.into_any(),
                                                        Some(x) => {
                                                            let tip = format!("{} on {}: {}{}", x.name, s.server, if x.healthy { "healthy" } else { "unhealthy" }, if x.detail.is_empty() { String::new() } else { format!(", {}", x.detail) });
                                                            view! {
                                                                <td title=tip>
                                                                    <span class=if x.healthy { "role-cell ok" } else { "role-cell bad" }>
                                                                        <span class="sr">{if x.healthy { "healthy " } else { "unhealthy " }}</span>
                                                                        {if x.role.is_empty() { "on".to_string() } else { x.role.clone() }}
                                                                    </span>
                                                                </td>
                                                            }.into_any()
                                                        }
                                                    }).collect_view()}
                                                </tr>
                                            }).collect_view()}
                                        </tbody>
                                    </table>
                                </div>
                                {plan.map(|p| view! { <PlanView p=p /> })}
                            </section>
                        }.into_any()
                    }).collect_view()}
                }
                .into_any()
            })
        })
    }
}

#[component]
fn PlanView(p: Value) -> impl IntoView {
    let arr = |k: &str| -> Vec<Value> {
        p.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let names = |v: &Value, k: &str| -> Vec<String> {
        v.get(k)
            .and_then(Value::as_array)
            .map(|a| a.iter().map(cell_text).collect())
            .unwrap_or_default()
    };
    let pg = arr("postgres");
    let etcd: Vec<String> = arr("etcd").iter().map(cell_text).collect();
    let queues: Vec<String> = arr("queues")
        .iter()
        .map(|q| {
            format!(
                "{}: {} on {}",
                text(q, &["level"]),
                fmt::plural(names(q, "queues").len() as u64, "queue", "queues"),
                names(q, "members").join(", ")
            )
        })
        .collect();
    let caches: Vec<String> = arr("caches")
        .iter()
        .map(|x| {
            let srv = text(x, &["server"]);
            format!(
                "{} on {}",
                text(x, &["level"]),
                if srv.is_empty() {
                    "no server yet".to_string()
                } else {
                    srv
                }
            )
        })
        .collect();
    let remote: Vec<String> = arr("remote_replicas")
        .iter()
        .map(|x| {
            format!(
                "{} on {} for {}",
                text(x, &["scope"]),
                text(x, &["server"]),
                text(x, &["serving"])
            )
        })
        .collect();
    let s3 = p.get("s3").filter(|v| !v.is_null()).map(|x| {
        if x.get("bundled").and_then(Value::as_bool) == Some(false) {
            "External S3".to_string()
        } else {
            let guarded = names(x, "guarded");
            format!(
                "SeaweedFS on {} · {} · {}{}",
                fmt::plural(names(x, "servers").len() as u64, "server", "servers"),
                fmt::plural(names(x, "volumes").len() as u64, "volume", "volumes"),
                fmt::plural(
                    x.get("buckets")
                        .and_then(Value::as_array)
                        .map(|a| a.len())
                        .unwrap_or(0) as u64,
                    "bucket",
                    "buckets"
                ),
                if guarded.is_empty() {
                    String::new()
                } else {
                    format!(" · keeps copies for {}", guarded.join(", "))
                }
            )
        }
    });
    let greptime = p.get("greptime").filter(|v| !v.is_null()).map(|x| {
        let store = x
            .get("storage")
            .map(|s| fmt::words(&text(s, &["kind"])))
            .unwrap_or_default();
        format!(
            "GreptimeDB on {} · storage {}",
            names(x, "servers").join(", "),
            store
        )
    });
    view! {
        <details class="details pad">
            <summary>"Plan for this cell"</summary>
            {(!pg.is_empty()).then(|| view! {
                <h4 class="sub-title">"PostgreSQL clusters"</h4>
                <ul class="rows dense">
                    {pg.iter().map(|c| {
                        let members: Vec<String> = names(c, "members");
                        let followers: Vec<String> = names(c, "followers");
                        let r = c.get("role").cloned().unwrap_or(Value::Null);
                        let role = match text(&r, &["role"]).as_str() {
                            "standby" => format!("standby of {}", text(&r, &["following"])),
                            "retire" => format!("retiring to {}", text(&r, &["to"])),
                            "" => "—".to_string(),
                            o => o.to_string(),
                        };
                        let role_class = if role == "primary" { "chip t-accent" } else { "chip" };
                        let kind = c.get("kind").cloned().unwrap_or(Value::Null);
                        let own = text(&kind, &["kind"]) != "guardian";
                        view! {
                            <li class="row">
                                <Icon name="database" />
                                <span class="mono strong">{text(c, &["scope"])}</span>
                                <span class=role_class>{role}</span>
                                <span class="muted small">{if own { format!("{} of {}", text(c, &["level"]), text(c, &["source"])) } else { format!("{} copy of {} for {}", text(&kind, &["mode"]), text(c, &["level"]), text(c, &["source"])) }}</span>
                                <span class="grow"></span>
                                <span class="chip-row">{members.into_iter().map(|m| view! { <span class="chip mono">{m}</span> }).collect_view()}</span>
                                {(!followers.is_empty()).then(|| view! { <span class="muted small">{format!("followed by {}", followers.join(", "))}</span> })}
                            </li>
                        }
                    }).collect_view()}
                </ul>
            })}
            <dl class="kvs">
                {(!etcd.is_empty()).then(|| view! { <Kv k="etcd members">{etcd.join(", ")}</Kv> })}
                {s3.map(|x| view! { <Kv k="Object storage">{x}</Kv> })}
                {(!queues.is_empty()).then(|| view! { <Kv k="Queues">{queues.join("; ")}</Kv> })}
                {(!caches.is_empty()).then(|| view! { <Kv k="Caches">{caches.join("; ")}</Kv> })}
                {greptime.map(|x| view! { <Kv k="Metrics and logs">{x}</Kv> })}
                {(!remote.is_empty()).then(|| view! { <Kv k="Local read replicas">{remote.join("; ")}</Kv> })}
            </dl>
        </details>
    }
}

#[component]
fn BackupsTab(
    backups: RwSignal<Load<Vec<BackupView>>>,
    services: RwSignal<Load<ServicesOverview>>,
) -> impl IntoView {
    let c = ctx();
    move || {
        backups.with(|l| {
            loaded(l, "This panel cannot list backups.", |list| {
                let now = c.clock.get_untracked();
                let plan = services.with_untracked(|s| s.data.as_ref().and_then(|d| d.plan.clone()));
                let mut by_cell: BTreeMap<String, Vec<BackupView>> = BTreeMap::new();
                for b in list {
                    by_cell.entry(b.cell.clone()).or_default().push(b);
                }
                for pc in plan
                    .as_ref()
                    .and_then(|p| p.get("cells"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(id) = pc.get("cell").and_then(Value::as_str) {
                        by_cell.entry(id.to_string()).or_default();
                    }
                }
                if by_cell.is_empty() {
                    return view! { <Empty title="No backups yet" text="Each cell backs up its PostgreSQL clusters and object storage to its guardians. Results appear here after the first run." icon="database" /> }.into_any();
                }
                view! {
                    {by_cell.into_iter().map(|(cell, mut rows)| {
                        rows.sort_by(|a, b| a.service.cmp(&b.service).then(a.repo.cmp(&b.repo)));
                        let scopes = scopes_of(&plan, &cell);
                        let scope_ids: Vec<String> = scopes.iter().map(|s| s.0.clone()).collect();
                        let repos: Vec<String> = rows.iter().map(|r| r.repo.clone()).collect::<BTreeSet<_>>().into_iter().collect();
                        let (c1, c2) = (cell.clone(), cell.clone());
                        let (s1, r1) = (scope_ids.clone(), repos.clone());
                        let empty = rows.is_empty();
                        view! {
                            <section class="card flush">
                                <header class="card-head pad">
                                    <Icon name="database" />
                                    <h2><CellLink id=cell.clone() /></h2>
                                    <span class="count">{rows.len()}</span>
                                    <span class="grow"></span>
                                    <button class="btn sm" on:click=move |_| c.open(acts::restore_check(&c2, None, None))><Icon name="restore" />"Check restores"</button>
                                    <button class="btn sm primary" on:click=move |_| c.open(acts::backup_run(&c1, s1.clone(), r1.clone()))><Icon name="play" />"Back up now"</button>
                                </header>
                                {empty.then(|| view! { <p class="muted pad">"No backup recorded yet. Backups run on schedule once the cell has a PostgreSQL cluster or object storage to keep."</p> })}
                                <div class="table-wrap" style:display=if empty { "none" } else { "" }>
                                    <table class="table">
                                        <thead><tr><th>"Service"</th><th>"Repository"</th><th>"Last backup"</th><th class="r">"Size"</th><th class="r">"Took"</th><th>"Restore check"</th><th class="r"><span class="sr">"Actions"</span></th></tr></thead>
                                        <tbody>
                                            {rows.into_iter().map(|b| {
                                                let level = b.service.strip_prefix("postgresql/").map(str::to_string);
                                                let scope = level.as_ref().and_then(|lv| scopes.iter().find(|s| &s.1 == lv).map(|s| s.0.clone()));
                                                let stale = b.last_ok.as_ref().is_none_or(|x| now.saturating_sub(x.at.wall_ms) > STALE_MS);
                                                let (cell2, repo2) = (b.cell.clone(), b.repo.clone());
                                                let sc = scope.clone();
                                                let can_check = b.service.starts_with("postgresql");
                                                view! {
                                                    <tr class:warn-row=b.last.as_ref().is_some_and(|x| !x.ok)>
                                                        <td><span class="mono strong">{b.service.clone()}</span>{scope.clone().map(|s| view! { <span class="muted small block mono">{s}</span> })}</td>
                                                        <td><span class="mono">{b.repo.clone()}</span></td>
                                                        <td>
                                                            {match &b.last {
                                                                None => view! { <span class="muted">"Never"</span> }.into_any(),
                                                                Some(x) => view! {
                                                                    <span class="backup-line" title=x.detail.clone()>
                                                                        <span class=if x.ok { "chip t-good" } else { "chip t-outage" }><Icon name=if x.ok { "check" } else { "x" } />{fmt::title(&x.kind)}</span>
                                                                        <span class="small">{fmt::ago(x.at.wall_ms, now)}</span>
                                                                    </span>
                                                                    {(!x.ok).then(|| view! { <span class="bad-text small block">{x.detail.clone()}</span> })}
                                                                }.into_any(),
                                                            }}
                                                            {(stale && b.last.is_some()).then(|| view! {
                                                                <span class="chip t-danger" title="No good backup in the last 26 hours">{match &b.last_ok { Some(x) => format!("last good {}", fmt::ago(x.at.wall_ms, now)), None => "never good".into() }}</span>
                                                            })}
                                                        </td>
                                                        <td class="r num nowrap">{b.last.as_ref().filter(|x| x.ok).or(b.last_ok.as_ref()).map(|x| fmt::bytes(x.size_bytes)).unwrap_or_else(|| "—".into())}</td>
                                                        <td class="r num nowrap">{b.last.as_ref().map(|x| fmt::took(x.duration_ms)).unwrap_or_else(|| "—".into())}</td>
                                                        <td>
                                                            {match &b.restore_check {
                                                                None => view! { <span class="muted small">"Not checked"</span> }.into_any(),
                                                                Some(r) => view! {
                                                                    <span class="backup-line" title=r.detail.clone()>
                                                                        <span class=if r.ok { "chip t-good" } else { "chip t-outage" }><Icon name=if r.ok { "check" } else { "x" } />{if r.ok { "Restores" } else { "Failed" }}</span>
                                                                        <span class="small">{format!("{} · {}", fmt::ago(r.at.wall_ms, now), fmt::took(r.duration_ms))}</span>
                                                                    </span>
                                                                }.into_any(),
                                                            }}
                                                        </td>
                                                        <td class="r">
                                                            {can_check.then(|| view! {
                                                                <button class="btn sm ghost" on:click=move |_| c.open(acts::restore_check(&cell2, sc.as_deref(), Some(&repo2)))><Icon name="restore" />"Check"</button>
                                                            })}
                                                        </td>
                                                    </tr>
                                                }
                                            }).collect_view()}
                                        </tbody>
                                    </table>
                                </div>
                            </section>
                        }
                    }).collect_view()}
                }
                .into_any()
            })
        })
    }
}

#[component]
fn GuardiansTab(cell: RwSignal<String>) -> impl IntoView {
    let c = ctx();
    let rows = Memo::new(move |_| {
        let want = cell.get();
        let takeovers = c
            .state
            .with(|s| s.as_ref().map(|s| s.takeovers.clone()).unwrap_or_default());
        c.overview.with(|o| {
            o.as_ref()
                .map(|o| {
                    o.cells
                        .iter()
                        .filter(|x| want.is_empty() || x.id == want)
                        .map(|x| {
                            let t = takeovers.iter().rev().find(|t| t.cell == x.id).cloned();
                            (x.clone(), t)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    view! {
        <p class="muted small">"Guardians keep copies of a cell's data. When a cell is lost, one of them can serve its users until it returns."</p>
        {move || {
            let list = rows.get();
            if list.is_empty() {
                return view! { <Skeleton lines=4 /> }.into_any();
            }
            let served: Vec<_> = list.iter().filter(|(x, _)| x.served_by.is_some()).cloned().collect();
            view! {
                {(!served.is_empty()).then(|| view! {
                    <div class="note split">
                        <Icon name="split" />
                        <p>{format!("{} served by a guardian now: ", fmt::plural(served.len() as u64, "cell is", "cells are"))}<strong>{served.iter().map(|(x, _)| format!("{} by {}", x.id, x.served_by.clone().unwrap_or_default())).collect::<Vec<_>>().join(", ")}</strong></p>
                    </div>
                })}
                <div class="table-wrap card flush">
                    <table class="table">
                        <thead><tr><th>"Cell"</th><th>"Status"</th><th>"Guardians"</th><th>"Takeover"</th><th class="r"><span class="sr">"Actions"</span></th></tr></thead>
                        <tbody>
                            {list.into_iter().map(|(x, t)| {
                                let id = x.id.clone();
                                let id2 = x.id.clone();
                                let gs = x.guardians.clone();
                                let served = x.served_by.clone();
                                let status = x.status.clone();
                                view! {
                                    <tr>
                                        <td><CellLink id=x.id.clone() /><span class="muted small block">{x.name.clone()}</span></td>
                                        <td><Badge status=Signal::derive(move || status.clone()) /></td>
                                        <td>
                                            <span class="chip-row">
                                                {if gs.is_empty() { view! { <span class="muted small">"None: this cell has no copy elsewhere"</span> }.into_any() } else {
                                                    gs.iter().map(|g| view! { <span class=if g.mode == "hot" { "chip t-accent" } else { "chip" } title=format!("{} copy", g.mode)><Icon name="shield" />{format!("{} · {}", g.cell, g.mode)}</span> }).collect_view().into_any()
                                                }}
                                            </span>
                                        </td>
                                        <td>
                                            {match (&served, &t) {
                                                (Some(g), Some(t)) => view! { <span class="chip t-danger"><Icon name="split" />{format!("Served by {g} since {}", fmt::stamp(t.at.wall_ms, c.clock.get_untracked()))}</span> }.into_any(),
                                                (Some(g), None) => view! { <span class="chip t-danger">{format!("Served by {g}")}</span> }.into_any(),
                                                _ => view! { <span class="muted small">"At home"</span> }.into_any(),
                                            }}
                                        </td>
                                        <td class="r nowrap">
                                            {match served.clone() {
                                                Some(g) => view! { <button class="btn sm" on:click=move |_| c.open(acts::guardian_return(&id, &g))><Icon name="undo" />"Return home"</button> }.into_any(),
                                                None => {
                                                    let choices: Vec<(String, String)> = gs.iter().map(|g| (g.cell.clone(), format!("{} ({} copy)", g.cell, g.mode))).collect();
                                                    let best = gs.iter().find(|g| g.mode == "hot").or(gs.first()).map(|g| g.cell.clone()).unwrap_or_default();
                                                    (!choices.is_empty()).then(|| view! {
                                                        <button class="btn sm danger-ghost" on:click=move |_| c.open(acts::failover(&id2, choices.clone(), &best))><Icon name="shield" />"Take over"</button>
                                                    }).into_any()
                                                }
                                            }}
                                        </td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                </div>
            }.into_any()
        }}
    }
}

#[component]
fn ConnectionsTab(cell: RwSignal<String>) -> impl IntoView {
    let c = ctx();
    let app = RwSignal::new(String::new());
    let apps = Signal::derive(move || {
        let mut v = vec![(String::new(), "Pick an application".to_string())];
        c.state.with(|s| {
            if let Some(s) = s {
                for (l, m) in &s.apps {
                    for a in m.keys() {
                        v.push((format!("{l}/{a}"), format!("{a} in {l}")));
                    }
                }
            }
        });
        v
    });
    let data = fetch_on::<AppConnection>(
        move || {
            let a = app.get();
            let (l, n) = a.split_once('/')?;
            Some(with_cell(
                &format!("/services/apps/{}/{}/connection", api::q(l), api::q(n)),
                &cell.get(),
            ))
        },
        Every::Kinds(&[
            "app_deploy",
            "secret_set",
            "secret_remove",
            "secrets_rotate",
        ]),
    );
    view! {
        <div class="filters">
            <Picker id="conn-app" label="Application" value=app opts=apps />
            <p class="muted small grow">"What each copy of the application gets to reach its data services. Secret values are never shown: only the Podman secret and the path in the secret store."</p>
        </div>
        {move || {
            if app.with(|a| a.is_empty()) {
                return view! { <Empty title="Pick an application" text="See the addresses, users and secrets its copies receive in each cell." icon="box" /> }.into_any();
            }
            data.with(|l| loaded(l, "This panel cannot reach its server's services duty.", |conn| {
                if conn.copies.is_empty() {
                    return view! { <p class="muted">"This application has no copies in the chosen cells."</p> }.into_any();
                }
                view! {
                    <div class="grid-2">
                        {conn.copies.into_iter().map(|cp| {
                            let env = cp.env.clone();
                            let secrets = cp.secrets.clone();
                            let notes = cp.notes.clone();
                            let bare = env.is_empty() && secrets.is_empty() && notes.is_empty();
                            view! {
                            <section class="card">
                                <header class="card-head">
                                    <Icon name="hex" />
                                    <h3><CellLink id=cp.cell.clone() /></h3>
                                </header>
                                {bare.then(|| view! { <p class="muted small">"This copy uses no data service of the cell: no addresses, users or secrets are handed to it."</p> })}
                                {(!env.is_empty()).then(move || view! {
                                    <h4 class="sub-title">"Environment"</h4>
                                    <dl class="kvs mono-kvs">
                                        {env.into_iter().map(|e| view! { <Kv k=e.name.clone()><span class="mono">{e.value.clone()}</span></Kv> }).collect_view()}
                                    </dl>
                                })}
                                {(!secrets.is_empty()).then(move || view! {
                                    <h4 class="sub-title">"Secrets"</h4>
                                    <ul class="rows dense">
                                        {secrets.into_iter().map(|x| view! {
                                            <li class="row">
                                                <Icon name="key" />
                                                <span class="mono strong">{x.env.clone()}</span>
                                                <span class="muted small mono ellipsis" title="Podman secret">{x.podman_secret.clone()}</span>
                                                <span class="grow"></span>
                                                <span class="muted small mono" title="Path in the secret store">{x.store_path.clone()}</span>
                                            </li>
                                        }).collect_view()}
                                    </ul>
                                })}
                                {(!notes.is_empty()).then(move || view! {
                                    <ul class="plain small muted">{notes.into_iter().map(|n| view! { <li>{n}</li> }).collect_view()}</ul>
                                })}
                            </section>
                            }
                        }).collect_view()}
                    </div>
                }.into_any()
            }))
        }}
    }
}
