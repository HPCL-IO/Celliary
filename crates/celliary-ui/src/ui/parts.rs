use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::kit::*;
use leptos::prelude::*;
use serde_json::Value;
use std::collections::BTreeMap;

pub fn server_tone(state: &str) -> &'static str {
    match state {
        "active" => "healthy",
        "dead" | "removed" => "outage",
        "unknown" => "unknown",
        _ => "danger",
    }
}

#[component]
pub fn StateBadge(#[prop(into)] state: Signal<String>) -> impl IntoView {
    view! {
        <span class=move || format!("badge s-{}", server_tone(&state.get()))>
            {move || view! { <Icon name=status_icon(server_tone(&state.get())) /> }}
            <span>{move || fmt::title(&fmt::words(&state.get()))}</span>
        </span>
    }
}

#[component]
pub fn Mini(#[prop(into)] label: String, #[prop(into)] value: Signal<f64>) -> impl IntoView {
    let l2 = label.clone();
    view! {
        <span class=move || format!("mini t-{}", level_tone(value.get())) title=move || format!("{} {:.0}%", l2, value.get())>
            <span class="mini-label" aria-hidden="true">{label.chars().next().map(|c| c.to_string()).unwrap_or_default()}</span>
            <span class="mini-bar" aria-hidden="true"><span style:width=move || format!("{:.0}%", value.get().clamp(0.0, 100.0))></span></span>
            <span class="sr">{move || format!("{} {:.0} percent", label, value.get())}</span>
        </span>
    }
}

#[component]
pub fn Spark(
    #[prop(into)] points: Signal<Vec<(f64, f64)>>,
    #[prop(into)] label: String,
    #[prop(optional)] max: Option<f64>,
) -> impl IntoView {
    let path = move || {
        let p = points.get();
        if p.len() < 2 {
            return (String::new(), String::new());
        }
        let (t0, t1) = (p[0].0, p[p.len() - 1].0);
        let top = max.unwrap_or_else(|| p.iter().map(|x| x.1).fold(1.0, f64::max) * 1.15);
        let w = 120.0;
        let h = 32.0;
        let xy = |(t, v): (f64, f64)| {
            let x = if t1 > t0 {
                (t - t0) / (t1 - t0) * w
            } else {
                0.0
            };
            let y = h - (v / top).clamp(0.0, 1.0) * (h - 2.0) - 1.0;
            (x, y)
        };
        let mut line = String::new();
        for (i, pt) in p.iter().enumerate() {
            let (x, y) = xy(*pt);
            line.push_str(&format!(
                "{}{:.1},{:.1}",
                if i == 0 { "M" } else { " L" },
                x,
                y
            ));
        }
        let area = format!("{line} L{w:.1},{h:.1} L0,{h:.1} Z");
        (line, area)
    };
    view! {
        <svg class="spark" viewBox="0 0 120 32" preserveAspectRatio="none" role="img" aria-label=label>
            <path class="spark-area" d=move || path().1></path>
            <path class="spark-line" d=move || path().0></path>
        </svg>
    }
}

pub fn points_of(v: &Value) -> Vec<(f64, f64)> {
    let arr = v
        .get("points")
        .or_else(|| v.get("series"))
        .or_else(|| v.get("rows"))
        .and_then(Value::as_array)
        .or_else(|| v.as_array());
    arr.map(|a| {
        a.iter()
            .filter_map(|p| match p {
                Value::Array(x) if x.len() >= 2 => Some((x[0].as_f64()?, x[1].as_f64()?)),
                Value::Object(_) => {
                    let t = when_ms(p, &["ts_ms", "ts", "bucket", "t", "time"])? as f64;
                    let v = num(p, &["value", "v", "y"])?;
                    Some((t, v))
                }
                _ => None,
            })
            .collect()
    })
    .unwrap_or_default()
}

pub fn rows_of(v: &Value) -> Vec<Value> {
    if let Some(a) = v.as_array() {
        return a.clone();
    }
    for k in [
        "rows", "items", "data", "result", "results", "services", "traces", "errors", "logs",
    ] {
        if let Some(a) = v.get(k).and_then(Value::as_array) {
            return a.clone();
        }
    }
    Vec::new()
}

pub fn num(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| match v.get(*k) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    })
}

pub fn when_ms(v: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| match v.get(*k) {
        Some(Value::Number(n)) => n.as_f64().filter(|x| *x > 0.0).map(|x| x as u64),
        Some(Value::String(s)) => {
            let ms = js_sys::Date::parse(s);
            (ms.is_finite() && ms > 0.0).then_some(ms as u64)
        }
        _ => None,
    })
}

pub fn text(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| match v.get(*k) {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            Some(Value::Bool(b)) => Some(b.to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn cell_text(v: &Value) -> String {
    match v {
        Value::Null => "—".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(0.0);
            if f.fract() == 0.0 && f.abs() < 1e15 {
                fmt::group(f.abs() as u64).to_string()
            } else {
                format!("{f:.2}")
            }
        }
        Value::Bool(b) => {
            if *b {
                "yes".into()
            } else {
                "no".into()
            }
        }
        Value::Array(a) => a.iter().map(cell_text).collect::<Vec<_>>().join(", "),
        Value::Object(_) => v.to_string(),
    }
}

#[component]
pub fn JsonTable(rows: Vec<Value>, #[prop(optional, into)] label: String) -> impl IntoView {
    let mut cols: Vec<String> = Vec::new();
    for r in rows.iter().take(20) {
        if let Some(o) = r.as_object() {
            for k in o.keys() {
                if !cols.contains(k) && cols.len() < 9 {
                    cols.push(k.clone());
                }
            }
        }
    }
    if rows.is_empty() {
        return view! { <p class="muted">"No rows."</p> }.into_any();
    }
    if cols.is_empty() {
        return view! { <pre class="raw">{serde_json::to_string_pretty(&rows).unwrap_or_default()}</pre> }.into_any();
    }
    let head = cols.clone();
    view! {
        <div class="table-wrap">
            <table class="table" aria-label=label>
                <thead><tr>{head.into_iter().map(|c| view! { <th scope="col">{fmt::words(&c)}</th> }).collect_view()}</tr></thead>
                <tbody>
                    {rows.into_iter().map(|r| {
                        let cols = cols.clone();
                        view! { <tr>{cols.into_iter().map(|c| view! { <td>{cell_text(r.get(&c).unwrap_or(&Value::Null))}</td> }).collect_view()}</tr> }
                    }).collect_view()}
                </tbody>
            </table>
        </div>
    }
    .into_any()
}

pub fn sum_money(list: impl Iterator<Item = Money>) -> Vec<Money> {
    let mut by: BTreeMap<String, i64> = BTreeMap::new();
    for m in list {
        *by.entry(m.currency).or_default() += m.cents;
    }
    by.into_iter()
        .map(|(currency, cents)| Money { cents, currency })
        .collect()
}

pub fn target_label(t: &PortTarget) -> String {
    match t.kind.as_str() {
        "server" => format!("server {}", t.server.clone().unwrap_or_default()),
        "cell" => format!("cell {}", t.cell.clone().unwrap_or_default()),
        "role" => format!(
            "{} servers{}",
            t.role.clone().unwrap_or_default(),
            t.cell
                .as_ref()
                .map(|c| format!(" in {c}"))
                .unwrap_or_default()
        ),
        k => k.to_string(),
    }
}

#[component]
pub fn PortList(
    ports: Signal<Vec<PortRule>>,
    #[prop(optional)] show_target: bool,
) -> impl IntoView {
    let c = ctx();
    view! {
        {move || {
            let list = ports.get();
            if list.is_empty() {
                return view! { <p class="muted small">"No extra ports open. Entry servers serve 80 and 443."</p> }.into_any();
            }
            view! {
                <ul class="rows">
                    {list.into_iter().map(|p| {
                        let p2 = p.clone();
                        let until = p.until_ms;
                        view! {
                            <li class="row">
                                <Icon name="port" />
                                <span class="mono strong">{format!("{}/{}", p.port, p.proto)}</span>
                                {show_target.then(|| view! { <span class="muted">{target_label(&p.target)}</span> })}
                                <span class="muted ellipsis">{p.note.clone()}</span>
                                <span class="grow"></span>
                                <span class="muted small">{move || match until {
                                    Some(u) => format!("closes {}", fmt::ago(u, c.clock.get())),
                                    None => "open until closed".to_string(),
                                }}</span>
                                <button class="btn sm ghost" on:click=move |_| c.open(crate::ui::acts::close_port(&p2))>"Close"</button>
                            </li>
                        }
                    }).collect_view()}
                </ul>
            }.into_any()
        }}
    }
}

pub fn close_drawer() {
    ctx().go(Route::Map);
}

#[component]
pub fn DrawerHead(
    #[prop(into)] title: Signal<String>,
    #[prop(into)] sub: Signal<String>,
    #[prop(into)] icon: Signal<String>,
    #[prop(into)] tone: Signal<String>,
) -> impl IntoView {
    focus_id("drawer-title");
    view! {
        <header class="drawer-head">
            <span class=move || format!("drawer-mark s-{}", tone.get())>{move || view! { <Icon name=icon.get() /> }}</span>
            <div class="drawer-titles">
                <h2 id="drawer-title" tabindex="-1">{move || title.get()}</h2>
                <p class="muted small">{move || sub.get()}</p>
            </div>
            <span class="grow"></span>
            <button class="icon-btn" aria-label="Close (Esc)" title="Close (Esc)" on:click=move |_| close_drawer()>
                <Icon name="x" />
            </button>
        </header>
    }
}

pub fn routed_tab(route: Route, default: &'static str) -> RwSignal<&'static str> {
    let c = ctx();
    let first = c.tab_hint.with_untracked(|h| match h {
        Some((r, t)) if *r == route => Some(*t),
        _ => None,
    });
    let tab = RwSignal::new(first.unwrap_or(default));
    if first.is_some() {
        c.tab_hint.set(None);
    }
    Effect::new(move |_| {
        let hit = c.tab_hint.with(|h| match h {
            Some((r, t)) if *r == route => Some(*t),
            _ => None,
        });
        if let Some(t) = hit {
            tab.set(t);
            c.tab_hint.set(None);
        }
    });
    tab
}

#[component]
pub fn Tabs(
    #[prop(into)] label: String,
    tabs: Vec<(&'static str, String)>,
    active: RwSignal<&'static str>,
) -> impl IntoView {
    let keys: Vec<&'static str> = tabs.iter().map(|t| t.0).collect();
    let keys2 = keys.clone();
    let on_key = move |e: leptos::ev::KeyboardEvent| {
        let i = keys2
            .iter()
            .position(|k| *k == active.get_untracked())
            .unwrap_or(0);
        let n = keys2.len();
        let next = match e.key().as_str() {
            "ArrowRight" => (i + 1) % n,
            "ArrowLeft" => (i + n - 1) % n,
            "Home" => 0,
            "End" => n - 1,
            _ => return,
        };
        e.prevent_default();
        active.set(keys2[next]);
        let id = format!("tab-{}", keys2[next]);
        request_animation_frame(move || {
            use wasm_bindgen::JsCast;
            if let Some(el) = document()
                .get_element_by_id(&id)
                .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
            {
                let _ = el.focus();
            }
        });
    };
    view! {
        <div class="tabs" role="tablist" aria-label=label on:keydown=on_key>
            {tabs.into_iter().map(|(k, l)| view! {
                <button
                    id=format!("tab-{k}")
                    role="tab"
                    class="tab-btn"
                    class:active=move || active.get() == k
                    aria-selected=move || (active.get() == k).to_string()
                    tabindex=move || if active.get() == k { "0" } else { "-1" }
                    on:click=move |_| active.set(k)
                >
                    {l}
                </button>
            }).collect_view()}
        </div>
    }
}

#[component]
pub fn Picker(
    #[prop(into)] id: String,
    #[prop(into)] label: String,
    value: RwSignal<String>,
    #[prop(into)] opts: Signal<Vec<(String, String)>>,
) -> impl IntoView {
    view! {
        <div class="field inline">
            <label for=id.clone()>{label}</label>
            <select id=id prop:value=move || value.get() on:change=move |e| value.set(event_target_value(&e))>
                {move || opts.get().into_iter().map(|(v, l)| view! { <option value=v.clone() selected=value.get_untracked() == v>{l}</option> }).collect_view()}
            </select>
        </div>
    }
}

#[component]
pub fn Kpi(
    #[prop(into)] label: String,
    #[prop(into)] value: Signal<String>,
    #[prop(optional, into)] sub: Option<Signal<String>>,
    #[prop(optional, into)] tone: Option<Signal<String>>,
    #[prop(optional, into)] icon: String,
) -> impl IntoView {
    view! {
        <div class=move || format!("kpi{}", tone.map(|t| t.get()).filter(|t| !t.is_empty()).map(|t| format!(" kpi-{t}")).unwrap_or_default())>
            <span class="kpi-label">
                {(!icon.is_empty()).then(|| view! { <Icon name=icon.clone() /> })}
                {label}
            </span>
            <span class="kpi-value num">{move || value.get()}</span>
            {move || sub.map(|s| view! { <span class="kpi-sub muted small">{s.get()}</span> })}
        </div>
    }
}

pub fn loaded<T: Clone + 'static>(
    l: &Load<T>,
    what: &str,
    f: impl FnOnce(T) -> AnyView,
) -> AnyView {
    match (&l.data, &l.err) {
        (Some(d), _) => f(d.clone()),
        (None, Some(e)) => view! { <ErrorNote err=e.clone() what=what.to_string() /> }.into_any(),
        (None, None) => view! { <Skeleton lines=4 /> }.into_any(),
    }
}

pub fn health_dot(ok: bool, label: &str) -> impl IntoView + use<> {
    let text = label.to_string();
    let tip = text.clone();
    view! {
        <span class=if ok { "hdot ok" } else { "hdot bad" } title=tip>
            <span class="sr">{text}</span>
        </span>
    }
}

pub fn yes_no(ok: bool, yes: &'static str, no: &'static str) -> impl IntoView + use<> {
    view! {
        <span class=if ok { "chip t-good" } else { "chip t-danger" }>
            <Icon name=if ok { "check" } else { "x" } />
            {if ok { yes } else { no }}
        </span>
    }
}

pub fn cell_opts(c: Ctx, all: &'static str) -> Vec<(String, String)> {
    let mut v = vec![(String::new(), all.to_string())];
    c.overview.with(|o| {
        if let Some(o) = o {
            v.extend(o.cells.iter().map(|x| (x.id.clone(), x.name.clone())));
        }
    });
    v
}

pub fn cell_choices(c: Ctx) -> Vec<(String, String)> {
    c.overview.with_untracked(|o| {
        o.as_ref()
            .map(|o| {
                o.cells
                    .iter()
                    .map(|x| (x.id.clone(), format!("{} ({})", x.name, x.id)))
                    .collect()
            })
            .unwrap_or_default()
    })
}

pub fn server_cell(c: Ctx, server: &str) -> String {
    c.state.with_untracked(|s| {
        s.as_ref()
            .and_then(|s| s.servers.get(server).map(|x| x.cell.clone()))
            .unwrap_or_default()
    })
}

#[component]
pub fn ServerLink(#[prop(into)] id: String) -> impl IntoView {
    let c = ctx();
    let id2 = id.clone();
    view! { <button class="link mono" on:click=move |_| c.go(Route::Server(id2.clone()))>{id}</button> }
}

#[component]
pub fn CellLink(#[prop(into)] id: String) -> impl IntoView {
    let c = ctx();
    let id2 = id.clone();
    view! { <button class="link" on:click=move |_| c.go(Route::Cell(id2.clone()))>{id}</button> }
}
