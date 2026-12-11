use crate::api;
use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::parts::*;
use crate::ui::shell::{AlertRow, Page};
use leptos::prelude::*;
use std::collections::BTreeMap;

const CHANNEL_KINDS: &[&str] = &["alert_channel_set", "alert_channel_remove", "alert_sent"];
const DELIVERY_KINDS: &[&str] = &[
    "alert_sent",
    "alert_ack",
    "alert_resolve",
    "alert_raise",
    "drill_notice",
    "channel_tested",
];
const STRIP_BEFORE_MS: u64 = 2 * 86_400_000;
const STRIP_SPAN_MS: u64 = 16 * 86_400_000;

pub fn channel_icon(kind: &str) -> &'static str {
    match kind {
        "email" => "mail",
        "sms" => "message",
        "call" => "phone",
        "webhook" => "webhook",
        _ => "send",
    }
}

pub fn channel_kind_label(kind: &str) -> &'static str {
    match kind {
        "messenger" => "Messenger",
        "telegram" => "Telegram",
        "email" => "E-mail",
        "sms" => "SMS",
        "call" => "Phone call",
        "webhook" => "Webhook",
        _ => "Channel",
    }
}

fn sev_rank(s: &str) -> u8 {
    match s {
        "critical" => 2,
        "warning" => 1,
        _ => 0,
    }
}

fn hue(name: &str) -> u32 {
    name.bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32))
        % 360
}

#[component]
pub fn AlertingPage() -> impl IntoView {
    let c = ctx();
    let tab = routed_tab(Route::Alerting, "alerts");
    let channels = fetch_on::<Vec<OpsChannel>>(
        || Some("/ops/channels".into()),
        Every::SlowOr(CHANNEL_KINDS),
    );
    view! {
        <Page
            title="Alerts and on-duty"
            sub="Where alerts go, who answers them, and what was delivered. Unacknowledged critical alerts escalate to whoever is on duty."
            actions=ViewFn::from(move || view! {
                <button class="btn sm" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::duty_add(&st)) }><Icon name="clock" />"Shift"</button>
                <button class="btn sm primary" on:click=move |_| c.open(acts::channel_set(None))><Icon name="plus" />"Channel"</button>
            })
        >
            <OpsKpis channels=channels />
            <Tabs
                label="Alerts and on-duty"
                tabs=vec![("alerts", "Alerts".to_string()), ("channels", "Channels".to_string()), ("duty", "On duty".to_string()), ("deliveries", "Deliveries".to_string())]
                active=tab
            />
            {move || match tab.get() {
                "channels" => view! { <ChannelsTab channels=channels /> }.into_any(),
                "duty" => view! { <DutyTab /> }.into_any(),
                "deliveries" => view! { <DeliveriesTab channels=channels /> }.into_any(),
                _ => view! { <AlertsTab /> }.into_any(),
            }}
        </Page>
    }
}

fn on_duty_now(st: &CombState, now: u64) -> Option<DutyShift> {
    st.duty
        .iter()
        .find(|s| s.from_ms <= now && now < s.to_ms)
        .cloned()
}

#[component]
fn OpsKpis(channels: RwSignal<Load<Vec<OpsChannel>>>) -> impl IntoView {
    let c = ctx();
    let alerts = Memo::new(move |_| {
        c.state.with(|s| {
            let list: Vec<Alert> = s
                .as_ref()
                .map(|s| {
                    s.alerts
                        .values()
                        .filter(|a| a.resolved.is_none())
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let crit = list.iter().filter(|a| a.severity == "critical").count();
            let open = list.iter().filter(|a| a.acked.is_none()).count();
            (list.len(), crit, open)
        })
    });
    let chans = Memo::new(move |_| {
        channels.with(|l| {
            let list = l.data.clone().unwrap_or_default();
            let on = list.iter().filter(|x| x.enabled).count();
            let broken = list
                .iter()
                .filter(|x| x.enabled && matches!(x.secret.as_str(), "missing" | "outdated"))
                .count();
            (on, list.len(), broken)
        })
    });
    let duty = Memo::new(move |_| {
        let now = c.clock.get();
        c.state
            .with(|s| s.as_ref().and_then(|s| on_duty_now(s, now)))
    });
    view! {
        <div class="kpis four">
            <Kpi label="Active alerts" icon="bell" value=Signal::derive(move || alerts.get().0.to_string()) sub=Signal::derive(move || format!("{} critical", alerts.get().1)) tone=Signal::derive(move || if alerts.get().1 > 0 { "bad".to_string() } else { String::new() }) />
            <Kpi label="Not acknowledged" icon="ack" value=Signal::derive(move || alerts.get().2.to_string()) sub=Signal::derive(|| "nobody said they are on it".to_string()) tone=Signal::derive(move || if alerts.get().2 > 0 { "warn".to_string() } else { String::new() }) />
            <Kpi label="Channels" icon="send" value=Signal::derive(move || { let (a, b, _) = chans.get(); format!("{a} of {b}") }) sub=Signal::derive(move || { let x = chans.get().2; if x > 0 { format!("{x} without credentials") } else { "enabled".to_string() } }) tone=Signal::derive(move || if chans.get().2 > 0 { "warn".to_string() } else { String::new() }) />
            <Kpi label="On duty now" icon="phone" value=Signal::derive(move || duty.get().map(|d| d.admin).unwrap_or_else(|| "Nobody".into())) sub=Signal::derive(move || duty.get().map(|d| format!("until {}", fmt::stamp(d.to_ms, c.clock.get()))).unwrap_or_else(|| "escalations go unanswered".into())) tone=Signal::derive(move || if duty.get().is_none() { "warn".to_string() } else { String::new() }) />
        </div>
    }
}

#[component]
fn AlertsTab() -> impl IntoView {
    let c = ctx();
    let show = RwSignal::new("active".to_string());
    let list = Memo::new(move |_| {
        let mode = show.get();
        c.state.with(|s| {
            let mut v: Vec<Alert> = s
                .as_ref()
                .map(|s| {
                    s.alerts
                        .values()
                        .filter(|a| match mode.as_str() {
                            "active" => a.resolved.is_none(),
                            "open" => a.resolved.is_none() && a.acked.is_none(),
                            _ => true,
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            v.sort_by(|a, b| {
                a.resolved
                    .is_some()
                    .cmp(&b.resolved.is_some())
                    .then(sev_rank(&b.severity).cmp(&sev_rank(&a.severity)))
                    .then(b.raised.cmp(&a.raised))
            });
            v
        })
    });
    view! {
        <div class="filters">
            <div class="seg" role="radiogroup" aria-label="Which alerts">
                {[("active", "Active"), ("open", "Not acknowledged"), ("all", "All, with resolved")].into_iter().map(|(k, l)| view! {
                    <button role="radio" class="seg-btn" class:on=move || show.get() == k aria-checked=move || (show.get() == k).to_string() on:click=move |_| show.set(k.to_string())>{l}</button>
                }).collect_view()}
            </div>
        </div>
        {move || {
            if c.state.with(|s| s.is_none()) {
                return view! { <Skeleton lines=5 /> }.into_any();
            }
            let l = list.get();
            if l.is_empty() {
                return view! { <Empty title="All quiet" text="No alert matches." icon="healthy" /> }.into_any();
            }
            view! {
                <ul class="alert-list page-alerts">
                    <For each=move || list.get() key=|a| (a.id.clone(), a.acked.is_some(), a.resolved.is_some(), a.deliveries.len()) let:a>
                        <AlertRow a=a />
                    </For>
                </ul>
            }.into_any()
        }}
    }
}

#[component]
fn ChannelsTab(channels: RwSignal<Load<Vec<OpsChannel>>>) -> impl IntoView {
    let c = ctx();
    move || {
        channels.with(|l| {
            loaded(l, "This panel cannot reach the alerting duty of its server.", |list| {
                let now = c.clock.get_untracked();
                let journal: BTreeMap<String, AlertChannel> = c.state.with_untracked(|s| s.as_ref().map(|s| s.channels.clone()).unwrap_or_default());
                if list.is_empty() {
                    return view! {
                        <Empty title="No alert channels" text="Alerts show up in the panel only. Add a channel to reach admins in a messenger, by e-mail, SMS or a phone call." icon="send">
                            <button class="btn sm primary" on:click=move |_| c.open(acts::channel_set(None))><Icon name="plus" />"Add a channel"</button>
                        </Empty>
                    }.into_any();
                }
                view! {
                    <div class="channel-grid">
                        {list.into_iter().map(|ch| {
                            let base = journal.get(&ch.id).cloned().unwrap_or(AlertChannel {
                                id: ch.id.clone(),
                                kind: ch.kind.clone(),
                                name: ch.name.clone(),
                                target: ch.target.clone(),
                                secret_ref: ch.secret_ref.clone(),
                                min_severity: ch.min_severity.clone(),
                                enabled: ch.enabled,
                            });
                            let (b1, b2, b3, b4, b5) = (base.clone(), base.clone(), base.clone(), base.clone(), base.clone());
                            let (sec_tone, sec_text) = match ch.secret.as_str() {
                                "set" => ("good", "Credentials stored"),
                                "missing" => ("outage", "Credentials missing"),
                                "outdated" => ("danger", "Credentials outdated here"),
                                "not_needed" => ("", "No credentials needed"),
                                _ => ("", "Credentials unknown"),
                            };
                            let escalation = ch.target.is_empty() && matches!(ch.kind.as_str(), "sms" | "call");
                            view! {
                                <article class="card channel" class:off=!ch.enabled>
                                    <header class="card-head">
                                        <span class="channel-icon"><Icon name=channel_icon(&ch.kind) /></span>
                                        <div class="grow">
                                            <h3>{ch.name.clone()}</h3>
                                            <p class="muted small">{channel_kind_label(&ch.kind)} " · " {fmt::title(&ch.min_severity)} " and above"</p>
                                        </div>
                                        <button
                                            class="switch"
                                            role="switch"
                                            aria-checked=ch.enabled.to_string()
                                            aria-label=format!("{} {}", if ch.enabled { "Disable" } else { "Enable" }, ch.name)
                                            on:click=move |_| c.open(acts::channel_toggle(&b1))
                                        >
                                            <span class="switch-knob"></span>
                                        </button>
                                    </header>
                                    <p class="mono small ellipsis channel-target">
                                        {if escalation { "Escalation only: calls whoever is on duty".to_string() } else { ch.target.clone() }}
                                    </p>
                                    <div class="chip-row">
                                        <span class=format!("chip t-{sec_tone}") title=ch.secret_error.clone().unwrap_or_default()><Icon name="key" />{sec_text}</span>
                                        {ch.secret_ref.clone().map(|r| view! { <span class="chip mono" title="Version of the credentials the journal names">{r.rsplit('#').next().map(|v| format!("v{v}")).unwrap_or_default()}</span> })}
                                    </div>
                                    {ch.secret_error.clone().map(|e| view! { <p class="bad-text small">{e}</p> })}
                                    <div class="last-delivery small">
                                        {match ch.last_delivery.clone() {
                                            None => view! { <span class="muted">"Nothing sent yet"</span> }.into_any(),
                                            Some(d) => view! {
                                                <span class=if d.ok { "ok-text" } else { "bad-text" }><Icon name=if d.ok { "check" } else { "x" } /></span>
                                                <span>{format!("{} {}", fmt::title(&d.event), fmt::ago(d.at_ms, now))}</span>
                                                <span class="muted ellipsis" title=d.detail.clone()>{d.detail.clone()}</span>
                                            }.into_any(),
                                        }}
                                    </div>
                                    <footer class="card-foot">
                                        <button class="btn sm" on:click=move |_| c.open(acts::channel_test(&b2))><Icon name="send" />"Test"</button>
                                        <button class="btn sm ghost" on:click=move |_| c.open(acts::channel_secret(&b3))><Icon name="key" />"Credentials"</button>
                                        <span class="grow"></span>
                                        <button class="icon-btn sm" title="Edit" aria-label=format!("Edit {}", b4.name) on:click=move |_| c.open(acts::channel_set(Some(&b4)))><Icon name="edit" /></button>
                                        <button class="icon-btn sm danger-icon" title="Remove" aria-label=format!("Remove {}", b5.name) on:click=move |_| c.open(acts::channel_remove(&b5))><Icon name="trash" /></button>
                                    </footer>
                                </article>
                            }
                        }).collect_view()}
                        <button class="card channel add-card" on:click=move |_| c.open(acts::channel_set(None))>
                            <Icon name="plus" />
                            <span>"Add a channel"</span>
                        </button>
                    </div>
                }
                .into_any()
            })
        })
    }
}

#[component]
fn DutyTab() -> impl IntoView {
    let c = ctx();
    let shifts = Memo::new(move |_| {
        c.state.with(|s| {
            let mut v: Vec<(usize, DutyShift)> = s
                .as_ref()
                .map(|s| s.duty.iter().cloned().enumerate().collect())
                .unwrap_or_default();
            v.sort_by_key(|(_, x)| x.from_ms);
            v
        })
    });
    let names = Memo::new(move |_| {
        c.state.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.admins
                        .values()
                        .map(|a| (a.id.clone(), a.name.clone()))
                        .collect::<BTreeMap<_, _>>()
                })
                .unwrap_or_default()
        })
    });
    let add = move |_| {
        let st = c.state.get_untracked().unwrap_or_default();
        c.open(acts::duty_add(&st));
    };
    view! {
        {move || {
            if c.state.with(|s| s.is_none()) {
                return view! { <Skeleton lines=4 /> }.into_any();
            }
            let now = c.clock.get();
            let list = shifts.get();
            let names = names.get();
            let name = move |id: &str| names.get(id).cloned().unwrap_or_else(|| id.to_string());
            if list.is_empty() {
                return view! {
                    <Empty title="Nobody is on duty" text="Critical alerts that nobody acknowledges escalate to the admin on duty, by SMS or a call. Add the first shift." icon="phone">
                        <button class="btn sm primary" on:click=add><Icon name="plus" />"Add a shift"</button>
                    </Empty>
                }.into_any();
            }
            let start = now.saturating_sub(STRIP_BEFORE_MS);
            let end = start + STRIP_SPAN_MS;
            let pos = |t: u64| (t.clamp(start, end) - start) as f64 / STRIP_SPAN_MS as f64 * 100.0;
            let gaps: Vec<(u64, u64)> = {
                let mut out = Vec::new();
                let mut cursor = now;
                for (_, s) in list.iter().filter(|(_, s)| s.to_ms > now) {
                    if s.from_ms > cursor && cursor < end {
                        out.push((cursor, s.from_ms.min(end)));
                    }
                    cursor = cursor.max(s.to_ms);
                }
                if cursor < end {
                    out.push((cursor, end));
                }
                out
            };
            let first_gap = gaps.first().copied().filter(|(a, _)| *a < now + 7 * 86_400_000);
            view! {
                {first_gap.map(|(a, b)| view! {
                    <div class="note warn"><Icon name="danger" /><p>{format!("Nobody is on duty from {} to {}. Escalations in that time reach nobody.", fmt::stamp(a, now), fmt::stamp(b, now))}</p></div>
                })}
                <section class="card">
                    <header class="card-head">
                        <Icon name="clock" />
                        <h2>"The next two weeks"</h2>
                        <span class="grow"></span>
                        <button class="btn sm" on:click=add><Icon name="plus" />"Add a shift"</button>
                    </header>
                    <div class="duty-strip" role="img" aria-label="Shifts over the next two weeks">
                        {(0..=16u64).map(|d| {
                            let t = start + d * 86_400_000;
                            view! { <span class="duty-tick" style:left=format!("{:.2}%", pos(t))><span>{fmt::day(t)}</span></span> }
                        }).collect_view()}
                        {list.iter().filter(|(_, s)| s.to_ms > start && s.from_ms < end).map(|(_, s)| {
                            let l = pos(s.from_ms);
                            let w = (pos(s.to_ms) - l).max(0.6);
                            view! {
                                <span class="duty-seg" style:left=format!("{l:.2}%") style:width=format!("{w:.2}%") style:background=format!("hsl({} 62% 52%)", hue(&s.admin)) title=format!("{}: {} to {}", name(&s.admin), fmt::stamp(s.from_ms, now), fmt::stamp(s.to_ms, now))>
                                    <span class="duty-name">{name(&s.admin)}</span>
                                </span>
                            }
                        }).collect_view()}
                        {gaps.iter().map(|(a, b)| view! { <span class="duty-gap" style:left=format!("{:.2}%", pos(*a)) style:width=format!("{:.2}%", pos(*b) - pos(*a))></span> }).collect_view()}
                        <span class="duty-now" style:left=format!("{:.2}%", pos(now))><span>"now"</span></span>
                    </div>
                </section>
                <div class="table-wrap card flush">
                    <table class="table">
                        <thead><tr><th>"Admin"</th><th>"Phone"</th><th>"From"</th><th>"To"</th><th>"Status"</th><th class="r"><span class="sr">"Actions"</span></th></tr></thead>
                        <tbody>
                            {list.into_iter().map(|(i, s)| {
                                let (tone, word) = if s.to_ms <= now { ("", "Past") } else if s.from_ms <= now { ("good", "On duty now") } else { ("accent", "Upcoming") };
                                view! {
                                    <tr class:muted-row=s.to_ms <= now>
                                        <td><span class="duty-swatch" style:background=format!("hsl({} 62% 52%)", hue(&s.admin))></span><span class="strong">{name(&s.admin)}</span><span class="muted small">{format!(" {}", s.admin)}</span></td>
                                        <td class="mono small">{s.phone.clone().unwrap_or_else(|| "—".into())}</td>
                                        <td class="nowrap small">{fmt::stamp(s.from_ms, now)}</td>
                                        <td class="nowrap small">{fmt::stamp(s.to_ms, now)}</td>
                                        <td><span class=format!("chip t-{tone}")>{word}</span></td>
                                        <td class="r"><button class="icon-btn sm danger-icon" title="Remove" aria-label=format!("Remove the shift of {}", s.admin) on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::duty_remove(&st, i)) }><Icon name="trash" /></button></td>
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
fn DeliveriesTab(channels: RwSignal<Load<Vec<OpsChannel>>>) -> impl IntoView {
    let c = ctx();
    let channel = RwSignal::new(String::new());
    let failed = RwSignal::new(false);
    let data = fetch_on::<Vec<OpsDelivery>>(
        move || {
            let ch = channel.get();
            Some(if ch.is_empty() {
                "/ops/deliveries?limit=200".to_string()
            } else {
                format!("/ops/deliveries?limit=200&channel={}", api::q(&ch))
            })
        },
        Every::SlowOr(DELIVERY_KINDS),
    );
    let opts = Signal::derive(move || {
        let mut v = vec![(String::new(), "All channels".to_string())];
        channels.with(|l| {
            if let Some(d) = &l.data {
                v.extend(d.iter().map(|x| (x.id.clone(), x.name.clone())));
            }
        });
        v
    });
    let names = move || {
        channels.with_untracked(|l| {
            l.data
                .as_ref()
                .map(|d| {
                    d.iter()
                        .map(|x| (x.id.clone(), x.name.clone()))
                        .collect::<BTreeMap<_, _>>()
                })
                .unwrap_or_default()
        })
    };
    view! {
        <div class="filters">
            <Picker id="dl-channel" label="Channel" value=channel opts=opts />
            <label class="check-inline small">
                <input type="checkbox" prop:checked=move || failed.get() on:change=move |e| failed.set(event_target_checked(&e)) />
                <span>"Failed only"</span>
            </label>
        </div>
        {move || data.with(|l| loaded(l, "This panel cannot reach the alerting duty of its server.", |list| {
            let only_bad = failed.get();
            let names = names();
            let now = c.clock.get_untracked();
            let rows: Vec<OpsDelivery> = list.into_iter().filter(|d| !only_bad || !d.ok).collect();
            if rows.is_empty() {
                return view! { <Empty title="No deliveries" text="Messages sent for alerts, drills and channel tests show up here." icon="send" /> }.into_any();
            }
            view! {
                <div class="table-wrap card flush">
                    <table class="table compact">
                        <thead><tr><th>"When"</th><th>"Channel"</th><th>"Event"</th><th>"Alert"</th><th>"Result"</th></tr></thead>
                        <tbody>
                            {rows.into_iter().map(|d| view! {
                                <tr class:warn-row=!d.ok>
                                    <td class="nowrap small" title=fmt::stamp(d.at_ms, now)>{fmt::ago(d.at_ms, now)}</td>
                                    <td>{names.get(&d.channel).cloned().unwrap_or_else(|| d.channel.clone())}</td>
                                    <td><span class="chip">{fmt::title(&d.event)}</span></td>
                                    <td>
                                        <span class=format!("sev-dot s-{}", d.severity)></span>
                                        <span class="mono small">{d.key.clone()}</span>
                                        {d.cell.clone().map(|cl| view! { <span class="muted small">{format!(" · {cl}")}</span> })}
                                    </td>
                                    <td>
                                        <span class=if d.ok { "ok-text small" } else { "bad-text small" }><Icon name=if d.ok { "check" } else { "x" } />{if d.ok { " Delivered" } else { " Failed" }}</span>
                                        {(!d.detail.is_empty()).then(|| view! { <span class="muted small block ellipsis" title=d.detail.clone()>{d.detail.clone()}</span> })}
                                    </td>
                                </tr>
                            }).collect_view()}
                        </tbody>
                    </table>
                </div>
            }.into_any()
        }))}
    }
}
