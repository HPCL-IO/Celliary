use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::parts::*;
use crate::ui::shell::Page;
use leptos::prelude::*;

mod private;

const NET_KINDS: &[&str] = &[
    "ziti_enrolled",
    "server_join",
    "server_remove",
    "server_dead",
    "cell_create",
    "app_deploy",
    "app_remove",
    "level_create",
    "level_remove",
    "admin_grant",
    "admin_revoke",
];
const TUNNEL_KINDS: &[&str] = &[
    "tunnel_set",
    "wg_key_set",
    "server_join",
    "server_remove",
    "server_dead",
];

pub fn class_label(c: &str) -> String {
    match c {
        "etcd" => "etcd".into(),
        "postgres_sync" => "PostgreSQL sync".into(),
        "iggy" => "Iggy".into(),
        "media" => "Media".into(),
        "pinned" => "Pinned".into(),
        o => fmt::title(&fmt::words(o)),
    }
}

fn tunnel_health(t: &NetTunnel) -> &'static str {
    if t.ends.iter().any(|e| e.reported && !e.healthy) {
        "danger"
    } else if !t.ends.is_empty() && t.ends.iter().all(|e| e.reported && e.healthy) {
        "healthy"
    } else {
        "unknown"
    }
}

#[component]
pub fn NetworkPage() -> impl IntoView {
    let status = fetch_on::<NetStatus>(|| Some("/net/status".into()), Every::SlowOr(NET_KINDS));
    let managed = Memo::new(move |_| {
        status.with(|s| {
            s.err.is_none() && s.data.as_ref().is_some_and(|d| d.private_network.is_none())
        })
    });
    move || {
        if managed.get() {
            view! { <ManagedNetwork status=status /> }.into_any()
        } else {
            view! { <private::PrivatePage status=status /> }.into_any()
        }
    }
}

#[component]
fn ManagedNetwork(status: RwSignal<Load<NetStatus>>) -> impl IntoView {
    let c = ctx();
    let tunnels =
        fetch_on::<Vec<NetTunnel>>(|| Some("/net/tunnels".into()), Every::SlowOr(TUNNEL_KINDS));
    let tab = routed_tab(Route::Network, "ziti");
    let n_tunnels = move || {
        tunnels.with(|t| {
            t.data
                .as_ref()
                .map(|d| format!("WireGuard tunnels ({})", d.len()))
                .unwrap_or_else(|| "WireGuard tunnels".into())
        })
    };
    view! {
        <Page
            title="Network"
            sub="OpenZiti carries traffic between servers and admin devices. WireGuard tunnels carry the busiest pairs of servers directly."
            actions=ViewFn::from(move || view! {
                <button class="btn sm primary" on:click=move |_| c.open(acts::device_token())><Icon name="key" />"Enrol a device"</button>
            })
        >
            {move || tunnels.with(|t| {
                if let Some(e) = &t.err {
                    view! { <ErrorNote err=e.clone() what="Tunnel reports are unavailable." /> }.into_any()
                } else if t.data.is_none() {
                    view! { <Skeleton lines=1 /> }.into_any()
                } else {
                    view! { <NetKpis status=status tunnels=tunnels /> }.into_any()
                }
            })}
            <Tabs label="Network" tabs=vec![("ziti", "OpenZiti".to_string()), ("tunnels", n_tunnels())] active=tab />
            {move || match tab.get() {
                "tunnels" => view! { <TunnelsView tunnels=tunnels /> }.into_any(),
                _ => view! { <ZitiView status=status /> }.into_any(),
            }}
        </Page>
    }
}

#[component]
fn NetKpis(
    status: RwSignal<Load<NetStatus>>,
    tunnels: RwSignal<Load<Vec<NetTunnel>>>,
) -> impl IntoView {
    let pair = move |f: fn(&NetStatus) -> (usize, usize)| {
        status.with(|s| s.data.as_ref().map(f).unwrap_or((0, 0)))
    };
    let ctl = move || {
        pair(|s| {
            (
                s.controllers.iter().filter(|x| x.online).count(),
                s.controllers.len(),
            )
        })
    };
    let rtr = move || {
        pair(|s| {
            (
                s.routers.iter().filter(|x| x.online).count(),
                s.routers.len(),
            )
        })
    };
    let ids = move || {
        pair(|s| {
            (
                s.identities.iter().filter(|x| x.enrolled).count(),
                s.identities.len(),
            )
        })
    };
    let devices = move || {
        status.with(|s| {
            s.data
                .as_ref()
                .map(|d| d.identities.iter().filter(|i| i.device).count())
                .unwrap_or(0)
        })
    };
    let tun = move || {
        tunnels.with(|t| {
            t.data
                .as_ref()
                .map(|d| {
                    (
                        d.iter().filter(|x| tunnel_health(x) == "healthy").count(),
                        d.len(),
                    )
                })
                .unwrap_or((0, 0))
        })
    };
    let tone = |(a, b): (usize, usize)| {
        if a < b {
            "warn".to_string()
        } else {
            String::new()
        }
    };
    let leader = move || {
        status.with(|s| {
            s.data
                .as_ref()
                .and_then(|d| {
                    d.cluster
                        .iter()
                        .find(|m| m.leader)
                        .map(|m| format!("Leader {}", m.id))
                })
                .unwrap_or_else(|| "No leader known".into())
        })
    };
    view! {
        <div class="kpis four">
            <Kpi label="Controllers" icon="network" value=Signal::derive(move || { let (a, b) = ctl(); format!("{a} of {b}") }) sub=Signal::derive(leader) tone=Signal::derive(move || tone(ctl())) />
            <Kpi label="Edge routers" icon="server" value=Signal::derive(move || { let (a, b) = rtr(); format!("{a} of {b}") }) sub=Signal::derive(|| "online".to_string()) tone=Signal::derive(move || tone(rtr())) />
            <Kpi label="Identities" icon="users" value=Signal::derive(move || { let (a, b) = ids(); format!("{a} of {b}") }) sub=Signal::derive(move || format!("enrolled · {}", fmt::plural(devices() as u64, "device", "devices"))) />
            <Kpi label="Tunnels" icon="tunnel" value=Signal::derive(move || { let (a, b) = tun(); format!("{a} of {b}") }) sub=Signal::derive(|| "healthy on both ends".to_string()) tone=Signal::derive(move || tone(tun())) />
        </div>
    }
}

#[component]
fn ZitiView(status: RwSignal<Load<NetStatus>>) -> impl IntoView {
    let c = ctx();
    let query = RwSignal::new(String::new());
    let devices_only = RwSignal::new(false);
    move || {
        status.with(|l| {
            loaded(l, "This panel cannot reach the network duty of its server.", |s| {
                let now = c.clock.get_untracked();
                let enrolled: std::collections::BTreeSet<String> = s.enrolled_servers.iter().cloned().collect();
                let missing: Vec<String> = c.state.with_untracked(|st| {
                    st.as_ref()
                        .map(|st| {
                            st.live_servers()
                                .filter(|x| x.state.state != "dead" && !enrolled.contains(&x.id))
                                .map(|x| x.id.clone())
                                .collect()
                        })
                        .unwrap_or_default()
                });
                let idents = s.identities.clone();
                view! {
                    {s.simulated.then(|| view! {
                        <div class="note info"><Icon name="info" /><p>"Simulated network: this comb runs without OpenZiti. The panel shows what the network duty would manage."</p></div>
                    })}
                    {(!s.errors.is_empty()).then(|| view! {
                        <div class="note bad" role="alert"><Icon name="danger" /><div><p class="strong">"The network duty reports problems"</p><ul class="plain">{s.errors.iter().map(|e| view! { <li>{e.clone()}</li> }).collect_view()}</ul></div></div>
                    })}
                    {(!missing.is_empty()).then(|| view! {
                        <div class="note warn"><Icon name="danger" /><p>{format!("{} not enrolled in OpenZiti yet: ", fmt::plural(missing.len() as u64, "server is", "servers are"))}<span class="mono">{missing.join(", ")}</span></p></div>
                    })}
                    <div class="grid-2">
                        <section class="card">
                            <header class="card-head">
                                <Icon name="network" />
                                <h2>"Controllers"</h2>
                                <span class="count">{s.controllers.len()}</span>
                                <span class="grow"></span>
                                {s.applier.clone().map(|a| view! { <span class="muted small">"Managed from " <ServerLink id=a /></span> })}
                            </header>
                            {if s.controllers.is_empty() {
                                view! { <p class="muted">"No controller answers."</p> }.into_any()
                            } else {
                                view! {
                                    <ul class="rows dense">
                                        {s.controllers.iter().map(|x| view! {
                                            <li class="row">
                                                {health_dot(x.online, if x.online { "online" } else { "offline" })}
                                                <span class="strong">{x.name.clone()}</span>
                                                <span class="mono muted small ellipsis">{x.address.clone()}</span>
                                                <span class="grow"></span>
                                                <span class=if x.online { "small ok-text" } else { "small bad-text" }>{if x.online { "Online" } else { "Offline" }}</span>
                                            </li>
                                        }).collect_view()}
                                    </ul>
                                }.into_any()
                            }}
                            {s.last_apply.clone().map(|a| view! {
                                <footer class="card-foot">
                                    <Icon name="refresh" />
                                    <span class="small">{format!("Last apply {}: {}", fmt::ago(a.at_ms, now), fmt::plural(a.changes, "change", "changes"))}</span>
                                    {(!a.errors.is_empty()).then(|| view! { <span class="chip t-danger" title=a.errors.join("\n")>{fmt::plural(a.errors.len() as u64, "error", "errors")}</span> })}
                                </footer>
                            })}
                        </section>
                        <section class="card">
                            <header class="card-head">
                                <Icon name="shield" />
                                <h2>"Raft cluster"</h2>
                                <span class="count">{s.cluster.len()}</span>
                            </header>
                            {if s.cluster.is_empty() {
                                view! { <p class="muted">"No cluster members reported."</p> }.into_any()
                            } else {
                                view! {
                                    <ul class="rows dense">
                                        {s.cluster.iter().map(|m| view! {
                                            <li class="row">
                                                {health_dot(m.connected, if m.connected { "connected" } else { "disconnected" })}
                                                <span class="strong mono">{m.id.clone()}</span>
                                                {m.leader.then(|| view! { <span class="chip t-accent"><Icon name="flag" />"Leader"</span> })}
                                                <span class="grow"></span>
                                                <span class="mono muted small ellipsis">{m.address.clone()}</span>
                                            </li>
                                        }).collect_view()}
                                    </ul>
                                }.into_any()
                            }}
                            {(!s.seats.is_empty()).then(|| view! {
                                <details class="details">
                                    <summary>{format!("Seats ({})", s.seats.len())}</summary>
                                    <div class="table-wrap">
                                        <table class="table compact">
                                            <thead><tr><th>"Node"</th><th>"Cell"</th><th>"Server"</th><th>"Host"</th></tr></thead>
                                            <tbody>
                                                {s.seats.iter().map(|x| view! {
                                                    <tr><td class="mono">{x.node.clone()}</td><td><CellLink id=x.cell.clone() /></td><td><ServerLink id=x.server.clone() /></td><td class="mono muted">{x.host.clone()}</td></tr>
                                                }).collect_view()}
                                            </tbody>
                                        </table>
                                    </div>
                                </details>
                            })}
                        </section>
                    </div>
                    <section class="card">
                        <header class="card-head">
                            <Icon name="server" />
                            <h2>"Edge routers"</h2>
                            <span class="count">{s.routers.len()}</span>
                        </header>
                        {if s.routers.is_empty() {
                            view! { <p class="muted">"No routers yet. Every entry and worker server runs one once enrolled."</p> }.into_any()
                        } else {
                            view! {
                                <div class="chip-grid">
                                    {s.routers.iter().map(|r| {
                                        let tone = if !r.enrolled { "danger" } else if r.online { "good" } else { "outage" };
                                        let what = if !r.enrolled { "not enrolled" } else if r.online { "online" } else { "offline" };
                                        view! { <span class=format!("chip t-{tone}") title=format!("{}: {what}", r.name)><span class="mono">{r.name.clone()}</span><span class="sr">{format!(": {what}")}</span></span> }
                                    }).collect_view()}
                                </div>
                            }.into_any()
                        }}
                    </section>
                    <section class="card">
                        <header class="card-head">
                            <Icon name="users" />
                            <h2>"Identities"</h2>
                            <span class="count">{idents.len()}</span>
                            <span class="grow"></span>
                            <label class="check-inline small">
                                <input type="checkbox" prop:checked=move || devices_only.get() on:change=move |e| devices_only.set(event_target_checked(&e)) />
                                <span>"Admin devices only"</span>
                            </label>
                            <div class="field inline grow-field compact-search">
                                <label for="ident-q" class="sr">"Filter identities"</label>
                                <span class="input-icon"><Icon name="search" /></span>
                                <input id="ident-q" type="search" placeholder="Filter" autocomplete="off" spellcheck="false" prop:value=move || query.get() on:input=move |e| query.set(event_target_value(&e)) />
                            </div>
                        </header>
                        {move || {
                            let q = query.get().to_lowercase();
                            let only = devices_only.get();
                            let list: Vec<NetIdentity> = idents
                                .iter()
                                .filter(|i| (!only || i.device) && (q.is_empty() || i.name.to_lowercase().contains(&q)))
                                .cloned()
                                .collect();
                            if list.is_empty() {
                                return view! { <p class="muted">"No identity matches."</p> }.into_any();
                            }
                            view! {
                                <div class="table-wrap">
                                    <table class="table compact">
                                        <thead><tr><th>"Name"</th><th>"Kind"</th><th>"Enrolled"</th><th>"Online"</th></tr></thead>
                                        <tbody>
                                            {list.into_iter().map(|i| view! {
                                                <tr>
                                                    <td class="mono">{i.name.clone()}</td>
                                                    <td>{if i.device { view! { <span class="chip t-accent"><Icon name="monitor" />"Admin device"</span> }.into_any() } else if i.name.starts_with("admin.") { view! { <span class="chip"><Icon name="users" />"Admin"</span> }.into_any() } else if i.name.starts_with("server.") { view! { <span class="chip"><Icon name="server" />"Server"</span> }.into_any() } else { view! { <span class="chip">"Other"</span> }.into_any() }}</td>
                                                    <td>{yes_no(i.enrolled, "Enrolled", "Waiting")}</td>
                                                    <td>{health_dot(i.online, if i.online { "online" } else { "offline" })}<span class="small">{if i.online { " Online" } else { " Offline" }}</span></td>
                                                </tr>
                                            }).collect_view()}
                                        </tbody>
                                    </table>
                                </div>
                            }.into_any()
                        }}
                    </section>
                    <section class="card">
                        <header class="card-head">
                            <Icon name="globe" />
                            <h2>"Services"</h2>
                            <span class="count">{s.services.len()}</span>
                        </header>
                        {if s.services.is_empty() {
                            view! { <p class="muted">"No services are published over OpenZiti."</p> }.into_any()
                        } else {
                            view! { <div class="chip-grid">{s.services.iter().map(|x| view! { <span class="chip mono">{x.clone()}</span> }).collect_view()}</div> }.into_any()
                        }}
                    </section>
                }
                .into_any()
            })
        })
    }
}

#[component]
fn TunnelsView(tunnels: RwSignal<Load<Vec<NetTunnel>>>) -> impl IntoView {
    let c = ctx();
    let cell = RwSignal::new(String::new());
    let add = move |_| {
        let servers: Vec<(String, String)> = c.state.with_untracked(|s| {
            s.as_ref()
                .map(|s| {
                    s.live_servers()
                        .filter(|x| x.state.state == "active")
                        .map(|x| (x.id.clone(), format!("{} ({})", x.id, x.cell)))
                        .collect()
                })
                .unwrap_or_default()
        });
        c.open(acts::tunnel_new(servers));
    };
    view! {
        <div class="filters">
            <Picker id="tun-cell" label="Cell" value=cell opts=Signal::derive(move || cell_opts(c, "All cells")) />
            <span class="grow"></span>
            <button class="btn sm" on:click=add><Icon name="plus" />"Add a tunnel"</button>
        </div>
        <p class="muted small">"Each cell controller measures its voters and adds tunnels for etcd, PostgreSQL sync and Iggy by itself. Media is set by an admin. Pinned tunnels are left alone."</p>
        {move || {
            tunnels.with(|l| {
                loaded(l, "This panel cannot reach the network duty of its server.", |list| {
                    let want = cell.get();
                    let mut rows: Vec<(String, NetTunnel)> = list
                        .into_iter()
                        .map(|t| (server_cell(c, &t.a), t))
                        .filter(|(cl, _)| want.is_empty() || *cl == want)
                        .collect();
                    rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.a.cmp(&b.1.a)).then(a.1.b.cmp(&b.1.b)));
                    if rows.is_empty() {
                        return view! {
                            <Empty title="No tunnels" text="Traffic between servers goes over OpenZiti. Tunnels appear when voters of a cell talk often enough to need one." icon="tunnel">
                                <button class="btn sm" on:click=add><Icon name="plus" />"Add a tunnel"</button>
                            </Empty>
                        }.into_any();
                    }
                    view! {
                        <div class="table-wrap card flush">
                            <table class="table">
                                <thead>
                                    <tr><th>"Cell"</th><th>"Pair"</th><th>"Carries"</th><th>"Ends"</th><th>"Set"</th><th class="r"><span class="sr">"Actions"</span></th></tr>
                                </thead>
                                <tbody>
                                    {rows.into_iter().map(|(cl, t)| {
                                        let health = tunnel_health(&t);
                                        let (a, b, classes) = (t.a.clone(), t.b.clone(), t.classes.clone());
                                        let (a2, b2, cl2) = (a.clone(), b.clone(), classes.clone());
                                        let (a3, b3) = (a.clone(), b.clone());
                                        let pinned = t.pinned || t.classes.iter().any(|x| x == "pinned");
                                        let set = t.set.wall_ms;
                                        view! {
                                            <tr>
                                                <td><CellLink id=cl /></td>
                                                <td class="nowrap">
                                                    <span class=format!("dot s-{health}") title=status_label(health)></span>
                                                    " "
                                                    <ServerLink id=t.a.clone() />
                                                    <span class="muted">" ⇄ "</span>
                                                    <ServerLink id=t.b.clone() />
                                                </td>
                                                <td>
                                                    <span class="chip-row">
                                                        {t.classes.iter().filter(|x| x.as_str() != "pinned").map(|x| view! { <span class="chip">{class_label(x)}</span> }).collect_view()}
                                                        {pinned.then(|| view! { <span class="chip t-accent"><Icon name="pin" />"Pinned"</span> })}
                                                    </span>
                                                </td>
                                                <td>
                                                    <ul class="ends">
                                                        {t.ends.iter().map(|e| {
                                                            let label = if !e.reported { "no report".to_string() } else if e.healthy { "healthy".to_string() } else { "unhealthy".to_string() };
                                                            let tip = if e.detail.is_empty() { format!("{}: {label}", e.server) } else { format!("{}: {label}, {}", e.server, e.detail) };
                                                            view! {
                                                                <li title=tip>
                                                                    <span class=format!("dot s-{}", if !e.reported { "unknown" } else if e.healthy { "healthy" } else { "danger" })></span>
                                                                    <span class="mono small">{e.server.clone()}</span>
                                                                    <span class="muted small ellipsis">{if e.detail.is_empty() { label.clone() } else { e.detail.clone() }}</span>
                                                                </li>
                                                            }
                                                        }).collect_view()}
                                                    </ul>
                                                </td>
                                                <td class="muted small nowrap">{move || fmt::ago(set, c.clock.get())}</td>
                                                <td class="r nowrap">
                                                    <button class="icon-btn sm" title=if pinned { "Unpin" } else { "Pin" } aria-label=format!("{} the tunnel {a} – {b}", if pinned { "Unpin" } else { "Pin" }) aria-pressed=pinned.to_string() class:on=pinned on:click=move |_| c.open(acts::tunnel_pin(&a2, &b2, &cl2, !pinned))>
                                                        <Icon name="pin" />
                                                    </button>
                                                    <button class="btn sm ghost" on:click=move |_| c.open(acts::tunnel_set(&a, &b, &classes))><Icon name="edit" />"Classes"</button>
                                                    <button class="icon-btn sm danger-icon" title="Remove" aria-label=format!("Remove the tunnel {a3} – {b3}") on:click=move |_| c.open(acts::tunnel_remove(&a3, &b3))><Icon name="trash" /></button>
                                                </td>
                                            </tr>
                                        }
                                    }).collect_view()}
                                </tbody>
                            </table>
                        </div>
                    }.into_any()
                })
            })
        }}
    }
}
