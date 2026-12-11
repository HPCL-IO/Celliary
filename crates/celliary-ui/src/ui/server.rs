use crate::api;
use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::parts::*;
use leptos::prelude::*;
use serde_json::{Value, json};

#[component]
pub fn ServerPanel(id: String) -> impl IntoView {
    let c = ctx();
    let idp = id.clone();
    let detail = fetch_on::<ServerDetail>(
        move || Some(format!("/servers/{}", api::q(&idp))),
        Every::Pulse,
    );
    let row = Memo::new(move |_| detail.with(|d| d.data.as_ref().map(|d| d.row.clone())));
    let info = Memo::new(move |_| row.with(|r| r.as_ref().map(|r| r.info.clone())));
    let reachable = Memo::new(move |_| {
        let cell = info.with(|i| i.as_ref().map(|i| i.cell.clone()));
        cell.and_then(|cl| c.cell(&cl).map(|x| x.reachable))
            .unwrap_or(true)
    });
    let id_t = id.clone();
    let title = Signal::derive(move || id_t.clone());
    let sub = Signal::derive(move || {
        info.with(|i| {
            i.as_ref()
                .map(|i| {
                    let site = c
                        .state
                        .with(|s| {
                            s.as_ref()
                                .and_then(|s| s.sites.get(&i.site))
                                .map(|x| x.name.clone())
                        })
                        .unwrap_or_default();
                    format!("{} · {} {} · {}", i.cell, i.site, site, i.address)
                })
                .unwrap_or_default()
        })
    });
    let state = Signal::derive(move || {
        if !reachable.get() {
            "unknown".to_string()
        } else {
            info.with(|i| {
                i.as_ref()
                    .map(|i| i.state.state.clone())
                    .unwrap_or_default()
            })
        }
    });
    let tone = Signal::derive(move || server_tone(&state.get()).to_string());
    let icon = Signal::derive(|| "server".to_string());
    view! {
        <aside class="drawer" aria-labelledby="drawer-title">
            <DrawerHead title=title sub=sub icon=icon tone=tone />
            <div class="drawer-scroll">
                {move || detail.with(|d| d.err.clone()).map(|e| {
                    if e.status == 404 {
                        view! { <Empty title="No such server" text=e.text() icon="server" /> }.into_any()
                    } else {
                        view! { <ErrorNote err=e /> }.into_any()
                    }
                })}
                {move || {
                    if info.with(|i| i.is_none()) {
                        return detail.with(|d| d.busy).then(|| view! { <Skeleton lines=8 block=true /> }.into_any());
                    }
                    Some(view! {
                        <ServerTop info=info state=state reachable=reachable />
                        <ServerActions info=info />
                        <ServerBody detail=detail />
                    }.into_any())
                }}
            </div>
        </aside>
    }
}

#[component]
fn ServerTop(
    info: Memo<Option<ServerInfo>>,
    state: Signal<String>,
    reachable: Memo<bool>,
) -> impl IntoView {
    let c = ctx();
    let get = move || info.get().unwrap_or_default();
    view! {
        <div class="cell-status">
            <div class="status-line">
                <StateBadge state=state />
                <span class="roles">{move || get().roles.into_iter().map(|r| view! { <span class=format!("role r-{r}")>{r.clone()}</span> }).collect_view()}</span>
                <span class="grow"></span>
                <button class="link small" on:click=move |_| c.go(Route::Cell(get().cell))>{move || format!("Cell {}", get().cell)}</button>
            </div>
            {move || get().state.reason.map(|r| view! { <div class="note warn"><Icon name="info" /><p>{fmt::title(&get().state.state)} ": " {r}</p></div> })}
            {move || (!reachable.get()).then(|| view! { <div class="note split"><Icon name="split" /><p>"Its cell is unreachable from here. Figures are the last known."</p></div> })}
        </div>
    }
}

#[component]
fn ServerActions(info: Memo<Option<ServerInfo>>) -> impl IntoView {
    let c = ctx();
    let get = move || info.get_untracked().unwrap_or_default();
    let quarantined = Memo::new(move |_| {
        info.with(|i| i.as_ref().is_some_and(|i| i.state.state == "quarantined"))
    });
    view! {
        <div class="action-bar" role="group" aria-label="Server actions">
            {move || if quarantined.get() {
                view! { <button class="btn sm" on:click=move |_| c.open(acts::release_server(&get().id))><Icon name="check" />"Release"</button> }.into_any()
            } else {
                view! { <button class="btn sm" on:click=move |_| c.open(acts::quarantine_server(&get().id))><Icon name="lock" />"Quarantine"</button> }.into_any()
            }}
            <button class="btn sm" on:click=move |_| { let i = get(); c.open(acts::set_roles(&i.id, &i.roles)) }><Icon name="edit" />"Roles"</button>
            <button class="btn sm" on:click=move |_| { let i = get(); c.open(acts::set_price(&i.id, i.price.as_ref())) }><Icon name="dollar" />"Price"</button>
            <button class="btn sm" on:click=move |_| { let i = get(); c.open(acts::open_port(json!({ "kind": "server", "server": i.id }), &i.id)) }><Icon name="port" />"Open port"</button>
            <button class="btn sm" on:click=move |_| c.open(acts::drill_kill(&get().id))><Icon name="zap" />"Drill"</button>
            <button class="btn sm danger-ghost" on:click=move |_| c.open(acts::remove_server(&get().id))><Icon name="trash" />"Remove"</button>
        </div>
    }
}

#[component]
fn ServerBody(detail: RwSignal<Load<ServerDetail>>) -> impl IntoView {
    let c = ctx();
    let report =
        Memo::new(move |_| detail.with(|d| d.data.as_ref().and_then(|d| d.row.report.clone())));
    let info = Memo::new(move |_| {
        detail.with(|d| {
            d.data
                .as_ref()
                .map(|d| d.row.info.clone())
                .unwrap_or_default()
        })
    });
    let obs = move || {
        report.with(|r| {
            r.as_ref()
                .map(|r| r.observation.clone())
                .unwrap_or_default()
        })
    };
    let id = Memo::new(move |_| info.with(|i| i.id.clone()));
    let series = |metric: &'static str| {
        let load = fetch_on::<Value>(
            move || {
                Some(format!(
                    "/metrics/node?server={}&metric={metric}&window=1h",
                    api::q(&id.get())
                ))
            },
            Every::Slow,
        );
        Signal::derive(move || load.with(|l| l.data.as_ref().map(points_of).unwrap_or_default()))
    };
    let cpu_pts = series("cpu");
    let mem_pts = series("memory");
    let ports = Signal::derive(move || {
        detail.with(|d| d.data.as_ref().map(|d| d.ports.clone()).unwrap_or_default())
    });
    let alerts = Memo::new(move |_| {
        detail.with(|d| {
            d.data
                .as_ref()
                .map(|d| d.alerts.clone())
                .unwrap_or_default()
        })
    });
    let assignments = Memo::new(move |_| {
        detail.with(|d| {
            d.data
                .as_ref()
                .map(|d| d.row.assignments.clone())
                .unwrap_or_default()
        })
    });
    view! {
        {move || {
            let a = alerts.get();
            (!a.is_empty()).then(|| view! {
                <ul class="alert-list compact">
                    {a.into_iter().map(|a| view! { <crate::ui::shell::AlertRow a=a /> }).collect_view()}
                </ul>
            })
        }}
        <Section title="Load">
            {move || if report.with(|r| r.is_none()) {
                view! { <p class="muted small">"No report from this server yet."</p> }.into_any()
            } else {
                view! {
                    <div class="metric-grid">
                        <div class="metric">
                            <Meter label="CPU" value=Signal::derive(move || obs().cpu_percent as f64) detail=Signal::derive(move || format!(" of {} cores", info.with(|i| i.cpu))) />
                            <Spark points=cpu_pts label="CPU, last hour" max=100.0 />
                        </div>
                        <div class="metric">
                            <Meter label="Memory" value=Signal::derive(move || obs().memory_percent as f64) detail=Signal::derive(move || format!(" of {}", fmt::mem_mb(info.with(|i| i.memory_mb)))) />
                            <Spark points=mem_pts label="Memory, last hour" max=100.0 />
                        </div>
                        <div class="metric">
                            <Meter label="Disk" value=Signal::derive(move || obs().disk_percent as f64) detail=Signal::derive(move || format!(" of {}", fmt::disk_gb(info.with(|i| i.disk_gb)))) />
                        </div>
                        <div class="metric net">
                            <span class="meter-label">"Network"</span>
                            <span class="num"><Icon name="down" />{move || report.with(|r| r.as_ref().map(|r| fmt::bits(r.net_in_bps)).unwrap_or_default())}</span>
                            <span class="num"><Icon name="arrow" />{move || report.with(|r| r.as_ref().map(|r| fmt::bits(r.net_out_bps)).unwrap_or_default())}</span>
                        </div>
                    </div>
                    <p class="muted small">{move || report.with(|r| r.as_ref().map(|r| format!("Reported {} · agent {}", fmt::ago(r.at_ms, c.clock.get()), r.version)).unwrap_or_default())}</p>
                }.into_any()
            }}
        </Section>
        <Section title="Instances" count=Signal::derive(move || report.with(|r| r.as_ref().map(|r| r.instances.len()).unwrap_or(0).to_string()))>
            {move || {
                let list = report.with(|r| r.as_ref().map(|r| r.instances.clone()).unwrap_or_default());
                if list.is_empty() {
                    return view! { <p class="muted small">"No application instances run here."</p> }.into_any();
                }
                view! {
                    <div class="table-wrap">
                        <table class="table compact" aria-label="Instances">
                            <thead><tr>
                                <th scope="col">"Instance"</th><th scope="col">"Version"</th><th scope="col">"Health"</th>
                                <th scope="col" class="r">"Req/s"</th><th scope="col" class="r">"Err/s"</th><th scope="col" class="r">"p95"</th>
                                <th scope="col" class="r">"CPU"</th><th scope="col" class="r">"Mem"</th>
                            </tr></thead>
                            <tbody>
                                {list.into_iter().map(|i| view! {
                                    <tr>
                                        <td><span class="mono">{format!("{}/{}/{}", i.level, i.app, i.component)}</span>{(!i.active).then(|| view! { <span class="muted small">" standby"</span> })}</td>
                                        <td class="mono">{i.version.clone()}</td>
                                        <td>{if i.healthy {
                                            view! { <span class="ok-text"><Icon name="check" />"ok"</span> }.into_any()
                                        } else {
                                            view! { <span class="bad-text"><Icon name="danger" />"failing"</span> }.into_any()
                                        }}</td>
                                        <td class="r num">{fmt::rate(i.requests_per_s as f64)}</td>
                                        <td class="r num" class:bad-text={i.errors_per_s > 0.5}>{fmt::rate(i.errors_per_s as f64)}</td>
                                        <td class="r num">{fmt::ms(i.p95_ms as f64)}</td>
                                        <td class="r num">{format!("{:.0}%", i.cpu_percent)}</td>
                                        <td class="r num">{fmt::mem_mb(i.memory_mb)}</td>
                                    </tr>
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                }.into_any()
            }}
        </Section>
        <Section title="Top processes">
            {move || {
                let list = report.with(|r| r.as_ref().map(|r| r.top.clone()).unwrap_or_default());
                if list.is_empty() {
                    return view! { <p class="muted small">"Nothing reported."</p> }.into_any();
                }
                view! {
                    <ul class="rows dense">
                        {list.into_iter().map(|p| view! {
                            <li class="row">
                                <span class="mono muted">{p.pid}</span>
                                <span class="mono strong ellipsis">{p.name.clone()}</span>
                                <span class="grow"></span>
                                <span class="num">{format!("{:.1}% CPU", p.cpu_percent)}</span>
                                <span class="num muted">{fmt::mem_mb(p.memory_mb)}</span>
                            </li>
                        }).collect_view()}
                    </ul>
                }.into_any()
            }}
        </Section>
        <Section title="Recent errors">
            {move || {
                let list = report.with(|r| r.as_ref().map(|r| r.errors.clone()).unwrap_or_default());
                if list.is_empty() {
                    return view! { <p class="muted small"><Icon name="check" />" No errors in the last report."</p> }.into_any();
                }
                view! { <ul class="errors">{list.into_iter().map(|e| view! { <li class="mono">{e}</li> }).collect_view()}</ul> }.into_any()
            }}
            <button class="btn sm ghost" on:click=move |_| { crate::ui::logs::preset(Some(id.get_untracked()), None); c.go(Route::Logs); }>
                <Icon name="logs" />"Logs of this server"
            </button>
        </Section>
        <Section title="Clock">
            {move || report.with(|r| r.as_ref().map(|r| r.clock.clone())).map(|k| {
                let st = k.state.state.clone();
                let tone = match st.as_str() { "ok" | "synced" => "healthy", "" => "unknown", _ => "danger" };
                view! {
                    <dl class="kvs">
                        <Kv k="State"><span class=format!("badge s-{tone}")><Icon name=status_icon(tone) />{fmt::title(&fmt::words(&st))}</span>{k.state.step.clone().map(|s| view! { <span class="muted small">{format!(" · {}", fmt::words(&s))}</span> })}</Kv>
                        <Kv k="Offset"><span class="num">{format!("{:+} ms", k.offset_ms)}</span></Kv>
                        <Kv k="Source">{k.source.clone()}</Kv>
                    </dl>
                }
            })}
        </Section>
        <ServerServicesSection report=report />
        <ServerLatency id=id />
        <Section title="Placements" count=Signal::derive(move || assignments.with(|a| a.len().to_string()))>
            {move || {
                let list = assignments.get();
                if list.is_empty() {
                    return view! { <p class="muted small">"Nothing is placed here."</p> }.into_any();
                }
                view! { <ul class="rows dense">{list.into_iter().map(|a| view! {
                    <li class="row"><Icon name="box" /><span class="mono">{format!("{}/{}/{}", a.level, a.app, a.component)}</span><span class="grow"></span><span class="muted small">{format!("slot {}", a.slot)}</span></li>
                }).collect_view()}</ul> }.into_any()
            }}
        </Section>
        <Section title="Ports">
            <PortList ports=ports />
        </Section>
        <Section title="Machine">
            {move || {
                let i = info.get();
                view! {
                    <dl class="kvs">
                        <Kv k="Hardware">{format!("{} cores · {} · {}", i.cpu, fmt::mem_mb(i.memory_mb), fmt::disk_gb(i.disk_gb))}</Kv>
                        <Kv k="System">{i.os.clone()}</Kv>
                        <Kv k="Address"><span class="mono">{i.address.clone()}</span></Kv>
                        <Kv k="Price">{match &i.price { Some(p) => format!("{} per month", fmt::money(p)), None => "not set".to_string() }}</Kv>
                        <Kv k="Joined">{fmt::stamp(i.joined.wall_ms, c.clock.get())}</Kv>
                        <Kv k="Key"><span class="mono ellipsis" title=i.public_key.clone()>{i.public_key.chars().take(20).collect::<String>()}"…"</span></Kv>
                    </dl>
                }
            }}
        </Section>
    }
}

#[component]
fn ServerServicesSection(report: Memo<Option<ServerReport>>) -> impl IntoView {
    let list = Memo::new(move |_| {
        report.with(|r| r.as_ref().map(|r| r.services.clone()).unwrap_or_default())
    });
    view! {
        <Section title="Services" count=Signal::derive(move || list.with(|l| l.len().to_string()))>
            {move || {
                let l = list.get();
                if l.is_empty() {
                    return view! { <p class="muted small">"This server reports no data services."</p> }.into_any();
                }
                view! {
                    <ul class="rows dense">
                        {l.into_iter().map(|x| view! {
                            <li class="row" title=x.detail.clone()>
                                {health_dot(x.healthy, if x.healthy { "healthy" } else { "unhealthy" })}
                                <span class="mono">{x.name.clone()}</span>
                                {(!x.role.is_empty()).then(|| view! { <span class="chip">{x.role.clone()}</span> })}
                                <span class="grow"></span>
                                <span class="muted small ellipsis">{x.detail.clone()}</span>
                            </li>
                        }).collect_view()}
                    </ul>
                }.into_any()
            }}
        </Section>
    }
}

#[component]
fn ServerLatency(id: Memo<String>) -> impl IntoView {
    let c = ctx();
    let mesh = fetch_on::<Latency>(|| Some("/latency".into()), Every::Slow);
    let rows = Memo::new(move |_| {
        let me = id.get();
        mesh.with(|l| {
            l.data.as_ref().map(|m| {
                let mut peers: std::collections::BTreeMap<String, (Option<f64>, Option<f64>)> =
                    std::collections::BTreeMap::new();
                for x in &m.servers {
                    if x.from == me && x.to != me {
                        peers.entry(x.to.clone()).or_default().0 = Some(x.rtt_ms);
                    } else if x.to == me && x.from != me {
                        peers.entry(x.from.clone()).or_default().1 = Some(x.rtt_ms);
                    }
                }
                let mut v: Vec<(String, Option<f64>, Option<f64>)> =
                    peers.into_iter().map(|(k, (a, b))| (k, a, b)).collect();
                v.sort_by(|a, b| {
                    a.1.or(a.2)
                        .unwrap_or(f64::MAX)
                        .partial_cmp(&b.1.or(b.2).unwrap_or(f64::MAX))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                v
            })
        })
    });
    view! {
        <Section title="Latency to peers" count=Signal::derive(move || rows.with(|r| r.as_ref().map(|r| r.len()).unwrap_or(0).to_string()))>
            {move || match rows.get() {
                None => mesh.with(|l| match &l.err {
                    Some(e) => view! { <ErrorNote err=e.clone() /> }.into_any(),
                    None => view! { <Skeleton lines=3 /> }.into_any(),
                }),
                Some(v) if v.is_empty() => view! { <p class="muted small">"No measurements to or from this server. The panel only sees reports from its own cell."</p> }.into_any(),
                Some(v) => {
                    let max = v.iter().filter_map(|x| x.1.or(x.2)).fold(1.0f64, f64::max);
                    view! {
                        <ul class="lat-list" aria-label="Round trip to other servers">
                            {v.into_iter().map(|(peer, out, back)| {
                                let p2 = peer.clone();
                                let val = out.or(back);
                                let tip = format!("{} from here, {} from {}", out.map(fmt::ms).unwrap_or_else(|| "no data".into()), back.map(fmt::ms).unwrap_or_else(|| "no data".into()), peer);
                                view! {
                                    <li>
                                        <button class="lat-row" title=tip on:click=move |_| c.go(Route::Server(p2.clone()))>
                                            <span class="lat-name mono">{peer.clone()}</span>
                                            <span class="lat-bar" aria-hidden="true"><span class:none=val.is_none() style:width=format!("{:.1}%", val.map(|b| (b / max * 100.0).max(3.0)).unwrap_or(100.0))></span></span>
                                            <span class="lat-ms num">{val.map(fmt::ms).unwrap_or_else(|| "no answer".into())}</span>
                                            <span class="lat-km muted small num">{match (out, back) { (Some(_), Some(b)) => format!("back {}", fmt::ms(b)), _ => String::new() }}</span>
                                        </button>
                                    </li>
                                }
                            }).collect_view()}
                        </ul>
                    }.into_any()
                }
            }}
        </Section>
    }
}
