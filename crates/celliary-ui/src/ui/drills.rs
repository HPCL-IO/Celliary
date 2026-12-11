use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::shell::Page;
use leptos::prelude::*;

pub fn drill_text(k: &DrillKind) -> String {
    let g = |o: &Option<String>| o.clone().unwrap_or_default();
    match k.kind.as_str() {
        "kill_server" => format!("Kill server {}", g(&k.server)),
        "cut_site" => format!("Cut site {} of {}", g(&k.site), g(&k.cell)),
        "cell_failover" => format!("Fail {} over to {} and back", g(&k.cell), g(&k.guardian)),
        o => fmt::title(&fmt::words(o)),
    }
}

fn tone(state: &str) -> &'static str {
    match state {
        "done" => "good",
        "scheduled" => "accent",
        "running" => "danger",
        "stopped" => "outage",
        _ => "",
    }
}

#[component]
pub fn DrillsPage() -> impl IntoView {
    let c = ctx();
    let drills = Memo::new(move |_| {
        c.state.with(|s| {
            let mut l: Vec<Drill> = s
                .as_ref()
                .map(|s| s.drills.values().cloned().collect())
                .unwrap_or_default();
            l.sort_by_key(|x| std::cmp::Reverse(x.at_ms));
            l
        })
    });
    let upcoming = Memo::new(move |_| {
        drills.with(|d| {
            let mut v: Vec<Drill> = d
                .iter()
                .filter(|x| matches!(x.state.state.as_str(), "scheduled" | "running"))
                .cloned()
                .collect();
            v.sort_by_key(|x| x.at_ms);
            v
        })
    });
    let past = Memo::new(move |_| {
        drills.with(|d| {
            d.iter()
                .filter(|x| !matches!(x.state.state.as_str(), "scheduled" | "running"))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let row = move |d: Drill| {
        let id = d.id.clone();
        let st = d.state.state.clone();
        let at = d.at_ms;
        view! {
            <li class="card drill">
                <div class="drill-main">
                    <Icon name="zap" />
                    <div class="grow">
                        <p class="strong">{drill_text(&d.kind)}</p>
                        <p class="muted small">{fmt::stamp(at, c.clock.get_untracked())} " · " {move || fmt::ago(at, c.clock.get())}</p>
                    </div>
                    <span class=format!("chip t-{}", tone(&st))>{fmt::title(&st)}</span>
                    {(st == "scheduled").then(|| view! { <button class="btn sm ghost" on:click=move |_| c.open(acts::cancel_drill(&id))>"Cancel"</button> })}
                </div>
                {d.state.report.clone().map(|r| view! { <p class="drill-report"><Icon name="check" />{r}</p> })}
                {d.state.reason.clone().map(|r| view! { <p class="drill-report bad-text"><Icon name="info" />{r}</p> })}
            </li>
        }
    };
    view! {
        <Page
            title="Drills"
            sub="Break things on purpose, on a schedule, to prove the comb survives. A drill is skipped when something is already wrong."
            actions=ViewFn::from(move || view! {
                <button class="btn sm primary" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::drill_any(&st, None)) }><Icon name="plus" />"Drill"</button>
            })
        >
            {move || {
                if c.state.with(|s| s.is_none()) {
                    return view! { <Skeleton lines=4 /> }.into_any();
                }
                view! {
                    <h2 class="group-title">"Coming up" <span class="count">{upcoming.get().len()}</span></h2>
                    {if upcoming.get().is_empty() {
                        view! { <p class="muted">"No drill is scheduled."</p> }.into_any()
                    } else {
                        view! { <ul class="drill-list">{upcoming.get().into_iter().map(row).collect_view()}</ul> }.into_any()
                    }}
                    <h2 class="group-title">"Past" <span class="count">{past.get().len()}</span></h2>
                    {if past.get().is_empty() {
                        view! { <p class="muted">"No drill has run yet."</p> }.into_any()
                    } else {
                        view! { <ul class="drill-list">{past.get().into_iter().map(row).collect_view()}</ul> }.into_any()
                    }}
                }.into_any()
            }}
        </Page>
    }
}
