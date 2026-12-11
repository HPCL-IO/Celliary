use crate::api;
use crate::fmt;
use crate::store::*;
use crate::ui::kit::*;
use crate::ui::parts::*;
use crate::ui::shell::Page;
use leptos::prelude::*;
use serde_json::Value;
use std::cell::RefCell;

thread_local! {
    static PRESET: RefCell<Option<(Option<String>, Option<String>)>> = const { RefCell::new(None) };
}

pub fn preset(server: Option<String>, query: Option<String>) {
    PRESET.with(|p| *p.borrow_mut() = Some((server, query)));
}

fn sev_tone(s: &str) -> &'static str {
    match s {
        "error" | "fatal" | "critical" => "outage",
        "warn" | "warning" => "danger",
        _ => "info",
    }
}

#[component]
pub fn LogsPage() -> impl IntoView {
    let c = ctx();
    let (pre_server, pre_q) = PRESET
        .with(|p| p.borrow_mut().take())
        .unwrap_or((None, None));
    let query = RwSignal::new(pre_q.unwrap_or_default());
    let typed = RwSignal::new(query.get_untracked());
    let server = RwSignal::new(pre_server.unwrap_or_default());
    let cell = RwSignal::new(String::new());
    let level = RwSignal::new(String::new());
    let severity = RwSignal::new(String::new());
    let window = RwSignal::new("1h".to_string());
    let tail = RwSignal::new(true);
    let path = move || {
        let mut p = format!("/logs?limit=300&since={}", api::q(&window.get()));
        for (k, v) in [
            ("q", query.get()),
            ("cell", cell.get()),
            ("server", server.get()),
            ("level", level.get()),
            ("severity", severity.get()),
        ] {
            if !v.is_empty() {
                p.push_str(&format!("&{k}={}", api::q(&v)));
            }
        }
        Some(p)
    };
    let cur_path = Memo::new(move |_| path().unwrap_or_default());
    let data = fetch_on::<Value>(move || Some(cur_path.get()), Every::Pulse);
    let frozen: RwSignal<Option<(String, Vec<Value>)>> = RwSignal::new(None);
    Effect::new(move |_| {
        let paused = !tail.get();
        let p = cur_path.get();
        let have = data.with(|d| d.data.is_some() && !d.busy);
        if !paused {
            if frozen.with_untracked(|f| f.is_some()) {
                frozen.set(None);
            }
            return;
        }
        let stale = frozen.with_untracked(|f| f.as_ref().is_none_or(|(fp, _)| *fp != p));
        if stale && have {
            frozen.set(Some((
                p,
                data.with_untracked(|d| d.data.as_ref().map(rows_of).unwrap_or_default()),
            )));
        }
    });
    let rows = Memo::new(move |_| match frozen.get() {
        Some((_, r)) => r,
        None => data.with(|d| d.data.as_ref().map(rows_of).unwrap_or_default()),
    });
    let cells = Memo::new(move |_| {
        c.overview.with(|o| {
            o.as_ref()
                .map(|o| o.cells.iter().map(|x| x.id.clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let levels = Memo::new(move |_| {
        c.state.with(|s| {
            s.as_ref()
                .map(|s| s.levels.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let debounce: StoredValue<Option<leptos::prelude::TimeoutHandle>> = StoredValue::new(None);
    let on_type = move |v: String| {
        typed.set(v.clone());
        if let Some(h) = debounce.get_value() {
            h.clear();
        }
        let h =
            set_timeout_with_handle(move || query.set(v), std::time::Duration::from_millis(300))
                .ok();
        debounce.set_value(h);
    };
    let select = |id: &'static str,
                  label: &'static str,
                  sig: RwSignal<String>,
                  opts: Signal<Vec<(String, String)>>| {
        view! {
            <div class="field inline">
                <label for=id>{label}</label>
                <select id=id prop:value=move || sig.get() on:change=move |e| sig.set(event_target_value(&e))>
                    {move || opts.get().into_iter().map(|(v, l)| view! { <option value=v.clone() selected=sig.get_untracked() == v>{l}</option> }).collect_view()}
                </select>
            </div>
        }
    };
    let with_all = |all: &'static str, list: Vec<String>| {
        std::iter::once((String::new(), all.to_string()))
            .chain(list.into_iter().map(|x| (x.clone(), x)))
            .collect::<Vec<_>>()
    };
    view! {
        <Page title="Logs" sub="Search across every server. Newest first.">
            <div class="filters" role="search">
                <div class="field inline grow-field">
                    <label for="log-q" class="sr">"Search logs"</label>
                    <span class="input-icon"><Icon name="search" /></span>
                    <input id="log-q" type="search" placeholder="Text or trace id" autocomplete="off" spellcheck="false" prop:value=move || typed.get() on:input=move |e| on_type(event_target_value(&e)) />
                </div>
                {select("log-cell", "Cell", cell, Signal::derive(move || with_all("All cells", cells.get())))}
                {select("log-level", "Level", level, Signal::derive(move || with_all("All levels", levels.get())))}
                {select("log-sev", "At least", severity, Signal::derive(|| vec![(String::new(), "Any".into()), ("warn".into(), "Warning".into()), ("error".into(), "Error".into())]))}
                {select("log-win", "Window", window, Signal::derive(|| vec![("15m".into(), "15 min".into()), ("1h".into(), "1 hour".into()), ("6h".into(), "6 hours".into()), ("24h".into(), "24 hours".into())]))}
                <button class="btn sm" class:on=move || tail.get() aria-pressed=move || tail.get().to_string() on:click=move |_| tail.update(|t| *t = !*t)>
                    {move || if tail.get() { view! { <Icon name="pause" />"Pause" }.into_any() } else { view! { <Icon name="play" />"Follow" }.into_any() }}
                </button>
            </div>
            {move || (!server.get().is_empty()).then(|| view! {
                <div class="filter-bar">
                    <span class="muted">"Server"</span>
                    <span class="chip t-accent mono">{server.get()}</span>
                    <button class="btn sm ghost" on:click=move |_| server.set(String::new())><Icon name="x" />"All servers"</button>
                </div>
            })}
            {move || data.with(|d| d.err.clone()).map(|e| view! { <ErrorNote err=e what="Connect the observability store to search logs." /> })}
            {move || {
                if data.with(|d| d.busy && d.data.is_none()) {
                    return view! { <Skeleton lines=10 /> }.into_any();
                }
                if data.with(|d| d.err.is_some() && d.data.is_none()) {
                    return ().into_any();
                }
                let list = rows.get();
                if list.is_empty() {
                    return view! { <Empty title="No lines match" text="Widen the window or clear a filter." icon="logs" /> }.into_any();
                }
                view! {
                    <p class="muted small" role="status">{format!("{} lines", list.len())}{move || if tail.get() { " · following" } else { " · paused" }}</p>
                    <ol class="loglines">
                        {list.into_iter().map(|r| {
                            let sev = text(&r, &["severity", "level_name"]);
                            let ts = when_ms(&r, &["ts_ms", "ts"]).unwrap_or(0);
                            let tid = text(&r, &["trace_id"]);
                            let srv = text(&r, &["server", "host"]);
                            let srv2 = srv.clone();
                            view! {
                                <li class=format!("logline s-{}", sev_tone(&sev))>
                                    <span class="log-ts mono" title=fmt::stamp(ts, c.clock.get_untracked())>{fmt::clock_s(ts)}</span>
                                    <span class=format!("log-sev s-{}", sev_tone(&sev))>{sev.clone()}</span>
                                    <button class="link mono log-where" title="Only this server" on:click=move |_| server.set(srv2.clone())>{srv}</button>
                                    <span class="log-app mono muted">{[text(&r, &["app"]), text(&r, &["component"])].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("/")}</span>
                                    <span class="log-msg mono">{text(&r, &["message", "msg", "line"])}</span>
                                    {(!tid.is_empty()).then(|| { let t = tid.clone(); view! { <button class="link small log-trace" on:click=move |_| c.go(Route::Trace(t.clone()))>"trace"</button> } })}
                                </li>
                            }
                        }).collect_view()}
                    </ol>
                }.into_any()
            }}
        </Page>
    }
}
