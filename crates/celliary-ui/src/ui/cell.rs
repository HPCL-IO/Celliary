use crate::api;
use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::parts::*;
use leptos::prelude::*;
use serde_json::json;

#[component]
pub fn CellPanel(id: String) -> impl IntoView {
    let c = ctx();
    let id_path = id.clone();
    let detail = fetch_on::<CellDetail>(
        move || Some(format!("/cells/{}", api::q(&id_path))),
        Every::Pulse,
    );
    let id_card = id.clone();
    let card = Memo::new(move |_| {
        c.overview.with(|o| {
            o.as_ref()
                .and_then(|o| o.cells.iter().find(|x| x.id == id_card).cloned())
        })
    });
    let loaded = Memo::new(move |_| c.overview.with(|o| o.is_some()));
    let title = Signal::derive(move || {
        card.with(|x| {
            x.as_ref()
                .map(|x| x.name.clone())
                .unwrap_or_else(|| "Cell".into())
        })
    });
    let sub = Signal::derive(move || {
        card.with(|x| {
            x.as_ref()
                .map(|x| format!("{} · zone {} · {}", x.id, x.zone, x.city))
                .unwrap_or_default()
        })
    });
    let tone = Signal::derive(move || {
        card.with(|x| {
            x.as_ref()
                .map(|x| {
                    if x.reachable {
                        x.status.clone()
                    } else {
                        "unknown".into()
                    }
                })
                .unwrap_or_default()
        })
    });
    let icon = Signal::derive(move || {
        card.with(|x| {
            x.as_ref()
                .map(|x| {
                    if x.reachable {
                        status_icon(&x.status).to_string()
                    } else {
                        "split".into()
                    }
                })
                .unwrap_or_else(|| "hex".into())
        })
    });
    let id_missing = id.clone();
    view! {
        <aside class="drawer" aria-labelledby="drawer-title">
            <DrawerHead title=title sub=sub icon=icon tone=tone />
            <div class="drawer-scroll">
                {move || {
                    if card.with(|x| x.is_none()) {
                        return if loaded.get() {
                            view! { <Empty title="No such cell" text=format!("The comb has no cell {}.", id_missing) icon="hex" /> }.into_any()
                        } else {
                            view! { <Skeleton lines=6 /> }.into_any()
                        };
                    }
                    view! {
                        <CellStatus card=card />
                        <CellActions card=card />
                        <CellBody card=card detail=detail />
                    }.into_any()
                }}
            </div>
        </aside>
    }
}

#[component]
fn CellStatus(card: Memo<Option<CellCard>>) -> impl IntoView {
    let c = ctx();
    let get = move || card.get().unwrap_or_default();
    let unreachable_since = Memo::new(move |_| {
        let id = card.with(|x| x.as_ref().map(|x| x.id.clone()))?;
        c.overview.with(|o| {
            o.as_ref().and_then(|o| {
                o.split
                    .unreachable
                    .iter()
                    .find(|u| u.cell == id)
                    .map(|u| u.since_ms)
            })
        })
    });
    view! {
        <div class="cell-status">
            <div class="status-line">
                <Badge status=Signal::derive(move || get().status) />
                {move || get().quarantined.map(|_| view! { <Chip text="Quarantined" tone="danger" icon="lock" /> })}
                {move || get().served_by.map(|g| view! { <Chip text=format!("Served by {g}") tone="accent" icon="shield" /> })}
                <span class="grow"></span>
                <span class="muted small num">{move || format!("{} of {} servers up", get().servers_up, get().servers_total)}</span>
            </div>
            {move || unreachable_since.get().map(|since| view! {
                <div class="note split" role="status">
                    <Icon name="split" />
                    <p>
                        {match since {
                            Some(t) => format!("Unreachable from here since {} ({}). ", fmt::clock(t), fmt::ago(t, c.clock.get())),
                            None => "Not reached from here yet. ".to_string(),
                        }}
                        "What you see is the last known state."
                    </p>
                </div>
            })}
            {move || get().quarantined.map(|r| view! {
                <div class="note warn"><Icon name="lock" /><p>"Quarantined: " {r} ". New copies are not placed here."</p></div>
            })}
            {move || {
                let reasons = get().reasons;
                (!reasons.is_empty()).then(|| view! {
                    <ul class="reasons" aria-label="Why">
                        {reasons.into_iter().map(|r| view! { <li><Icon name="chevron" />{r.text}</li> }).collect_view()}
                    </ul>
                })
            }}
            <Meter label="Capacity in use" value=Signal::derive(move || get().capacity_percent as f64) />
        </div>
    }
}

fn request_setup(cell: &str) -> bool {
    use wasm_bindgen::JsCast;
    let Some(window) = web_sys::window() else {
        return false;
    };
    if window.location().hostname().ok().as_deref() != Some("127.0.0.1") {
        return false;
    }
    let Some(port) = window
        .location()
        .search()
        .ok()
        .and_then(|s| s.strip_prefix("?setup=")?.parse::<u16>().ok())
    else {
        return false;
    };
    let Some(parent) = window.opener().ok().and_then(|v| {
        (!v.is_null() && !v.is_undefined()).then(|| v.unchecked_into::<web_sys::Window>())
    }) else {
        return false;
    };
    if parent.closed().unwrap_or(true) {
        return false;
    }
    let target = format!("http://127.0.0.1:{port}");
    if parent
        .post_message(&format!("celliary:join:{cell}").into(), &target)
        .is_err()
    {
        return false;
    }
    let _ = parent.focus();
    true
}

#[component]
fn CellActions(card: Memo<Option<CellCard>>) -> impl IntoView {
    let c = ctx();
    let get = move || card.get_untracked().unwrap_or_default();
    let spare = move || {
        let id = get().id;
        c.state.with_untracked(|s| {
            s.as_ref()
                .and_then(|s| s.cells.get(&id))
                .map(|x| x.spare_rule)
                .unwrap_or(1)
        })
    };
    let pick = move |_| {
        let cc = get();
        c.pick.set(Some(Pick {
            cell: cc.id.clone(),
            guardians: cc.guardians.clone(),
        }));
        c.go(Route::Map);
    };
    let failover = move |_| {
        let cc = get();
        let choices: Vec<(String, String)> = cc
            .guardians
            .iter()
            .map(|g| {
                let st = c.cell(&g.cell).map(|x| x.status).unwrap_or_default();
                (g.cell.clone(), format!("{} ({}, {})", g.cell, g.mode, st))
            })
            .collect();
        let best = cc
            .guardians
            .iter()
            .find(|g| g.mode == "hot")
            .or(cc.guardians.first())
            .map(|g| g.cell.clone())
            .unwrap_or_default();
        c.open(acts::failover(&cc.id, choices, &best));
    };
    let lost = Memo::new(move |_| {
        card.with(|x| {
            x.as_ref()
                .is_some_and(|x| x.status == "outage" || !x.reachable)
                && x.as_ref().is_some_and(|x| x.served_by.is_none())
        })
    });
    let setup = RwSignal::new(false);
    let quarantined =
        Memo::new(move |_| card.with(|x| x.as_ref().is_some_and(|x| x.quarantined.is_some())));
    view! {
        <div class="action-bar" role="group" aria-label="Cell actions">
            <Show when=move || lost.get()>
                <button class="btn danger sm" on:click=failover><Icon name="shield" />"Fail over to a guardian"</button>
            </Show>
            <button class="btn sm" on:click=move |_| { setup.set(!request_setup(&get().id) && !setup.get_untracked()); }><Icon name="plus" />"Add server"</button>
            <button class="btn sm" on:click=pick><Icon name="shield" />"Guardians"</button>
            {move || if quarantined.get() {
                view! { <button class="btn sm" on:click=move |_| c.open(acts::release_cell(&get().id))><Icon name="check" />"Release"</button> }.into_any()
            } else {
                view! { <button class="btn sm" on:click=move |_| c.open(acts::quarantine_cell(&get().id))><Icon name="lock" />"Quarantine"</button> }.into_any()
            }}
            <button class="btn sm" on:click=move |_| c.open(acts::spare_rule(&get().id, spare()))><Icon name="server" />"Spare rule"</button>
            <button class="btn sm" on:click=move |_| { let id = get().id; c.open(acts::open_port(json!({ "kind": "cell", "cell": id }), &format!("cell {id}"))) }><Icon name="port" />"Open port"</button>
            <button class="btn sm" on:click=move |_| {
                let st = c.state.get_untracked().unwrap_or_default();
                c.open(acts::drill_any(&st, Some(&get().id)))
            }><Icon name="zap" />"Drill"</button>
            <Show when=move || setup.get()>
                <div class="small">
                    <p>"Open Celliary Setup on your operator computer, connect this voter and select Add server. Use the desktop launcher or run " <code>"celliary setup"</code> "."</p>
                    <p>"Target cell " <code>{move || get().id}</code> ". SSH credentials stay on the operator computer."</p>
                </div>
            </Show>
        </div>
    }
}

#[component]
fn CellBody(card: Memo<Option<CellCard>>, detail: RwSignal<Load<CellDetail>>) -> impl IntoView {
    let c = ctx();
    let sites =
        Memo::new(move |_| card.with(|x| x.as_ref().map(|x| x.sites.clone()).unwrap_or_default()));
    let rows = Memo::new(move |_| {
        detail.with(|d| {
            d.data
                .as_ref()
                .map(|d| d.servers.clone())
                .unwrap_or_default()
        })
    });
    let reachable = Memo::new(move |_| card.with(|x| x.as_ref().is_some_and(|x| x.reachable)));
    let unplaced = Memo::new(move |_| {
        detail.with(|d| {
            d.data
                .as_ref()
                .map(|d| d.unplaced.clone())
                .unwrap_or_default()
        })
    });
    let ports = Signal::derive(move || {
        detail.with(|d| d.data.as_ref().map(|d| d.ports.clone()).unwrap_or_default())
    });
    let guardian_of = Memo::new(move |_| {
        detail.with(|d| {
            d.data
                .as_ref()
                .map(|d| d.guardian_of.clone())
                .unwrap_or_default()
        })
    });
    let costs = Memo::new(move |_| {
        detail.with(|d| d.data.as_ref().map(|d| d.costs.clone()).unwrap_or_default())
    });
    let server_cost =
        Memo::new(move |_| sum_money(rows.get().into_iter().filter_map(|r| r.info.price)));
    let unpriced =
        Memo::new(move |_| rows.with(|r| r.iter().filter(|r| r.info.price.is_none()).count()));
    view! {
        {move || detail.with(|d| d.err.clone()).map(|e| view! { <ErrorNote err=e /> })}
        <Section title="Sites and servers" count=Signal::derive(move || rows.with(|r| r.len().to_string()))>
            {move || {
                if detail.with(|d| d.busy && d.data.is_none()) {
                    return view! { <Skeleton lines=5 /> }.into_any();
                }
                view! {
                    <div class="sites">
                        <For each=move || sites.get() key=|s| s.id.clone() let:site>
                            <SiteBlock site=site rows=rows reachable=reachable />
                        </For>
                    </div>
                }.into_any()
            }}
        </Section>
        <Section title="Guardians" count=Signal::derive(move || card.with(|x| x.as_ref().map(|x| x.guardians.len()).unwrap_or(0).to_string()))>
            {move || {
                let cc = card.get().unwrap_or_default();
                if cc.guardians.is_empty() {
                    return view! { <p class="muted small">"No guardians: a lost cell's data has no copy elsewhere."</p> }.into_any();
                }
                view! {
                    <ul class="rows">
                        {cc.guardians.iter().map(|g| {
                            let other = c.cell(&g.cell);
                            let km = other.as_ref().map(|o| cc.geo.km(&o.geo));
                            let status = other.as_ref().map(|o| o.status.clone()).unwrap_or_default();
                            let id = g.cell.clone();
                            view! {
                                <li class="row clickable">
                                    <button class="row-btn" on:click=move |_| c.go(Route::Cell(id.clone()))>
                                        <span class=format!("dot s-{status}") aria-hidden="true"></span>
                                        <span class="strong">{g.cell.clone()}</span>
                                        <span class="sr">{format!(", {status}")}</span>
                                        <Chip text=g.mode.clone() tone=if g.mode == "hot" { "accent" } else { "" } />
                                        <span class="grow"></span>
                                        <span class="muted num">{km.map(|k| format!("{k:.0} km")).unwrap_or_default()}</span>
                                    </button>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                }.into_any()
            }}
            {move || {
                let list = guardian_of.get();
                (!list.is_empty()).then(|| view! { <p class="muted small">"Keeps copies for: " {list.join(", ")}</p> })
            }}
        </Section>
        <CellLatency card=card />
        {move || {
            let list = unplaced.get();
            (!list.is_empty()).then(|| view! {
                <Section title="Copies without a place" count=Signal::derive(move || unplaced.with(|u| u.iter().map(|x| x.missing).sum::<u32>().to_string()))>
                    <ul class="rows">
                        {list.into_iter().map(|u| view! {
                            <li class="row">
                                <Icon name="danger" class="t-danger" />
                                <span class="mono">{format!("{}/{}/{}", u.level, u.app, u.component)}</span>
                                <span class="grow"></span>
                                <span class="muted">{fmt::plural(u.missing as u64, "copy missing", "copies missing")}</span>
                            </li>
                        }).collect_view()}
                    </ul>
                    <p class="muted small">"Add servers or free capacity; Celliary places them as soon as it can."</p>
                </Section>
            })
        }}
        <Section title="Ports">
            <PortList ports=ports show_target=true />
        </Section>
        <Section title="Costs per month">
            <dl class="kvs">
                <Kv k="Servers">{move || fmt::monies(&server_cost.get())}{move || (unpriced.get() > 0).then(|| view! { <span class="muted small">{format!(" · {} without a price", unpriced.get())}</span> })}</Kv>
                {move || costs.get().into_iter().map(|i| view! { <Kv k=i.name.clone()>{fmt::money(&i.monthly)}</Kv> }).collect_view()}
            </dl>
            <button class="btn sm ghost" on:click=move |_| {
                let st = c.state.get_untracked().unwrap_or_default();
                let id = card.get_untracked().map(|x| x.id).unwrap_or_default();
                c.open(acts::cost_set(&st, None, Some(&id)));
            }><Icon name="plus" />"Add a cost item"</button>
        </Section>
    }
}

#[component]
fn SiteBlock(site: Site, rows: Memo<Vec<ServerRow>>, reachable: Memo<bool>) -> impl IntoView {
    let sid = site.id.clone();
    let sid2 = site.id.clone();
    let ids = Memo::new(move |_| {
        rows.with(|r| {
            r.iter()
                .filter(|x| x.info.site == sid)
                .map(|x| x.info.id.clone())
                .collect::<Vec<_>>()
        })
    });
    let down = Memo::new(move |_| {
        rows.with(|r| {
            let list: Vec<&ServerRow> = r.iter().filter(|x| x.info.site == sid2).collect();
            !list.is_empty() && list.iter().all(|x| x.info.state.state != "active")
        })
    });
    view! {
        <div class="site" class:down=move || down.get()>
            <div class="site-head">
                <Icon name="pin" />
                <span class="strong">{site.name.clone()}</span>
                <span class="muted small">{format!("{} · {}", site.id, site.city)}</span>
                <span class="grow"></span>
                {move || down.get().then(|| view! { <Chip text="Down" tone="outage" icon="outage" /> })}
            </div>
            <ul class="servers">
                <For each=move || ids.get() key=|id| id.clone() let:id>
                    <ServerLine id=id rows=rows reachable=reachable />
                </For>
                {move || ids.with(|i| i.is_empty()).then(|| view! { <li class="muted small">"No servers at this site."</li> })}
            </ul>
        </div>
    }
}

#[component]
fn ServerLine(id: String, rows: Memo<Vec<ServerRow>>, reachable: Memo<bool>) -> impl IntoView {
    let c = ctx();
    let id2 = id.clone();
    let row = Memo::new(move |_| rows.with(|r| r.iter().find(|x| x.info.id == id2).cloned()));
    let state = Signal::derive(move || {
        if reachable.get() {
            row.with(|r| {
                r.as_ref()
                    .map(|r| r.info.state.state.clone())
                    .unwrap_or_default()
            })
        } else {
            "unknown".into()
        }
    });
    let obs = move || {
        row.with(|r| {
            r.as_ref()
                .and_then(|r| r.report.as_ref().map(|x| x.observation.clone()))
        })
    };
    let roles = Memo::new(move |_| {
        row.with(|r| r.as_ref().map(|r| r.info.roles.clone()).unwrap_or_default())
    });
    let id3 = id.clone();
    view! {
        <li class="server-line">
            <button class="row-btn" on:click=move |_| c.go(Route::Server(id3.clone())) aria-label=move || format!("Server {}, {}, roles {}", id, state.get(), roles.get().join(", "))>
                <span class="mono strong srv-id">{id.clone()}</span>
                <StateBadge state=state />
                <span class="roles">{move || roles.get().into_iter().map(|r| view! { <span class=format!("role r-{r}")>{r.clone()}</span> }).collect_view()}</span>
                <span class="grow"></span>
                {move || obs().map(|o| view! {
                    <span class="minis">
                        <Mini label="CPU" value=o.cpu_percent as f64 />
                        <Mini label="Memory" value=o.memory_percent as f64 />
                        <Mini label="Disk" value=o.disk_percent as f64 />
                    </span>
                })}
                <Icon name="chevron" class="row-chevron" />
            </button>
        </li>
    }
}

type LatRow = (String, Option<f64>, Option<f64>, Option<f64>, f64);

#[component]
fn CellLatency(card: Memo<Option<CellCard>>) -> impl IntoView {
    let c = ctx();
    let mesh = fetch_on::<Latency>(|| Some("/latency".into()), Every::Slow);
    let rows = Memo::new(move |_| {
        let Some(me) = card.get() else {
            return (Vec::new(), Vec::new(), false);
        };
        mesh.with(|l| {
            let Some(m) = &l.data else {
                return (Vec::new(), Vec::new(), false);
            };
            let mut out: Vec<LatRow> = Vec::new();
            let others: Vec<CellCard> = c
                .overview
                .with_untracked(|o| o.as_ref().map(|o| o.cells.clone()).unwrap_or_default())
                .into_iter()
                .filter(|x| x.id != me.id)
                .collect();
            for o in &others {
                let to = m
                    .directed
                    .iter()
                    .find(|d| d.from == me.id && d.to == o.id)
                    .map(|d| d.rtt_ms);
                let from = m
                    .directed
                    .iter()
                    .find(|d| d.from == o.id && d.to == me.id)
                    .map(|d| d.rtt_ms);
                let both = m
                    .cells
                    .iter()
                    .find(|d| {
                        (d.from == me.id && d.to == o.id) || (d.from == o.id && d.to == me.id)
                    })
                    .map(|d| d.rtt_ms);
                out.push((o.id.clone(), to, from, both, me.geo.km(&o.geo)));
            }
            out.sort_by(|a, b| {
                a.3.unwrap_or(f64::MAX)
                    .partial_cmp(&b.3.unwrap_or(f64::MAX))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            (out, m.missing.clone(), true)
        })
    });
    view! {
        <Section title="Latency" count=Signal::derive(move || rows.with(|r| r.0.iter().filter(|x| x.3.is_some()).count().to_string()))>
            {move || {
                let (list, missing, ready) = rows.get();
                if !ready {
                    return mesh.with(|l| match &l.err {
                        Some(e) => view! { <ErrorNote err=e.clone() /> }.into_any(),
                        None => view! { <Skeleton lines=3 /> }.into_any(),
                    });
                }
                if list.is_empty() {
                    return view! { <p class="muted small">"There is no other cell to measure."</p> }.into_any();
                }
                let max = list.iter().filter_map(|x| x.3).fold(1.0f64, f64::max);
                view! {
                    <ul class="lat-list" aria-label="Round trip to other cells">
                        {list.into_iter().map(|(id, to, from, both, km)| {
                            let id2 = id.clone();
                            let skew = match (to, from) {
                                (Some(a), Some(b)) if (a - b).abs() > 15.0 && (a - b).abs() > a.min(b) * 0.25 => Some(format!("{} out, {} back", fmt::ms(a), fmt::ms(b))),
                                _ => None,
                            };
                            let tip = format!("{}: {} measured from here, {} measured from there", id, to.map(fmt::ms).unwrap_or_else(|| "no data".into()), from.map(fmt::ms).unwrap_or_else(|| "no data".into()));
                            view! {
                                <li>
                                    <button class="lat-row" title=tip on:click=move |_| c.go(Route::Cell(id2.clone()))>
                                        <span class="lat-name strong">{id.clone()}</span>
                                        <span class="lat-bar" aria-hidden="true"><span class:none=both.is_none() style:width=format!("{:.1}%", both.map(|b| (b / max * 100.0).max(3.0)).unwrap_or(100.0))></span></span>
                                        <span class="lat-ms num">{both.map(fmt::ms).unwrap_or_else(|| "no answer".into())}</span>
                                        <span class="lat-km muted small num">{format!("{km:.0} km")}</span>
                                    </button>
                                    {skew.map(|t| view! { <span class="lat-skew small" title="The two directions differ">{t}</span> })}
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                    {(!missing.is_empty()).then(|| view! { <p class="muted small">{format!("No reports from {}, so their own measurements are missing.", missing.join(", "))}</p> })}
                }.into_any()
            }}
        </Section>
    }
}
