use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::parts::*;
use crate::ui::releases::{Stages, StepLine, StepList, stage_rows, state_text, state_tone};
use crate::ui::shell::Page;
use leptos::prelude::*;
use std::collections::BTreeMap;

fn ver_key(v: &str) -> Vec<u64> {
    v.trim_start_matches('v')
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

fn active(u: &Upgrade) -> bool {
    !matches!(u.state.state.as_str(), "done" | "rolled_back")
}

#[derive(Clone, PartialEq)]
struct Row {
    server: String,
    cell: String,
    version: Option<String>,
    at: u64,
}

#[component]
pub fn UpgradesPage() -> impl IntoView {
    let c = ctx();
    let services = fetch_on::<ServicesOverview>(|| Some("/services".into()), Every::Slow);
    let outdated_only = RwSignal::new(false);
    let rows = Memo::new(move |_| {
        let reported: BTreeMap<String, (String, u64)> = services.with(|l| {
            l.data
                .as_ref()
                .map(|d| {
                    d.servers
                        .iter()
                        .filter_map(|s| {
                            s.services
                                .iter()
                                .find(|x| x.name == "celliary" || x.kind == "agent")
                                .map(|x| (s.server.clone(), (x.role.clone(), s.at_ms)))
                        })
                        .collect()
                })
                .unwrap_or_default()
        });
        c.state.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.live_servers()
                        .map(|x| {
                            let r = reported.get(&x.id);
                            Row {
                                server: x.id.clone(),
                                cell: x.cell.clone(),
                                version: r.map(|r| r.0.clone()).filter(|v| !v.is_empty()),
                                at: r.map(|r| r.1).unwrap_or(0),
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let versions = Memo::new(move |_| {
        let mut m: BTreeMap<String, usize> = BTreeMap::new();
        for r in rows.get() {
            *m.entry(r.version.unwrap_or_default()).or_default() += 1;
        }
        let mut v: Vec<(String, usize)> = m.into_iter().collect();
        v.sort_by_key(|a| std::cmp::Reverse(ver_key(&a.0)));
        v
    });
    let newest = Memo::new(move |_| {
        versions.with(|v| {
            v.iter()
                .find(|x| !x.0.is_empty())
                .map(|x| x.0.clone())
                .unwrap_or_default()
        })
    });
    let upgrades = Memo::new(move |_| {
        c.state.with(|s| {
            let mut v: Vec<Upgrade> = s
                .as_ref()
                .map(|s| s.upgrades.values().cloned().collect())
                .unwrap_or_default();
            v.sort_by_key(|u| (!active(u), std::cmp::Reverse(u.started)));
            v
        })
    });
    let running = Memo::new(move |_| upgrades.with(|u| u.iter().any(active)));
    let start = move |_| c.open(acts::upgrade_start());
    view! {
        <Page
            title="Celliary upgrades"
            sub="Celliary replaces itself the way applications are released: one server, then its cell, then the other cells in waves. Every server checks the root signature first."
            actions=ViewFn::from(move || view! {
                <button class="btn sm primary" disabled=move || running.get() title=move || if running.get() { "An upgrade is already running" } else { "" } on:click=start><Icon name="upgrade" />"Start an upgrade"</button>
            })
        >
            <div class="kpis four">
                <Kpi label="Newest version" icon="tag" value=Signal::derive(move || { let n = newest.get(); if n.is_empty() { "—".into() } else { n } }) />
                <Kpi label="On the newest" icon="server" value=Signal::derive(move || { let n = newest.get(); let r = rows.get(); format!("{} of {}", r.iter().filter(|x| x.version.as_deref() == Some(n.as_str())).count(), r.len()) }) sub=Signal::derive(|| "servers".to_string()) />
                <Kpi label="Versions running" icon="layers" value=Signal::derive(move || versions.with(|v| v.iter().filter(|x| !x.0.is_empty()).count()).to_string()) tone=Signal::derive(move || if versions.with(|v| v.iter().filter(|x| !x.0.is_empty()).count()) > 1 { "warn".to_string() } else { String::new() }) />
                <Kpi label="Upgrade" icon="upgrade" value=Signal::derive(move || upgrades.with(|u| u.iter().find(|x| active(x)).map(|x| x.version.clone())).unwrap_or_else(|| "None running".into())) sub=Signal::derive(move || upgrades.with(|u| u.iter().find(|x| active(x)).map(|x| state_text(&x.state))).unwrap_or_default()) />
            </div>
            <section class="card">
                <header class="card-head">
                    <Icon name="tag" />
                    <h2>"Versions"</h2>
                    <span class="grow"></span>
                    <label class="check-inline small">
                        <input type="checkbox" prop:checked=move || outdated_only.get() on:change=move |e| outdated_only.set(event_target_checked(&e)) />
                        <span>"Behind the newest only"</span>
                    </label>
                </header>
                {move || {
                    if services.with(|l| l.data.is_none() && l.busy) || c.state.with(|s| s.is_none()) {
                        return view! { <Skeleton lines=4 /> }.into_any();
                    }
                    let v = versions.get();
                    let total: usize = v.iter().map(|x| x.1).sum::<usize>().max(1);
                    let n = newest.get();
                    let now = c.clock.get();
                    let only = outdated_only.get();
                    let mut list: Vec<Row> = rows.get().into_iter().filter(|r| !only || r.version.as_deref() != Some(n.as_str())).collect();
                    list.sort_by(|a, b| a.cell.cmp(&b.cell).then(a.server.cmp(&b.server)));
                    let bar_label = v
                        .iter()
                        .map(|(k, n)| {
                            format!(
                                "{} on {}",
                                fmt::plural(*n as u64, "server", "servers"),
                                if k.is_empty() { "an unknown version".to_string() } else { k.clone() }
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    view! {
                        <div class="version-bar" role="img" aria-label=bar_label>
                            {v.iter().enumerate().map(|(i, (k, cnt))| view! {
                                <span class=format!("vseg v{}", if k.is_empty() { 9 } else { i.min(4) }) style:width=format!("{:.2}%", *cnt as f64 / total as f64 * 100.0) title=format!("{}: {cnt}", if k.is_empty() { "no report" } else { k.as_str() })></span>
                            }).collect_view()}
                        </div>
                        <ul class="version-legend">
                            {v.iter().enumerate().map(|(i, (k, cnt))| view! {
                                <li><span class=format!("vsw v{}", if k.is_empty() { 9 } else { i.min(4) })></span><span class="mono">{if k.is_empty() { "no report".to_string() } else { k.clone() }}</span><span class="muted num">{*cnt}</span></li>
                            }).collect_view()}
                        </ul>
                        {v.iter().find(|(k, _)| k.is_empty()).map(|(_, n)| {
                            let mine = c.overview.with_untracked(|o| o.as_ref().and_then(|o| o.me.as_ref()).map(|m| m.cell.clone())).unwrap_or_default();
                            view! { <p class="muted small">{format!("{} no version here: servers report to the panels of their own cell ({mine} for this one), and a server that is down reports nothing.", fmt::plural(*n as u64, "server has", "servers have"))}</p> }
                        })}
                        {if list.is_empty() {
                            view! { <p class="muted">"Every server runs the newest version."</p> }.into_any()
                        } else {
                            view! {
                                <div class="table-wrap">
                                    <table class="table compact">
                                        <thead><tr><th>"Server"</th><th>"Cell"</th><th>"Version"</th><th>"Reported"</th></tr></thead>
                                        <tbody>
                                            {list.into_iter().map(|r| {
                                                let behind = r.version.as_deref().is_some_and(|x| x != n);
                                                view! {
                                                    <tr>
                                                        <td><ServerLink id=r.server.clone() /></td>
                                                        <td><CellLink id=r.cell.clone() /></td>
                                                        <td>{match r.version.clone() {
                                                            Some(v) => view! { <span class="mono">{v}</span>{behind.then(|| view! { <span class="chip t-danger">"behind"</span> })} }.into_any(),
                                                            None => view! { <span class="muted">"no report"</span> }.into_any(),
                                                        }}</td>
                                                        <td class="muted small">{if r.at == 0 { "—".to_string() } else { fmt::ago(r.at, now) }}</td>
                                                    </tr>
                                                }
                                            }).collect_view()}
                                        </tbody>
                                    </table>
                                </div>
                            }.into_any()
                        }}
                    }.into_any()
                }}
            </section>
            <h2 class="group-title">"Upgrades" <span class="count">{move || upgrades.with(|u| u.len())}</span></h2>
            {move || {
                if c.state.with(|s| s.is_none()) {
                    return view! { <Skeleton lines=4 block=true /> }.into_any();
                }
                if upgrades.with(|u| u.is_empty()) {
                    return view! {
                        <Empty title="No upgrade yet" text="Sign the new version with the root of trust, then start the upgrade here." icon="upgrade">
                            <button class="btn sm primary" on:click=start><Icon name="upgrade" />"Start an upgrade"</button>
                        </Empty>
                    }.into_any();
                }
                view! {
                    <div class="release-list">
                        <For each=move || upgrades.get() key=|u| (u.id.clone(), u.updated.wall_ms) let:u>
                            <UpgradeCard u=u />
                        </For>
                    </div>
                }.into_any()
            }}
        </Page>
    }
}

#[component]
fn UpgradeCard(u: Upgrade) -> impl IntoView {
    let c = ctx();
    let open = RwSignal::new(active(&u));
    let h: Vec<(u64, ReleaseState)> = u
        .history
        .iter()
        .map(|s| (s.at.wall_ms, s.state.clone()))
        .collect();
    let rows = stage_rows(&u.state, &h, u.started.wall_ms);
    let is_active = active(&u);
    let now = c.clock.get_untracked();
    let steps: Vec<StepLine> = u
        .history
        .iter()
        .enumerate()
        .map(|(i, s)| StepLine {
            at: s.at.wall_ms,
            state: s.state.clone(),
            took: match u.history.get(i + 1) {
                Some(n) => Some(n.at.wall_ms.saturating_sub(s.at.wall_ms)),
                None if is_active => Some(now.saturating_sub(s.at.wall_ms)),
                None => None,
            },
        })
        .collect();
    let end = if is_active { now } else { u.updated.wall_ms };
    let elapsed = end.saturating_sub(u.started.wall_ms);
    let failed = u.state.state == "rolled_back";
    view! {
        <article class="card release" class:failed=failed>
            <header class="card-head">
                <Icon name="upgrade" />
                <h3>"Celliary " <span class="mono">{u.version.clone()}</span></h3>
                <span class="muted small">{fmt::plural(u.artifacts.len() as u64, "artifact", "artifacts")}</span>
                <span class="grow"></span>
                <span class=format!("chip t-{}", state_tone(&u.state.state))>{state_text(&u.state)}</span>
            </header>
            <Stages rows=Signal::derive(move || rows.clone()) />
            {u.state.reason.clone().map(|why| view! { <div class="note bad"><Icon name="undo" /><p>"Rolled back: " {why}</p></div> })}
            <footer class="card-foot">
                <span class="muted small">{format!("Started {} · {} {}", fmt::ago(u.started.wall_ms, now), if is_active { "running for" } else { "took" }, fmt::took(elapsed))}</span>
                <span class="grow"></span>
                <button class="btn sm ghost" aria-expanded=move || open.get().to_string() on:click=move |_| open.update(|o| *o = !*o)>
                    {move || if open.get() { "Hide details" } else { "Show details" }}
                </button>
            </footer>
            <Show when=move || open.get()>
                <div class="upgrade-details">
                    <div class="table-wrap">
                        <table class="table compact">
                            <thead><tr><th>"Target"</th><th>"Download"</th><th>"SHA-256"</th></tr></thead>
                            <tbody>
                                {u.artifacts.iter().map(|a| view! {
                                    <tr>
                                        <td class="mono">{a.target.clone()}</td>
                                        <td class="mono small ellipsis" title=a.url.clone()>{a.url.clone()}</td>
                                        <td class="mono small" title=a.sha256.clone()>{fmt::short(&a.sha256, 16)}</td>
                                    </tr>
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                    <p class="muted small">"Root signature " <span class="mono" title=u.signature.clone()>{fmt::short(&u.signature, 24)}</span></p>
                    <StepList steps=Signal::derive({ let s = steps.clone(); move || s.clone() }) active=Signal::derive(move || is_active) />
                </div>
            </Show>
        </article>
    }
}
