use crate::api;
use crate::fmt;
use crate::store::*;
use crate::ui::kit::*;
use crate::ui::parts::*;
use crate::ui::shell::Page;
use leptos::prelude::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn err_tone(rate: f64) -> &'static str {
    if rate >= 2.0 {
        "bad"
    } else if rate >= 0.5 {
        "warn"
    } else {
        "ok"
    }
}

#[component]
pub fn ApmPage() -> impl IntoView {
    let tab = RwSignal::new("services");
    let service: RwSignal<Option<String>> = RwSignal::new(None);
    let services = fetch_on::<Value>(|| Some("/apm/services".into()), Every::Slow);
    view! {
        <Page title="APM" sub="Requests, latency and errors of every service, from traces the servers collect.">
            {move || services.with(|s| s.err.clone()).filter(|e| e.unavailable()).map(|_| view! {
                <Empty title="Tracing is not configured on this panel" text="Connect the observability store to see services, traces and logs." icon="activity" />
            })}
            <Show when=move || services.with(|s| s.err.as_ref().is_none_or(|e| !e.unavailable()))>
                <Tabs label="APM views" tabs=vec![("services", "Services".into()), ("map", "Service map".into()), ("slow", "Slow traces".into()), ("errors", "Errors".into())] active=tab />
                {move || service.get().map(|s| view! {
                    <div class="filter-bar">
                        <span class="muted">"Service"</span>
                        <span class="chip t-accent">{s.clone()}</span>
                        <button class="btn sm ghost" on:click=move |_| service.set(None)><Icon name="x" />"All services"</button>
                    </div>
                })}
                <div role="tabpanel" aria-labelledby=move || format!("tab-{}", tab.get())>
                    {move || match tab.get() {
                        "map" => view! { <ServiceMap service=service tab=tab /> }.into_any(),
                        "slow" => view! { <Slow service=service /> }.into_any(),
                        "errors" => view! { <Errors service=service /> }.into_any(),
                        _ => view! { <Services data=services service=service tab=tab /> }.into_any(),
                    }}
                </div>
            </Show>
        </Page>
    }
}

#[component]
fn Services(
    data: RwSignal<Load<Value>>,
    service: RwSignal<Option<String>>,
    tab: RwSignal<&'static str>,
) -> impl IntoView {
    let rows = Memo::new(move |_| data.with(|d| d.data.as_ref().map(rows_of).unwrap_or_default()));
    let known = Memo::new(move |_| {
        rows.with(|r| {
            r.first()
                .is_some_and(|x| x.get("service").is_some() || x.get("name").is_some())
        })
    });
    let names = Memo::new(move |_| {
        rows.with(|r| {
            r.iter()
                .map(|x| text(x, &["service", "name"]))
                .collect::<Vec<String>>()
        })
    });
    view! {
        {move || data.with(|d| d.err.clone()).map(|e| view! { <ErrorNote err=e /> })}
        {move || {
            if data.with(|d| d.busy && d.data.is_none()) {
                return view! { <Skeleton lines=6 /> }.into_any();
            }
            if rows.with(|r| r.is_empty()) {
                return view! { <Empty title="No services yet" text="Services appear when instances send traces." icon="activity" /> }.into_any();
            }
            if !known.get() {
                return view! { <JsonTable rows=rows.get() label="Services" /> }.into_any();
            }
            view! {
                <div class="table-wrap">
                    <table class="table" aria-label="Services">
                        <thead><tr>
                            <th scope="col">"Service"</th>
                            <th scope="col" class="r">"Requests"</th>
                            <th scope="col" class="r">"Errors"</th>
                            <th scope="col" class="r">"p50"</th>
                            <th scope="col" class="r">"p95"</th>
                            <th scope="col" class="r">"p99"</th>
                            <th scope="col">"Cells"</th>
                            <th scope="col"><span class="sr">"Open"</span></th>
                        </tr></thead>
                        <tbody>
                            <For each=move || names.get() key=|s| s.clone() let:name>
                                <ServiceRow name=name rows=rows service=service tab=tab />
                            </For>
                        </tbody>
                    </table>
                </div>
            }.into_any()
        }}
    }
}

#[component]
fn ServiceRow(
    name: String,
    rows: Memo<Vec<Value>>,
    service: RwSignal<Option<String>>,
    tab: RwSignal<&'static str>,
) -> impl IntoView {
    let n2 = name.clone();
    let row = Memo::new(move |_| {
        rows.with(|r| {
            r.iter()
                .find(|x| text(x, &["service", "name"]) == n2)
                .cloned()
                .unwrap_or(Value::Null)
        })
    });
    let f = move |keys: &'static [&'static str]| move || row.with(|r| num(r, keys).unwrap_or(0.0));
    let rps = f(&["requests_per_sec", "requests_per_s", "rps"]);
    let er = move || row.with(|r| num(r, &["error_rate"]).unwrap_or(0.0) * 100.0);
    let p50 = f(&["p50_ms", "p50"]);
    let p95 = f(&["p95_ms", "p95"]);
    let p99 = f(&["p99_ms", "p99"]);
    let n3 = name.clone();
    let n4 = name.clone();
    let selected = Memo::new(move |_| service.get().as_deref() == Some(n3.as_str()));
    view! {
        <tr class:selected=move || selected.get()>
            <td><span class="strong mono">{name.clone()}</span></td>
            <td class="r num">{move || fmt::rate(rps())}</td>
            <td class="r num"><span class=move || format!("rate t-{}", err_tone(er()))>{move || fmt::pct(er())}</span></td>
            <td class="r num">{move || fmt::ms(p50())}</td>
            <td class="r num">{move || fmt::ms(p95())}</td>
            <td class="r num">{move || fmt::ms(p99())}</td>
            <td class="muted small">{move || row.with(|r| r.get("cells").map(cell_text).unwrap_or_default())}</td>
            <td class="r nowrap">
                <button class="btn sm ghost" on:click=move |_| { service.set(Some(n4.clone())); tab.set("slow"); }>"Traces"</button>
            </td>
        </tr>
    }
}

#[derive(Clone, PartialEq)]
struct Node {
    id: String,
    x: f64,
    y: f64,
    rps: f64,
    err: f64,
}

#[derive(Clone, PartialEq)]
struct Edge {
    a: String,
    b: String,
    calls: f64,
    err: f64,
    p95: f64,
}

const MAP_WINDOW_S: f64 = 900.0;

fn layout(v: &Value) -> (Vec<Node>, Vec<Edge>, f64, f64) {
    let edges: Vec<Edge> = rows_of(v)
        .iter()
        .map(|e| {
            let calls = num(e, &["calls"]).unwrap_or(0.0);
            let errors = num(e, &["errors"]).unwrap_or(0.0);
            Edge {
                a: text(e, &["caller"]),
                b: text(e, &["callee"]),
                calls: calls / MAP_WINDOW_S,
                err: if calls > 0.0 {
                    errors / calls * 100.0
                } else {
                    0.0
                },
                p95: num(e, &["p95_ms"]).unwrap_or(0.0),
            }
        })
        .filter(|e| !e.a.is_empty() && !e.b.is_empty())
        .collect();
    let mut ids: Vec<String> = Vec::new();
    for e in &edges {
        for x in [&e.a, &e.b] {
            if !ids.contains(x) {
                ids.push(x.clone());
            }
        }
    }
    let mut depth: BTreeMap<String, usize> = ids.iter().map(|i| (i.clone(), 0)).collect();
    for _ in 0..ids.len() {
        let mut changed = false;
        for e in &edges {
            let d = depth[&e.a] + 1;
            if d > depth[&e.b] && d < ids.len() {
                depth.insert(e.b.clone(), d);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut cols: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for id in &ids {
        cols.entry(depth[id]).or_default().push(id.clone());
    }
    let ncol = cols.len().max(1) as f64;
    let nrow = cols.values().map(|c| c.len()).max().unwrap_or(1) as f64;
    let w = (ncol * 210.0).max(640.0);
    let h = (nrow * 72.0 + 24.0).max(200.0);
    let mut nodes = Vec::new();
    for (ci, (_, list)) in cols.iter().enumerate() {
        let n = list.len() as f64;
        for (ri, id) in list.iter().enumerate() {
            let incoming: Vec<&Edge> = edges.iter().filter(|e| &e.b == id).collect();
            let side: Vec<&Edge> = if incoming.is_empty() {
                edges.iter().filter(|e| &e.a == id).collect()
            } else {
                incoming
            };
            let rps: f64 = side.iter().map(|e| e.calls).sum();
            let bad: f64 = side.iter().map(|e| e.calls * e.err / 100.0).sum();
            nodes.push(Node {
                id: id.clone(),
                x: 20.0 + ci as f64 * (w - 190.0) / (ncol - 1.0).max(1.0),
                y: h / 2.0 + (ri as f64 - (n - 1.0) / 2.0) * 72.0 - 22.0,
                rps,
                err: if rps > 0.0 { bad / rps * 100.0 } else { 0.0 },
            });
        }
    }
    (nodes, edges, w, h)
}

#[component]
fn ServiceMap(service: RwSignal<Option<String>>, tab: RwSignal<&'static str>) -> impl IntoView {
    let data = fetch_on::<Value>(|| Some("/apm/map".into()), Every::Slow);
    let graph = Memo::new(move |_| data.with(|d| d.data.as_ref().map(layout)));
    view! {
        {move || data.with(|d| d.err.clone()).map(|e| view! { <ErrorNote err=e /> })}
        {move || {
            let Some((nodes, edges, w, h)) = graph.get() else {
                return data.with(|d| d.busy).then(|| view! { <Skeleton block=true /> }.into_any());
            };
            if nodes.is_empty() {
                return Some(view! { <Empty title="No calls between services yet" icon="activity" /> }.into_any());
            }
            let pos: BTreeMap<String, (f64, f64)> = nodes.iter().map(|n| (n.id.clone(), (n.x, n.y))).collect();
            let max_calls = edges.iter().map(|e| e.calls).fold(1.0, f64::max);
            let sel = service.get();
            let edge_list = edges.clone();
            Some(view! {
                <div class="svcmap-wrap">
                    <svg class="svcmap" viewBox=format!("0 0 {w} {h}") role="img" aria-label="Service map: which services call which. The table below lists the same calls.">
                        <defs>
                            <marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerUnits="userSpaceOnUse" markerWidth="9" markerHeight="9" orient="auto-start-reverse">
                                <path d="M 0 0 L 10 5 L 0 10 z" class="svc-arrow"></path>
                            </marker>
                        </defs>
                        {edges.into_iter().filter_map(|e| {
                            let (ax, ay) = *pos.get(&e.a)?;
                            let (bx, by) = *pos.get(&e.b)?;
                            let (x1, y1, x2, y2) = (ax + 170.0, ay + 22.0, bx - 4.0, by + 22.0);
                            let mx = (x1 + x2) / 2.0;
                            let width = 1.0 + (e.calls / max_calls).sqrt() * 5.0;
                            let hot = sel.as_ref().is_some_and(|s| *s == e.a || *s == e.b);
                            Some(view! {
                                <path
                                    class=format!("svc-edge t-{}{}", err_tone(e.err), if hot { " hot" } else { "" })
                                    d=format!("M{x1:.1},{y1:.1} C{mx:.1},{y1:.1} {mx:.1},{y2:.1} {x2:.1},{y2:.1}")
                                    stroke-width=format!("{width:.1}")
                                    marker-end="url(#arrow)"
                                >
                                    <title>{format!("{} → {}: {} calls, {} errors, p95 {}", e.a, e.b, fmt::rate(e.calls), fmt::pct(e.err), fmt::ms(e.p95))}</title>
                                </path>
                            })
                        }).collect_view()}
                        {nodes.into_iter().map(|n| {
                            let id = n.id.clone();
                            let on = sel.as_deref() == Some(n.id.as_str());
                            view! {
                                <g
                                    class=format!("svc-node t-{}{}", err_tone(n.err), if on { " on" } else { "" })
                                    transform=format!("translate({:.1},{:.1})", n.x, n.y)
                                    tabindex="0"
                                    role="button"
                                    aria-label=format!("{}: {} requests, {} errors. Show its traces", n.id, fmt::rate(n.rps), fmt::pct(n.err))
                                    on:click={let id = id.clone(); move |_| { service.set(Some(id.clone())); tab.set("slow"); }}
                                    on:keydown=move |e: leptos::ev::KeyboardEvent| if e.key() == "Enter" || e.key() == " " { e.prevent_default(); service.set(Some(id.clone())); tab.set("slow"); }
                                >
                                    <rect width="170" height="44" rx="8"></rect>
                                    <text x="12" y="19" class="svc-name">{n.id.clone()}</text>
                                    <text x="12" y="35" class="svc-sub">{format!("{} · {} err", fmt::rate(n.rps), fmt::pct(n.err))}</text>
                                </g>
                            }
                        }).collect_view()}
                    </svg>
                </div>
                <details class="details">
                    <summary>"Calls as a table"</summary>
                    <div class="table-wrap">
                        <table class="table compact" aria-label="Calls between services">
                            <thead><tr><th scope="col">"From"</th><th scope="col">"To"</th><th scope="col" class="r">"Calls"</th><th scope="col" class="r">"Errors"</th><th scope="col" class="r">"p95"</th></tr></thead>
                            <tbody>
                                {edge_list.into_iter().map(|e| view! {
                                    <tr><td class="mono">{e.a}</td><td class="mono">{e.b}</td><td class="r num">{fmt::rate(e.calls)}</td><td class="r num">{fmt::pct(e.err)}</td><td class="r num">{fmt::ms(e.p95)}</td></tr>
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                </details>
            }.into_any())
        }}
    }
}

#[component]
fn Slow(service: RwSignal<Option<String>>) -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<Value>(
        move || {
            Some(match service.get() {
                Some(s) => format!("/apm/slow?service={}", api::q(&s)),
                None => "/apm/slow".into(),
            })
        },
        Every::Slow,
    );
    let rows = Memo::new(move |_| data.with(|d| d.data.as_ref().map(rows_of).unwrap_or_default()));
    view! {
        {move || data.with(|d| d.err.clone()).map(|e| view! { <ErrorNote err=e /> })}
        {move || {
            if data.with(|d| d.busy && d.data.is_none()) {
                return view! { <Skeleton lines=5 /> }.into_any();
            }
            let list = rows.get();
            if list.is_empty() {
                return view! { <Empty title="No slow traces" text="Nothing above the slow threshold recently." icon="check" /> }.into_any();
            }
            let max = list.iter().filter_map(|r| num(r, &["duration_ms"])).fold(1.0, f64::max);
            view! {
                <ul class="trace-list">
                    {list.into_iter().map(|r| {
                        let id = text(&r, &["trace_id", "id"]);
                        let d = num(&r, &["duration_ms"]).unwrap_or(0.0);
                        let bad = text(&r, &["status"]) == "error";
                        let ts = when_ms(&r, &["start", "ts_ms"]).unwrap_or(0);
                        let place = [text(&r, &["service"]), text(&r, &["cell"])].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                        let id2 = id.clone();
                        view! {
                            <li>
                                <button class="trace-row" on:click=move |_| c.go(Route::Trace(id2.clone()))>
                                    <span class="trace-main">
                                        <span class="strong">{text(&r, &["name", "operation"])}</span>
                                        <span class="muted small mono">{place}</span>
                                    </span>
                                    <span class="trace-bar" aria-hidden="true"><span class:bad=bad style:width=format!("{:.0}%", d / max * 100.0)></span></span>
                                    <span class="num strong">{fmt::ms(d)}</span>
                                    <span class="trace-flag">{bad.then(|| view! { <span class="chip t-outage"><Icon name="danger" />"error"</span> })}</span>
                                    <span class="muted small trace-when">{move || fmt::ago(ts, c.clock.get())}</span>
                                </button>
                            </li>
                        }
                    }).collect_view()}
                </ul>
            }.into_any()
        }}
    }
}

#[component]
fn Errors(service: RwSignal<Option<String>>) -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<Value>(
        move || {
            Some(match service.get() {
                Some(s) => format!("/apm/errors?service={}", api::q(&s)),
                None => "/apm/errors".into(),
            })
        },
        Every::Slow,
    );
    let rows = Memo::new(move |_| data.with(|d| d.data.as_ref().map(rows_of).unwrap_or_default()));
    view! {
        {move || data.with(|d| d.err.clone()).map(|e| view! { <ErrorNote err=e /> })}
        {move || {
            if data.with(|d| d.busy && d.data.is_none()) {
                return view! { <Skeleton lines=5 /> }.into_any();
            }
            let list = rows.get();
            if list.is_empty() {
                return view! { <Empty title="No errors" text="No failed requests recently." icon="check" /> }.into_any();
            }
            view! {
                <ul class="rows err-rows">
                    {list.into_iter().map(|r| {
                        let tid = text(&r, &["sample_trace_id", "trace_id"]);
                        let ts = when_ms(&r, &["last_seen", "ts_ms"]).unwrap_or(0);
                        let count = num(&r, &["occurrences", "count"]).unwrap_or(1.0);
                        let op = text(&r, &["operation"]);
                        let msg = text(&r, &["message", "error"]);
                        let headline = if msg.is_empty() { op.clone() } else if op.is_empty() { msg.clone() } else { format!("{op}: {msg}") };
                        let place = [text(&r, &["service"]), text(&r, &["cell"])].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                        view! {
                            <li class="row">
                                <Icon name="danger" class="t-outage" />
                                <div class="grow">
                                    <p class="mono">{headline}</p>
                                    <p class="muted small">{format!("{place} · ")}{move || fmt::ago(ts, c.clock.get())}{(count > 1.0).then(|| format!(" · {count:.0} times"))}</p>
                                </div>
                                {(!tid.is_empty()).then(|| { let t = tid.clone(); view! { <button class="btn sm ghost" on:click=move |_| c.go(Route::Trace(t.clone()))>"Trace"</button> } })}
                            </li>
                        }
                    }).collect_view()}
                </ul>
            }.into_any()
        }}
    }
}

#[derive(Clone, PartialEq)]
struct Span {
    id: String,
    parent: String,
    service: String,
    name: String,
    start: f64,
    dur: f64,
    error: bool,
    cell: String,
    server: String,
    depth: usize,
    raw: Value,
}

fn trace_of(v: &Value) -> &Value {
    v.get("trace").unwrap_or(v)
}

fn spans(v: &Value) -> (Vec<Span>, f64) {
    let v = trace_of(v);
    let list = v
        .get("spans")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out: Vec<Span> = list
        .iter()
        .map(|s| Span {
            id: text(s, &["span_id", "id"]),
            parent: text(s, &["parent_span_id", "parent_id", "parent"]),
            service: text(s, &["service", "service_name"]),
            name: text(s, &["name", "operation"]),
            start: num(s, &["start_ms", "offset_ms", "start"]).unwrap_or(0.0),
            dur: num(s, &["duration_ms", "duration"]).unwrap_or(0.0),
            error: matches!(text(s, &["status"]).as_str(), "error" | "ERROR" | "fail"),
            cell: text(s, &["cell"]),
            server: text(s, &["server", "host"]),
            depth: 0,
            raw: s.clone(),
        })
        .collect();
    let t0 = out.iter().map(|s| s.start).fold(f64::INFINITY, f64::min);
    let t0 = if t0.is_finite() { t0 } else { 0.0 };
    for s in out.iter_mut() {
        s.start -= t0;
    }
    let ids: BTreeSet<String> = out.iter().map(|s| s.id.clone()).collect();
    let mut ordered = Vec::new();
    fn walk(
        parent: &str,
        all: &[Span],
        depth: usize,
        out: &mut Vec<Span>,
        seen: &mut BTreeSet<String>,
    ) {
        let mut kids: Vec<&Span> = all
            .iter()
            .filter(|s| s.parent == parent && !seen.contains(&s.id))
            .collect();
        kids.sort_by(|a, b| a.start.total_cmp(&b.start));
        for k in kids {
            seen.insert(k.id.clone());
            let mut k2 = k.clone();
            k2.depth = depth;
            out.push(k2);
            walk(&k.id, all, depth + 1, out, seen);
        }
    }
    let mut seen = BTreeSet::new();
    let roots: Vec<Span> = out
        .iter()
        .filter(|s| s.parent.is_empty() || !ids.contains(&s.parent))
        .cloned()
        .collect();
    let mut roots = roots;
    roots.sort_by(|a, b| a.start.total_cmp(&b.start));
    for r in roots {
        if seen.insert(r.id.clone()) {
            ordered.push(r.clone());
            walk(&r.id, &out, 1, &mut ordered, &mut seen);
        }
    }
    let total = ordered
        .iter()
        .map(|s| s.start + s.dur)
        .fold(num(v, &["duration_ms"]).unwrap_or(0.0), f64::max)
        .max(0.001);
    (ordered, total)
}

#[component]
pub fn TracePage(id: String) -> impl IntoView {
    let c = ctx();
    let idp = id.clone();
    let data = fetch_on::<Value>(
        move || Some(format!("/apm/traces/{}", api::q(&idp))),
        Every::Once,
    );
    let parsed = Memo::new(move |_| data.with(|d| d.data.as_ref().map(spans)));
    let open: RwSignal<Option<String>> = RwSignal::new(None);
    let short = id.chars().take(12).collect::<String>();
    let idl = id.clone();
    view! {
        <Page
            title=format!("Trace {short}…")
            sub="Each bar is one step of the request, placed on the time it took."
            actions=ViewFn::from(move || {
                let t = idl.clone();
                view! {
                    <button class="btn sm ghost" on:click=move |_| c.go(Route::Apm)><Icon name="activity" />"All services"</button>
                    <button class="btn sm ghost" on:click=move |_| { crate::ui::logs::preset(None, Some(t.clone())); c.go(Route::Logs); }><Icon name="logs" />"Logs of this trace"</button>
                }
            })
        >
            {move || data.with(|d| d.err.clone()).map(|e| view! { <ErrorNote err=e what="Traces are not configured on this panel." /> })}
            {move || {
                let Some((list, total)) = parsed.get() else {
                    return data.with(|d| d.busy).then(|| view! { <Skeleton lines=8 /> }.into_any());
                };
                let head = data.with(|d| d.data.as_ref().map(|v| trace_of(v).clone())).unwrap_or(Value::Null);
                if list.is_empty() {
                    return Some(view! { <Empty title="Trace not found" text="It may be older than the traces kept, or not written yet." icon="activity" /> }.into_any());
                }
                let root_name = list.first().map(|s| s.name.clone()).unwrap_or_default();
                let errors = list.iter().filter(|s| s.error).count();
                let services: BTreeSet<String> = list.iter().map(|s| s.service.clone()).collect();
                let ticks: Vec<f64> = (0..=4).map(|i| total * i as f64 / 4.0).collect();
                Some(view! {
                    <div class="trace-head">
                        <div><span class="muted small">"Request"</span><p class="strong">{root_name}</p></div>
                        <div><span class="muted small">"Took"</span><p class="strong num">{fmt::ms(total)}</p></div>
                        <div><span class="muted small">"Spans"</span><p class="num">{list.len()}</p></div>
                        <div><span class="muted small">"Services"</span><p class="num">{services.len()}</p></div>
                        <div><span class="muted small">"Errors"</span><p class={if errors > 0 { "num bad-text" } else { "num" }}>{errors}</p></div>
                        <div><span class="muted small">"Trace id"</span><p class="mono small">{text(&head, &["trace_id"])}</p></div>
                    </div>
                    <div class="waterfall" role="list" aria-label="Spans">
                        <div class="wf-axis" aria-hidden="true">
                            <span class="wf-label"></span>
                            <span class="wf-track">{ticks.into_iter().enumerate().map(|(i, t)| view! { <span class="wf-tick" style:left=format!("{}%", i * 25)>{fmt::ms(t)}</span> }).collect_view()}</span>
                        </div>
                        {list.into_iter().map(|s| {
                            let left = s.start / total * 100.0;
                            let width = (s.dur / total * 100.0).max(0.4);
                            let sid = s.id.clone();
                            let sid2 = s.id.clone();
                            let raw = s.raw.clone();
                            let svc_hue = s.service.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) % 6;
                            view! {
                                <div class="wf-row" role="listitem">
                                    <button class="wf-btn" class:bad=s.error aria-expanded=move || (open.get().as_deref() == Some(sid2.as_str())).to_string() on:click=move |_| open.update(|o| *o = if o.as_deref() == Some(sid.as_str()) { None } else { Some(sid.clone()) })>
                                        <span class="wf-label" style:padding-left=format!("{}px", 8 + s.depth * 14)>
                                            {s.error.then(|| view! { <Icon name="danger" class="t-outage" /> })}
                                            <span class="mono strong">{s.service.clone()}</span>
                                            <span class="muted ellipsis">{s.name.clone()}</span>
                                        </span>
                                        <span class="wf-track">
                                            <span class=format!("wf-bar h{svc_hue}") class:bad=s.error style:left=format!("{left:.2}%") style:width=format!("{width:.2}%")></span>
                                            <span class="wf-dur num" style:left=format!("{:.2}%", (left + width).min(100.0))>{fmt::ms(s.dur)}</span>
                                        </span>
                                    </button>
                                    {
                                        let sid3 = s.id.clone();
                                        let place = format!("{} · {}", s.cell, s.server);
                                        let at = fmt::ms(s.start);
                                        let span_id = s.id.clone();
                                        let raw_text = serde_json::to_string_pretty(&raw).unwrap_or_default();
                                        move || (open.get().as_deref() == Some(sid3.as_str())).then(|| {
                                            let (place, at, span_id, raw_text) = (place.clone(), at.clone(), span_id.clone(), raw_text.clone());
                                            view! {
                                                <div class="wf-detail">
                                                    <dl class="kvs">
                                                        <Kv k="Where">{place}</Kv>
                                                        <Kv k="Starts at">{at}</Kv>
                                                        <Kv k="Span">{span_id}</Kv>
                                                    </dl>
                                                    <details class="details"><summary>"Raw"</summary><pre class="raw">{raw_text}</pre></details>
                                                </div>
                                            }
                                        })
                                    }
                                </div>
                            }
                        }).collect_view()}
                    </div>
                }.into_any())
            }}
        </Page>
    }
}
