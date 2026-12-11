use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::kit::*;
use crate::ui::parts::loaded;
use crate::ui::shell::Page;
use leptos::prelude::*;

const RELEASE_KINDS: &[&str] = &[
    "release_start",
    "release_progress",
    "app_deploy",
    "app_remove",
    "level_remove",
];

pub fn state_text(s: &ReleaseState) -> String {
    match s.state.as_str() {
        "planned" => "Planned".into(),
        "canary" => format!("Canary on {}", s.server.clone().unwrap_or_default()),
        "cell" => format!(
            "{}: {} of {} servers",
            s.cell.clone().unwrap_or_default(),
            s.done.unwrap_or(0),
            s.total.unwrap_or(0)
        ),
        "wave" => format!("Wave {} of {}", s.wave.unwrap_or(0), s.of.unwrap_or(0)),
        "done" => "Done".into(),
        "rolled_back" => "Rolled back".into(),
        o => fmt::title(&fmt::words(o)),
    }
}

pub fn state_tone(s: &str) -> &'static str {
    match s {
        "done" => "good",
        "rolled_back" => "outage",
        _ => "accent",
    }
}

fn rank(s: &str) -> u8 {
    match s {
        "planned" => 0,
        "canary" => 1,
        "cell" => 2,
        "wave" => 3,
        "done" => 4,
        _ => 5,
    }
}

#[derive(Clone, PartialEq)]
pub struct StageRow {
    name: &'static str,
    detail: String,
    st: &'static str,
    at: Option<u64>,
    prog: Option<(u32, u32, &'static str)>,
}

pub fn stage_rows(cur: &ReleaseState, h: &[(u64, ReleaseState)], started: u64) -> Vec<StageRow> {
    let now_rank = rank(&cur.state);
    let failed = cur.state == "rolled_back";
    let last_ok = if failed {
        h.iter()
            .filter(|s| s.1.state != "rolled_back")
            .map(|s| rank(&s.1.state))
            .max()
            .unwrap_or(0)
    } else {
        now_rank
    };
    let latest = |k: &str| {
        h.iter()
            .rev()
            .find(|s| s.1.state == k)
            .map(|s| s.1.clone())
            .or((cur.state == k).then(|| cur.clone()))
    };
    let canary = latest("canary").and_then(|s| s.server);
    let cell_step = latest("cell");
    let wave_step = latest("wave");
    let when = |k: &str| h.iter().find(|s| s.1.state == k).map(|s| s.0);
    let st = |n: u8| -> &'static str {
        if failed && n == last_ok + 1 {
            "failed"
        } else if failed && n > last_ok {
            "skipped"
        } else if n < now_rank || now_rank == 4 {
            "done"
        } else if n == now_rank {
            "current"
        } else {
            "pending"
        }
    };
    let cell_prog = cell_step
        .as_ref()
        .map(|s| (s.done.unwrap_or(0), s.total.unwrap_or(1)));
    let wave_prog = wave_step
        .as_ref()
        .map(|s| (s.wave.unwrap_or(0), s.of.unwrap_or(1)));
    vec![
        StageRow {
            name: "Planned",
            detail: String::new(),
            st: st(0),
            at: when("planned").or(Some(started)),
            prog: None,
        },
        StageRow {
            name: "Canary",
            detail: canary.unwrap_or_default(),
            st: st(1),
            at: when("canary"),
            prog: None,
        },
        StageRow {
            name: "Home cell",
            detail: cell_step
                .as_ref()
                .and_then(|s| s.cell.clone())
                .unwrap_or_default(),
            st: st(2),
            at: when("cell"),
            prog: cell_prog.map(|(d, t)| (d, t, "servers")),
        },
        StageRow {
            name: "Waves",
            detail: wave_prog
                .map(|(w, o)| format!("{w} of {o}"))
                .unwrap_or_default(),
            st: st(3),
            at: when("wave"),
            prog: wave_prog.map(|(w, o)| (w, o, "waves")),
        },
        StageRow {
            name: "Done",
            detail: String::new(),
            st: if failed { "skipped" } else { st(4) },
            at: when("done"),
            prog: None,
        },
    ]
}

#[component]
pub fn Stages(#[prop(into)] rows: Signal<Vec<StageRow>>) -> impl IntoView {
    let c = ctx();
    view! {
        <ol class="stages" aria-label="Stages">
            {move || rows.get().into_iter().map(|r| view! {
                <li class=format!("stage st-{}", r.st)>
                    <span class="stage-dot" aria-hidden="true">
                        {match r.st { "done" => view! { <Icon name="check" /> }.into_any(), "failed" => view! { <Icon name="x" /> }.into_any(), _ => ().into_any() }}
                    </span>
                    <span class="stage-name">{r.name}<span class="sr">{format!(": {}", r.st)}</span></span>
                    <span class="stage-detail muted small">{r.detail.clone()}</span>
                    {r.prog.map(|(d, t, what)| view! {
                        <span class="stage-prog" role="progressbar" aria-valuemin="0" aria-valuemax=t aria-valuenow=d aria-label=format!("{d} of {t} {what}")>
                            <span style:width=format!("{:.0}%", if t == 0 { 0.0 } else { d as f64 / t as f64 * 100.0 })></span>
                        </span>
                    })}
                    <span class="stage-time muted small">{r.at.map(|t| fmt::stamp(t, c.clock.get_untracked())).unwrap_or_default()}</span>
                </li>
            }).collect_view()}
        </ol>
    }
}

#[derive(Clone, PartialEq)]
pub struct StepLine {
    pub at: u64,
    pub state: ReleaseState,
    pub took: Option<u64>,
}

#[component]
pub fn StepList(#[prop(into)] steps: Signal<Vec<StepLine>>, active: Signal<bool>) -> impl IntoView {
    view! {
        <ul class="rows dense history">
            {move || {
                let h = steps.get();
                if h.is_empty() {
                    return view! { <li class="muted small">"No steps recorded yet."</li> }.into_any();
                }
                let n = h.len();
                h.into_iter().enumerate().rev().map(|(i, s)| {
                    let live = active.get() && i + 1 == n;
                    view! {
                        <li class="row step-line" class:live=live>
                            <span class="mono muted small">{fmt::clock_s(s.at)}</span>
                            <span>{state_text(&s.state)}</span>
                            {s.state.reason.clone().map(|r| view! { <span class="bad-text small">{r}</span> })}
                            <span class="grow"></span>
                            {s.took.map(|t| view! { <span class="muted small num" title=if live { "So far" } else { "Time in this step" }>{if live { format!("{} so far", fmt::took(t)) } else { fmt::took(t) }}</span> })}
                        </li>
                    }
                }).collect_view().into_any()
            }}
        </ul>
    }
}

#[component]
pub fn ReleasesPage() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<Vec<ReleaseView>>(
        || Some("/releases?limit=200".into()),
        Every::Kinds(RELEASE_KINDS),
    );
    let releases = Memo::new(move |_| data.with(|d| d.data.clone().unwrap_or_default()));
    let running = Memo::new(move |_| {
        releases.with(|l| {
            l.iter()
                .filter(|r| r.active)
                .map(|r| r.id.clone())
                .collect::<Vec<_>>()
        })
    });
    let finished = Memo::new(move |_| {
        releases.with(|l| {
            l.iter()
                .filter(|r| !r.active)
                .map(|r| r.id.clone())
                .collect::<Vec<_>>()
        })
    });
    view! {
        <Page
            title="Releases"
            sub="A new version starts on one server, then the rest of its home cell, then the other cells in waves."
            actions=ViewFn::from(move || view! { <button class="btn sm primary" on:click=move |_| c.go(Route::Apps)><Icon name="release" />"Start a release"</button> })
        >
            {move || data.with(|l| loaded(l, "This panel cannot list releases.", |list| {
                if list.is_empty() {
                    return view! { <Empty title="No releases yet" text="Start one from Levels and applications." icon="release" /> }.into_any();
                }
                view! {
                    <h2 class="group-title">"In progress" <span class="count">{move || running.with(|r| r.len())}</span></h2>
                    {move || running.with(|r| r.is_empty()).then(|| view! { <p class="muted">"Nothing is being released now."</p> })}
                    <div class="release-list">
                        <For each=move || running.get() key=|r| r.clone() let:id>
                            <ReleaseCard id=id releases=releases />
                        </For>
                    </div>
                    <h2 class="group-title">"Finished" <span class="count">{move || finished.with(|r| r.len())}</span></h2>
                    <div class="release-list">
                        <For each=move || finished.get() key=|r| r.clone() let:id>
                            <ReleaseCard id=id releases=releases />
                        </For>
                    </div>
                }.into_any()
            }))}
        </Page>
    }
}

#[component]
fn ReleaseCard(id: String, releases: Memo<Vec<ReleaseView>>) -> impl IntoView {
    let c = ctx();
    let rel = Memo::new(move |_| {
        releases
            .with(|l| l.iter().find(|r| r.id == id).cloned())
            .unwrap_or_default()
    });
    let open = RwSignal::new(false);
    let rows = Signal::derive(move || {
        rel.with(|r| {
            let h: Vec<(u64, ReleaseState)> = r
                .steps
                .iter()
                .map(|s| (s.at.wall_ms, s.state.clone()))
                .collect();
            stage_rows(&r.state, &h, r.started.wall_ms)
        })
    });
    let steps = Signal::derive(move || {
        let now = c.clock.get();
        rel.with(|r| {
            let n = r.steps.len();
            r.steps
                .iter()
                .enumerate()
                .map(|(i, s)| StepLine {
                    at: s.at.wall_ms,
                    state: s.state.clone(),
                    took: if r.active && i + 1 == n {
                        Some(now.saturating_sub(s.at.wall_ms).max(s.took_ms.unwrap_or(0)))
                    } else {
                        s.took_ms
                    },
                })
                .collect::<Vec<_>>()
        })
    });
    let active = Signal::derive(move || rel.with(|r| r.active));
    view! {
        <article class="card release" class:failed=move || rel.with(|r| r.state.state == "rolled_back")>
            <header class="card-head">
                <Icon name="release" />
                <h3>
                    <span class="strong">{move || rel.with(|r| r.app.clone())}</span>
                    " "
                    <span class="mono">{move || rel.with(|r| r.version.clone())}</span>
                </h3>
                <span class="muted small">{move || rel.with(|r| format!("in {}{}", r.level, r.from_version.as_ref().map(|f| format!(" · from {f}")).unwrap_or_default()))}</span>
                <span class="grow"></span>
                <span class=move || format!("chip t-{}", state_tone(&rel.with(|r| r.state.state.clone())))>
                    {move || rel.with(|r| state_text(&r.state))}
                </span>
            </header>
            <Stages rows=rows />
            {move || rel.with(|r| r.state.reason.clone()).map(|why| view! {
                <div class="note bad"><Icon name="undo" /><p>"Rolled back: " {why}</p></div>
            })}
            <footer class="card-foot">
                <span class="muted small">{move || rel.with(|r| {
                    let took = if r.active { format!("running for {}", fmt::took(c.clock.get().saturating_sub(r.started.wall_ms).max(r.elapsed_ms))) } else { format!("took {}", fmt::took(r.elapsed_ms)) };
                    format!("Started {} · {} · {}", fmt::ago(r.started.wall_ms, c.clock.get()), took, fmt::plural(r.steps.len() as u64, "step", "steps"))
                })}</span>
                <span class="grow"></span>
                <button class="btn sm ghost" aria-expanded=move || open.get().to_string() on:click=move |_| open.update(|o| *o = !*o)>
                    {move || if open.get() { "Hide steps" } else { "Show steps" }}
                </button>
            </footer>
            <Show when=move || open.get()>
                <StepList steps=steps active=active />
            </Show>
        </article>
    }
}
