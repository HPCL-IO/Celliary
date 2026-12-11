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

const UNIT_KINDS: &[&str] = &[
    "unit_home_set",
    "guardian_takeover",
    "guardian_return",
    "app_remove",
];
const NAME_KINDS: &[&str] = &["name_claim", "name_release", "app_remove"];

fn arr(v: &Value, k: &str) -> Vec<Value> {
    v.get(k)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn app_of(v: &Value) -> String {
    match v.get("app") {
        Some(Value::Object(_)) => {
            let a = v.get("app").cloned().unwrap_or(Value::Null);
            format!("{}/{}", text(&a, &["level"]), text(&a, &["app"]))
        }
        _ => text(v, &["app"]),
    }
}

fn unit_of(v: &Value) -> String {
    match v.get("unit") {
        Some(Value::Object(_)) => {
            let u = v.get("unit").cloned().unwrap_or(Value::Null);
            format!("{}/{}", text(&u, &["kind"]), text(&u, &["unit"]))
        }
        _ => format!("{}/{}", text(v, &["kind"]), text(v, &["unit"])),
    }
}

fn rel_finished(state: &str) -> bool {
    matches!(state, "done" | "aborted" | "failed")
}

fn rel_tone(state: &str) -> &'static str {
    match state {
        "done" => "good",
        "aborted" | "aborting" => "danger",
        "failed" => "outage",
        _ => "accent",
    }
}

const REL_STEPS: [&str; 6] = [
    "fencing",
    "exporting",
    "shipping",
    "importing",
    "activated",
    "done",
];

#[component]
pub fn UnitsPage() -> impl IntoView {
    let tab = routed_tab(Route::Units, "units");
    view! {
        <Page
            title="Units and names"
            sub="Level 2 applications keep their data in units. Each unit has one home cell at a time; its epoch grows with every move. Names are claimed once in the whole comb."
        >
            <Tabs
                label="Units and names"
                tabs=vec![("units", "Units".to_string()), ("moves", "Relocations".to_string()), ("names", "Names".to_string()), ("queues", "Queues".to_string()), ("cellmap", "Cell map".to_string())]
                active=tab
            />
            {move || match tab.get() {
                "moves" => view! { <MovesTab /> }.into_any(),
                "names" => view! { <NamesTab /> }.into_any(),
                "queues" => view! { <QueuesTab /> }.into_any(),
                "cellmap" => view! { <CellMapTab /> }.into_any(),
                _ => view! { <UnitsTab /> }.into_any(),
            }}
        </Page>
    }
}

#[component]
fn UnitsTab() -> impl IntoView {
    let c = ctx();
    let level = RwSignal::new(String::new());
    let app = RwSignal::new(String::new());
    let cell = RwSignal::new(String::new());
    let kind = RwSignal::new(String::new());
    let typed_kind = RwSignal::new(String::new());
    let path = move || {
        let mut p = "/sdk/units?limit=500".to_string();
        for (k, v) in [
            ("level", level.get()),
            ("app", app.get()),
            ("cell", cell.get()),
            ("kind", kind.get()),
        ] {
            if !v.is_empty() {
                p.push_str(&format!("&{k}={}", api::q(&v)));
            }
        }
        Some(p)
    };
    let data = fetch_on::<SdkUnits>(path, Every::SlowOr(UNIT_KINDS));
    let levels = Signal::derive(move || {
        let mut v = vec![(String::new(), "All levels".to_string())];
        c.state.with(|s| {
            if let Some(s) = s {
                v.extend(s.levels.keys().map(|l| (l.clone(), l.clone())));
            }
        });
        v
    });
    let apps = Signal::derive(move || {
        let lv = level.get();
        let mut v = vec![(String::new(), "All applications".to_string())];
        c.state.with(|s| {
            if let Some(s) = s {
                let mut names: Vec<String> = s
                    .apps
                    .iter()
                    .filter(|(l, _)| lv.is_empty() || **l == lv)
                    .flat_map(|(_, m)| m.keys().cloned())
                    .collect();
                names.sort();
                names.dedup();
                v.extend(names.into_iter().map(|a| (a.clone(), a)));
            }
        });
        v
    });
    let debounce: StoredValue<Option<leptos::prelude::TimeoutHandle>> = StoredValue::new(None);
    let on_kind = move |v: String| {
        typed_kind.set(v.clone());
        if let Some(h) = debounce.get_value() {
            h.clear();
        }
        let h = set_timeout_with_handle(move || kind.set(v), std::time::Duration::from_millis(300))
            .ok();
        debounce.set_value(h);
    };
    view! {
        <div class="filters" role="search">
            <Picker id="u-level" label="Level" value=level opts=levels />
            <Picker id="u-app" label="Application" value=app opts=apps />
            <Picker id="u-cell" label="Home cell" value=cell opts=Signal::derive(move || cell_opts(c, "All cells")) />
            <div class="field inline">
                <label for="u-kind">"Kind"</label>
                <input id="u-kind" type="search" placeholder="Any kind" autocomplete="off" spellcheck="false" prop:value=move || typed_kind.get() on:input=move |e| on_kind(event_target_value(&e)) />
            </div>
        </div>
        {move || data.with(|l| loaded(l, "This panel cannot reach the SDK duty of its server.", |d| {
            if d.units.is_empty() {
                return view! { <Empty title="No units" text="Level 2 applications create units through the SDK. None matches." icon="units" /> }.into_any();
            }
            let n = d.units.len();
            let mut by_cell: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
            for u in &d.units {
                *by_cell.entry(u.home.clone()).or_default() += 1;
            }
            let max = by_cell.values().copied().max().unwrap_or(1).max(1) as f64;
            view! {
                <section class="card">
                    <header class="card-head"><Icon name="hex" /><h3>"Homes"</h3><span class="muted small">{if n >= 500 { "first 500 units".to_string() } else { fmt::plural(n as u64, "unit", "units") }}</span></header>
                    <ul class="bars">
                        {by_cell.into_iter().map(|(cl, k)| view! {
                            <li class="bar-row">
                                <span class="bar-name"><CellLink id=cl.clone() /></span>
                                <span class="bar" aria-hidden="true"><span style:width=format!("{:.1}%", k as f64 / max * 100.0)></span></span>
                                <span class="num bar-value">{k}</span>
                            </li>
                        }).collect_view()}
                    </ul>
                </section>
                <div class="table-wrap card flush">
                    <table class="table">
                        <thead><tr><th>"Application"</th><th>"Unit"</th><th>"Home"</th><th class="r">"Epoch"</th><th class="r"><span class="sr">"Actions"</span></th></tr></thead>
                        <tbody>
                            {d.units.into_iter().map(|u| {
                                let (u1, u2) = (u.clone(), u.clone());
                                view! {
                                    <tr>
                                        <td><span class="muted small">{u.level.clone()} "/"</span><span class="strong">{u.app.clone()}</span></td>
                                        <td><span class="chip">{u.kind.clone()}</span>" "<span class="mono">{u.unit.clone()}</span></td>
                                        <td><CellLink id=u.home.clone() /></td>
                                        <td class="r num">{u.epoch}</td>
                                        <td class="r nowrap">
                                            <button class="btn sm ghost" on:click=move |_| c.open(acts::unit_relocate(&u1, cell_choices(c)))><Icon name="move" />"Move"</button>
                                            <button class="btn sm danger-ghost" on:click=move |_| c.open(acts::unit_failover(&u2, cell_choices(c)))><Icon name="shield" />"Fail over"</button>
                                        </td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                </div>
            }.into_any()
        }))}
    }
}

#[component]
fn MovesTab() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<SdkQueues>(|| Some("/sdk/queues".into()), Every::Pulse);
    move || {
        data.with(|l| {
            loaded(l, "This panel cannot reach the SDK duty of its server.", |q| {
                let now = c.clock.get_untracked();
                let mut rels: Vec<(String, Value)> = Vec::new();
                let mut seen = std::collections::BTreeSet::new();
                for s in &q.servers {
                    let srv = text(s, &["server"]);
                    for r in arr(s, "relocations").into_iter().chain(arr(s, "incoming")) {
                        let id = text(&r, &["id"]);
                        if seen.insert(id) {
                            rels.push((srv.clone(), r));
                        }
                    }
                }
                rels.sort_by_key(|(_, r)| (rel_finished(&text(r, &["state"])), std::cmp::Reverse(when_ms(r, &["at_ms"]).unwrap_or(0))));
                if rels.is_empty() {
                    return view! { <Empty title="No relocations" text={format!("Servers of {} are not moving any unit. Move one from the Units tab.", q.cell)} icon="move" /> }.into_any();
                }
                view! {
                    <p class="muted small">{format!("Relocations coordinated by or arriving at {}. Updates every couple of seconds.", q.cell)}</p>
                    <div class="release-list">
                        {rels.into_iter().map(|(srv, r)| {
                            let state = text(&r, &["state"]);
                            let id = text(&r, &["id"]);
                            let what = format!("{} of {}", unit_of(&r), app_of(&r));
                            let what2 = what.clone();
                            let id2 = id.clone();
                            let step = REL_STEPS.iter().position(|x| *x == state);
                            let done = rel_finished(&state);
                            let can_abort = !done && !matches!(state.as_str(), "activated" | "aborting");
                            let err = r.get("error").and_then(Value::as_str).map(str::to_string).filter(|e| !e.is_empty());
                            view! {
                                <article class="card release">
                                    <header class="card-head">
                                        <Icon name="move" />
                                        <h3><span class="mono">{what}</span></h3>
                                        <span class="muted small">{format!("{} → {} · epoch {} → {}", text(&r, &["from"]), text(&r, &["to"]), text(&r, &["epoch"]), text(&r, &["new_epoch", "epoch"]))}</span>
                                        <span class="grow"></span>
                                        <span class=format!("chip t-{}", rel_tone(&state))>{fmt::title(&state)}</span>
                                        {can_abort.then(|| view! { <button class="btn sm danger-ghost" on:click=move |_| c.open(acts::relocation_abort(&id2, &what2))><Icon name="x" />"Abort"</button> })}
                                    </header>
                                    <ol class="stages six" aria-label="Steps">
                                        {REL_STEPS.iter().enumerate().map(|(i, name)| {
                                            let st = match step {
                                                _ if state == "failed" || state == "aborted" || state == "aborting" => if i == 0 { "failed" } else { "skipped" },
                                                Some(k) if i < k || state == "done" => "done",
                                                Some(k) if i == k => "current",
                                                _ => "pending",
                                            };
                                            view! {
                                                <li class=format!("stage st-{st}")>
                                                    <span class="stage-dot" aria-hidden="true">{match st { "done" => view! { <Icon name="check" /> }.into_any(), "failed" => view! { <Icon name="x" /> }.into_any(), _ => ().into_any() }}</span>
                                                    <span class="stage-name">{fmt::title(name)}<span class="sr">{format!(": {st}")}</span></span>
                                                </li>
                                            }
                                        }).collect_view()}
                                    </ol>
                                    {err.map(|e| view! { <div class="note bad"><Icon name="danger" /><p>{e}</p></div> })}
                                    <footer class="card-foot">
                                        <span class="muted small mono">{id}</span>
                                        <span class="grow"></span>
                                        <span class="muted small">{format!("coordinator {} · seen on {}", text(&r, &["coordinator"]), srv)}{when_ms(&r, &["at_ms"]).map(|t| format!(" · {}", fmt::ago(t, now))).unwrap_or_default()}</span>
                                    </footer>
                                </article>
                            }
                        }).collect_view()}
                    </div>
                }
                .into_any()
            })
        })
    }
}

#[component]
fn NamesTab() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<SdkNames>(|| Some("/sdk/names".into()), Every::SlowOr(NAME_KINDS));
    let query = RwSignal::new(String::new());
    view! {
        <div class="filters" role="search">
            <div class="field inline grow-field">
                <label for="names-q" class="sr">"Filter names"</label>
                <span class="input-icon"><Icon name="search" /></span>
                <input id="names-q" type="search" placeholder="Name, space, unit or application" autocomplete="off" spellcheck="false" prop:value=move || query.get() on:input=move |e| query.set(event_target_value(&e)) />
            </div>
        </div>
        {move || data.with(|l| loaded(l, "This panel cannot reach the SDK duty of its server.", |d| {
            let q = query.get().to_lowercase();
            let now = c.clock.get_untracked();
            let total = d.names.len();
            let list: Vec<SdkName> = d.names.into_iter().filter(|n| {
                q.is_empty() || [&n.name, &n.space, &n.unit, &n.app, &n.level].iter().any(|x| x.to_lowercase().contains(&q))
            }).collect();
            if total == 0 {
                return view! { <Empty title="No names claimed" text="Applications claim names such as user handles through the SDK. Each name is held by one unit in the whole comb." icon="tag" /> }.into_any();
            }
            if list.is_empty() {
                return view! { <p class="muted">"No name matches."</p> }.into_any();
            }
            view! {
                <div class="table-wrap card flush">
                    <table class="table">
                        <thead><tr><th>"Name"</th><th>"Space"</th><th>"Application"</th><th>"Held by"</th><th>"Cell"</th><th>"Claimed"</th><th class="r"><span class="sr">"Actions"</span></th></tr></thead>
                        <tbody>
                            {list.into_iter().map(|n| {
                                let n2 = n.clone();
                                view! {
                                    <tr>
                                        <td class="mono strong">{n.name.clone()}</td>
                                        <td><span class="chip">{n.space.clone()}</span></td>
                                        <td><span class="muted small">{n.level.clone()} "/"</span>{n.app.clone()}</td>
                                        <td class="mono small">{format!("{}/{}", n.kind, n.unit)}</td>
                                        <td><CellLink id=n.cell.clone() /></td>
                                        <td class="muted small nowrap">{fmt::ago(n.at_ms, now)}</td>
                                        <td class="r"><button class="btn sm danger-ghost" on:click=move |_| c.open(acts::name_release(&n2))>"Release"</button></td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                </div>
            }.into_any()
        }))}
    }
}

#[component]
fn QueuesTab() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<SdkQueues>(|| Some("/sdk/queues".into()), Every::Pulse);
    move || {
        data.with(|l| {
            loaded(l, "This panel cannot reach the SDK duty of its server.", |q| {
                let now = c.clock.get_untracked();
                view! {
                    <p class="muted small">{format!("Hand-off queues of the servers of {}: messages waiting for units that live in other cells.", q.cell)}</p>
                    {(!q.missing.is_empty()).then(|| view! {
                        <div class="note warn"><Icon name="danger" /><div><p class="strong">"Some servers did not answer"</p><ul class="plain">{q.missing.iter().map(|m| view! { <li><span class="mono">{m.server.clone()}</span>": "{m.error.clone()}</li> }).collect_view()}</ul></div></div>
                    })}
                    {q.servers.into_iter().map(|s| {
                        let outbox = arr(&s, "outbox");
                        let feeds = arr(&s, "feeds");
                        let fences = arr(&s, "fences");
                        let claims = arr(&s, "claims");
                        let failovers = arr(&s, "failovers");
                        let unreachable: Vec<String> = arr(&s, "unreachable").iter().map(cell_text).collect();
                        let errors: Vec<String> = arr(&s, "errors").iter().map(cell_text).collect();
                        let queued: u64 = outbox.iter().filter_map(|o| num(o, &["queued"])).map(|x| x.max(0.0) as u64).sum();
                        let held: u64 = outbox.iter().filter_map(|o| num(o, &["held"])).map(|x| x.max(0.0) as u64).sum();
                        view! {
                            <section class="card">
                                <header class="card-head">
                                    <Icon name="server" />
                                    <h3><ServerLink id=text(&s, &["server"]) /></h3>
                                    <span class="muted small">{format!("{} queued · {} held · {} · {}", queued, held, fmt::plural(fences.len() as u64, "fence", "fences"), fmt::plural(claims.len() as u64, "pending claim", "pending claims"))}</span>
                                    <span class="grow"></span>
                                    {(!unreachable.is_empty()).then(|| view! { <span class="chip t-danger"><Icon name="split" />{format!("Cannot reach {}", unreachable.join(", "))}</span> })}
                                </header>
                                {(!errors.is_empty()).then(|| view! { <div class="note bad"><Icon name="danger" /><ul class="plain">{errors.iter().map(|e| view! { <li>{e.clone()}</li> }).collect_view()}</ul></div> })}
                                {if outbox.is_empty() {
                                    view! { <p class="muted small">"Nothing waits to be handed over."</p> }.into_any()
                                } else {
                                    view! {
                                        <div class="table-wrap">
                                            <table class="table compact">
                                                <thead><tr><th>"Stream"</th><th>"Application"</th><th>"To"</th><th>"Holder"</th><th class="r">"Queued"</th><th class="r">"Held"</th><th class="r">"Failures"</th><th>"Last error"</th></tr></thead>
                                                <tbody>
                                                    {outbox.iter().map(|o| {
                                                        let fails = num(o, &["fails"]).unwrap_or(0.0);
                                                        view! {
                                                            <tr class:warn-row={fails > 0.0}>
                                                                <td class="mono small">{text(o, &["stream"])}</td>
                                                                <td>{text(o, &["app"])}</td>
                                                                <td><CellLink id=text(o, &["to_cell"]) /></td>
                                                                <td class="mono small">{let h = text(o, &["holder"]); if h.is_empty() { "—".to_string() } else { h }}</td>
                                                                <td class="r num">{cell_text(o.get("queued").unwrap_or(&Value::Null))}</td>
                                                                <td class="r num">{cell_text(o.get("held").unwrap_or(&Value::Null))}</td>
                                                                <td class="r num">{fails}</td>
                                                                <td class="bad-text small ellipsis">{text(o, &["last_error"])}</td>
                                                            </tr>
                                                        }
                                                    }).collect_view()}
                                                </tbody>
                                            </table>
                                        </div>
                                    }.into_any()
                                }}
                                {(!feeds.is_empty() || !fences.is_empty() || !failovers.is_empty()).then(|| view! {
                                    <dl class="kvs">
                                        {(!feeds.is_empty()).then(|| view! { <Kv k="Feeds">{feeds.iter().map(|f| format!("{}: {}", text(f, &["app"]), text(f, &["items"]))).collect::<Vec<_>>().join(", ")}</Kv> })}
                                        {(!fences.is_empty()).then(|| view! { <Kv k="Fenced units">{fences.iter().map(|f| format!("{} of {} → {}", unit_of(f), app_of(f), text(f, &["to"]))).collect::<Vec<_>>().join("; ")}</Kv> })}
                                        {(!failovers.is_empty()).then(|| view! { <Kv k="Failovers">{failovers.iter().map(|f| format!("{} of {} from {}{}", unit_of(f), app_of(f), text(f, &["from"]), when_ms(f, &["at_ms"]).map(|t| format!(", {}", fmt::ago(t, now))).unwrap_or_default())).collect::<Vec<_>>().join("; ")}</Kv> })}
                                    </dl>
                                })}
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
fn CellMapTab() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<SdkCellMap>(
        || Some("/sdk/cellmap".into()),
        Every::Kinds(&[
            "cell_create",
            "cell_set_guardians",
            "server_join",
            "server_remove",
            "server_set_roles",
        ]),
    );
    move || {
        data.with(|l| {
            loaded(l, "This panel cannot reach the SDK duty of its server.", |m| {
                let now = c.clock.get_untracked();
                view! {
                    <section class="card">
                        <header class="card-head">
                            <Icon name="map" />
                            <h2>"Signed cell map"</h2>
                            <span class="grow"></span>
                            <span class="muted small">{format!("issued {}", fmt::ago(m.issued_ms, now))}</span>
                        </header>
                        <p class="muted small">"Clients of level 2 applications fetch this map to find the entry servers of each cell. Voters of every cell sign their section; the root of trust vouches for the cells."</p>
                        <dl class="kvs">
                            <Kv k="Comb">{m.comb.clone()}</Kv>
                            <Kv k="Root key"><span class="mono small" title=m.root_public.clone()>{fmt::short(&m.root_public, 28)}</span></Kv>
                        </dl>
                    </section>
                    <div class="table-wrap card flush">
                        <table class="table">
                            <thead><tr><th>"Cell"</th><th>"Where"</th><th>"Guardians"</th><th>"Section"</th><th class="r">"Voters"</th><th class="r">"Entries"</th><th class="r">"Signatures"</th><th>"Root proof"</th></tr></thead>
                            <tbody>
                                {m.cells.iter().map(|cl| {
                                    let sec = cl.get("section").filter(|v| !v.is_null()).cloned();
                                    let inner = sec.as_ref().and_then(|s| s.get("section")).cloned().unwrap_or(Value::Null);
                                    let sigs = sec.as_ref().map(|s| arr(s, "signatures").len()).unwrap_or(0);
                                    let voters = arr(&inner, "voters").len();
                                    let entries = arr(&inner, "entries").len();
                                    let expires = when_ms(&inner, &["expires_ms"]);
                                    let guards: Vec<String> = arr(cl, "guardians").iter().map(cell_text).collect();
                                    let proof = cl.get("proof").is_some_and(|p| !p.is_null());
                                    let expired = expires.is_some_and(|e| e < now);
                                    view! {
                                        <tr class:warn-row=sec.is_none() || expired>
                                            <td><CellLink id=text(cl, &["cell"]) /><span class="muted small block">{text(cl, &["name"])}</span></td>
                                            <td class="small">{format!("{} · {}", text(cl, &["city"]), text(cl, &["zone"]))}</td>
                                            <td class="small">{if guards.is_empty() { "—".to_string() } else { guards.join(", ") }}</td>
                                            <td class="small">{match (&sec, expires) {
                                                (None, _) => view! { <span class="chip t-danger">"Not signed"</span> }.into_any(),
                                                (Some(_), Some(e)) if e < now => view! { <span class="chip t-outage">"Expired"</span> }.into_any(),
                                                (Some(_), Some(e)) => view! { <span>{format!("valid {}", fmt::ago(e, now).replace("in ", "for "))}</span> }.into_any(),
                                                (Some(_), None) => view! { <span>"Signed"</span> }.into_any(),
                                            }}</td>
                                            <td class="r num">{voters}</td>
                                            <td class="r num">{entries}</td>
                                            <td class="r num">{sigs}</td>
                                            <td>{yes_no(proof, "Present", "Missing")}</td>
                                        </tr>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                }
                .into_any()
            })
        })
    }
}
