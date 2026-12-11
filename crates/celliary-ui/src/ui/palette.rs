use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::shell::{nav_items, sign_out};
use leptos::prelude::*;
use std::sync::Arc;
use wasm_bindgen::JsCast;

type Run = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
struct Item {
    group: &'static str,
    label: String,
    hint: String,
    icon: &'static str,
    tone: &'static str,
    run: Run,
}

fn items(c: Ctx) -> Vec<Item> {
    let mut out = Vec::new();
    let go = |r: Route| -> Run { Arc::new(move || c.go(r.clone())) };
    for n in nav_items() {
        out.push(Item {
            group: "Screens",
            label: n.label.to_string(),
            hint: format!("g {}", n.key),
            icon: n.icon,
            tone: "",
            run: go(n.route),
        });
    }
    for (label, icon, route, tab) in [
        ("Alert channels", "bell", Route::Alerting, "channels"),
        ("On-duty shifts", "bell", Route::Alerting, "duty"),
        ("Alert deliveries", "send", Route::Alerting, "deliveries"),
        ("WireGuard tunnels", "network", Route::Network, "tunnels"),
        ("OpenBao", "lock", Route::Secrets, "vault"),
        ("Certificates", "lock", Route::Secrets, "certs"),
        ("DNS", "globe", Route::Secrets, "dns"),
        (
            "Backups and restore checks",
            "database",
            Route::Data,
            "backups",
        ),
        (
            "Guardians and takeovers",
            "shield",
            Route::Data,
            "guardians",
        ),
        ("App connections", "database", Route::Data, "connections"),
        ("Relocations", "units", Route::Units, "moves"),
        ("Claimed names", "units", Route::Units, "names"),
        ("Hand-off queues", "units", Route::Units, "queues"),
        ("Signed cell map", "map", Route::Units, "cellmap"),
    ] {
        out.push(Item {
            group: "Screens",
            label: label.into(),
            hint: String::new(),
            icon,
            tone: "",
            run: Arc::new(move || c.go_tab(route.clone(), tab)),
        });
    }
    out.push(Item {
        group: "Screens",
        label: "Conflicts".into(),
        hint: "g x".into(),
        icon: "conflict",
        tone: "",
        run: go(Route::Conflicts),
    });
    let state = c.state.get_untracked();
    let ov = c.overview.get_untracked();
    if let Some(o) = &ov {
        for a in &o.alerts {
            let cell = a.cell.clone();
            out.push(Item {
                group: "Alerts",
                label: a.text.clone(),
                hint: a.cell.clone().unwrap_or_default(),
                icon: status_icon(&a.severity),
                tone: if a.severity == "critical" {
                    "outage"
                } else if a.severity == "warning" {
                    "danger"
                } else {
                    ""
                },
                run: Arc::new(move || match &cell {
                    Some(cl) => c.go(Route::Cell(cl.clone())),
                    None => c.tray.set(true),
                }),
            });
        }
        for cell in &o.cells {
            out.push(Item {
                group: "Cells",
                label: cell.name.clone(),
                hint: format!("{} · {} · {}", cell.id, cell.zone, cell.status),
                icon: if cell.status == "healthy" {
                    "hex"
                } else {
                    status_icon(&cell.status)
                },
                tone: match cell.status.as_str() {
                    "outage" => "outage",
                    "danger" => "danger",
                    _ => "",
                },
                run: go(Route::Cell(cell.id.clone())),
            });
        }
    }
    if let Some(s) = &state {
        for srv in s.live_servers() {
            out.push(Item {
                group: "Servers",
                label: srv.id.clone(),
                hint: format!(
                    "{} · {} · {}",
                    srv.cell,
                    srv.roles.join(", "),
                    srv.state.state
                ),
                icon: "server",
                tone: match srv.state.state.as_str() {
                    "dead" => "outage",
                    "quarantined" => "danger",
                    _ => "",
                },
                run: go(Route::Server(srv.id.clone())),
            });
        }
        for (level, apps) in &s.apps {
            for (app, info) in apps {
                out.push(Item {
                    group: "Applications",
                    label: format!("{app} in {level}"),
                    hint: info.version.clone(),
                    icon: "box",
                    tone: "",
                    run: go(Route::Apps),
                });
            }
        }
        for r in s
            .releases
            .values()
            .filter(|r| !matches!(r.state.state.as_str(), "done" | "rolled_back"))
        {
            out.push(Item {
                group: "Releases",
                label: format!("{} {} in {}", r.app, r.version, r.level),
                hint: fmt::words(&r.state.state),
                icon: "release",
                tone: "",
                run: go(Route::Releases),
            });
        }
    }
    let st = state.clone().unwrap_or_default();
    let st2 = st.clone();
    let st3 = st.clone();
    let st4 = st.clone();
    let st5 = st.clone();
    let st6 = st.clone();
    let st7 = st.clone();
    let tunnel_servers: Vec<(String, String)> = st
        .servers
        .values()
        .filter(|x| x.state.state == "active")
        .map(|x| (x.id.clone(), format!("{} ({})", x.id, x.cell)))
        .collect();
    let cmds: Vec<(&str, &'static str, Run)> = vec![
        (
            "Deploy an application",
            "layers",
            Arc::new(move || c.go(Route::Apps)),
        ),
        (
            "Create a level",
            "layers",
            Arc::new(move || c.open(acts::level_create(&st, None))),
        ),
        (
            "Grant an admin",
            "users",
            Arc::new(move || c.open(acts::admin_grant(&st2))),
        ),
        (
            "Schedule a drill",
            "zap",
            Arc::new(move || c.open(acts::drill_any(&st3, None))),
        ),
        (
            "Add a cost item",
            "coins",
            Arc::new(move || c.open(acts::cost_set(&st4, None, None))),
        ),
        (
            "Rotate secrets",
            "key",
            Arc::new(move || c.open(acts::rotate(&st5))),
        ),
        (
            "Set a secret",
            "key",
            Arc::new(move || c.open(acts::secret_set(&st6, None))),
        ),
        (
            "Enrol a device",
            "phone",
            Arc::new(move || c.open(acts::device_token())),
        ),
        (
            "Add a tunnel",
            "tunnel",
            Arc::new(move || c.open(acts::tunnel_new(tunnel_servers.clone()))),
        ),
        (
            "Add an alert channel",
            "send",
            Arc::new(move || c.open(acts::channel_set(None))),
        ),
        (
            "Add an on-duty shift",
            "clock",
            Arc::new(move || c.open(acts::duty_add(&st7))),
        ),
        (
            "Start a Celliary upgrade",
            "upgrade",
            Arc::new(move || c.open(acts::upgrade_start())),
        ),
        (
            "Back up a cell",
            "database",
            Arc::new(move || c.go_tab(Route::Data, "backups")),
        ),
        (
            "Add a note to the audit log",
            "edit",
            Arc::new(move || c.open(acts::note())),
        ),
        (
            "Show the whole comb",
            "fit",
            Arc::new(move || {
                c.go(Route::Map);
                c.map(MapCmd::Fit);
            }),
        ),
        (
            "Switch theme",
            "sun",
            Arc::new(move || c.set_theme(c.theme.get_untracked().next())),
        ),
        (
            "Globe view on or off",
            "globe",
            Arc::new(move || {
                let g = !c.globe.get_untracked();
                c.globe.set(g);
                save(false, "celliary.globe", if g { Some("1") } else { None });
            }),
        ),
        ("Open alerts", "bell", Arc::new(move || c.tray.set(true))),
        (
            "Keyboard shortcuts",
            "keyboard",
            Arc::new(move || c.help.set(true)),
        ),
        (
            if c.demo { "Leave the demo" } else { "Sign out" },
            "logout",
            Arc::new(sign_out),
        ),
    ];
    for (label, icon, run) in cmds {
        out.push(Item {
            group: "Commands",
            label: label.into(),
            hint: String::new(),
            icon,
            tone: "",
            run,
        });
    }
    out
}

#[component]
pub fn Palette() -> impl IntoView {
    let c = ctx();
    move || c.palette.get().then(|| view! { <PaletteModal /> })
}

#[component]
fn PaletteModal() -> impl IntoView {
    let c = ctx();
    let all = StoredValue::new(items(c));
    let query = RwSignal::new(String::new());
    let active = RwSignal::new(0usize);
    let results = Memo::new(move |_| {
        let q = query.get();
        let list = all.get_value();
        if q.trim().is_empty() {
            let mut out: Vec<usize> = Vec::new();
            for g in ["Alerts", "Screens", "Cells", "Commands"] {
                out.extend(
                    list.iter()
                        .enumerate()
                        .filter(|(_, i)| i.group == g)
                        .map(|(n, _)| n),
                );
            }
            return out;
        }
        let mut scored: Vec<(i32, usize)> = list
            .iter()
            .enumerate()
            .filter_map(|(n, i)| {
                let a = fmt::fuzzy(&q, &i.label).map(|s| s + 40);
                let b = fmt::fuzzy(&q, &format!("{} {}", i.label, i.hint));
                a.max(b).map(|s| (s, n))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().take(40).map(|x| x.1).collect()
    });
    Effect::new(move |_| {
        query.track();
        active.set(0);
    });
    let close = Callback::new(move |_| c.palette.set(false));
    let run = move |n: usize| {
        let item = all.with_value(|l| l.get(n).cloned());
        c.palette.set(false);
        if let Some(i) = item {
            (i.run)();
        }
    };
    let scroll = move |i: usize| {
        request_animation_frame(move || {
            if let Some(el) = document().get_element_by_id(&format!("pal-{i}")) {
                let opts = web_sys::ScrollIntoViewOptions::new();
                opts.set_block(web_sys::ScrollLogicalPosition::Nearest);
                el.scroll_into_view_with_scroll_into_view_options(&opts);
            }
        });
    };
    let on_key = move |e: web_sys::KeyboardEvent| {
        let n = results.with_untracked(|r| r.len());
        match e.key().as_str() {
            "ArrowDown" => {
                e.prevent_default();
                if n > 0 {
                    let i = (active.get_untracked() + 1) % n;
                    active.set(i);
                    scroll(i);
                }
            }
            "ArrowUp" => {
                e.prevent_default();
                if n > 0 {
                    let i = (active.get_untracked() + n - 1) % n;
                    active.set(i);
                    scroll(i);
                }
            }
            "Enter" => {
                e.prevent_default();
                if let Some(idx) =
                    results.with_untracked(|r| r.get(active.get_untracked()).copied())
                {
                    run(idx);
                }
            }
            _ => {}
        }
    };
    view! {
        <Modal label="Search and commands" on_close=close class="palette">
            <div class="pal-input">
                <Icon name="search" />
                <input
                    type="text"
                    autofocus=true
                    placeholder="Search cells, servers, apps, screens and commands"
                    role="combobox"
                    aria-expanded="true"
                    aria-controls="pal-list"
                    aria-autocomplete="list"
                    aria-activedescendant=move || format!("pal-{}", active.get())
                    prop:value=move || query.get()
                    on:input=move |e| query.set(event_target_value(&e))
                    on:keydown=move |e| on_key(e.unchecked_into())
                />
                <kbd>"Esc"</kbd>
            </div>
            <ul id="pal-list" class="pal-list" role="listbox" aria-label="Results">
                {move || {
                    let r = results.get();
                    if r.is_empty() {
                        return view! { <li class="pal-empty muted">"Nothing matches."</li> }.into_any();
                    }
                    let list = all.get_value();
                    let mut last_group = "";
                    let q_empty = query.with(|q| q.trim().is_empty());
                    r.into_iter()
                        .enumerate()
                        .map(|(pos, idx)| {
                            let it = list[idx].clone();
                            let head = (q_empty && it.group != last_group).then_some(it.group);
                            last_group = it.group;
                            view! {
                                {head.map(|h| view! { <li class="pal-group" role="presentation">{h}</li> })}
                                <li
                                    id=format!("pal-{pos}")
                                    role="option"
                                    class=format!("pal-item{}", if it.tone.is_empty() { String::new() } else { format!(" t-{}", it.tone) })
                                    class:active=move || active.get() == pos
                                    aria-selected=move || (active.get() == pos).to_string()
                                    on:mousemove=move |_| if active.get_untracked() != pos { active.set(pos) }
                                    on:click=move |_| run(idx)
                                >
                                    <Icon name=it.icon />
                                    <span class="pal-label">{it.label.clone()}</span>
                                    <span class="pal-hint">{it.hint.clone()}</span>
                                    {(!q_empty).then(|| view! { <span class="pal-tag">{it.group}</span> })}
                                </li>
                            }
                        })
                        .collect_view()
                        .into_any()
                }}
            </ul>
            <footer class="pal-foot muted">
                <span><kbd>"↑"</kbd><kbd>"↓"</kbd>" move"</span>
                <span><kbd>"Enter"</kbd>" open"</span>
                <span><kbd>"?"</kbd>" all shortcuts"</span>
            </footer>
        </Modal>
    }
}

#[component]
pub fn Help() -> impl IntoView {
    let c = ctx();
    move || {
        c.help.get().then(|| {
            let close = Callback::new(move |_| c.help.set(false));
            let rows: Vec<(&str, &str)> = vec![
                ("Ctrl K  or  /", "Search and run commands"),
                ("?", "This list"),
                ("Esc", "Close a dialog, panel or page"),
                ("a", "Alerts"),
                ("j  k", "Next or previous cell, problems first"),
                ("f", "Show the whole comb"),
                ("+  -", "Zoom the map"),
                ("o", "Globe view"),
                ("t", "Switch theme: system, light, dark"),
            ];
            let mut nav: Vec<(String, String)> = nav_items().into_iter().map(|n| (format!("g {}", n.key), n.label.to_string())).collect();
            nav.push(("g x".into(), "Conflicts".into()));
            view! {
                <Modal label="Keyboard shortcuts" on_close=close class="help">
                    <header class="modal-head">
                        <div class="modal-icon"><Icon name="keyboard" /></div>
                        <h2>"Keyboard shortcuts"</h2>
                        <button class="icon-btn" aria-label="Close" autofocus=true on:click=move |_| c.help.set(false)><Icon name="x" /></button>
                    </header>
                    <div class="modal-scroll help-grid">
                        <section>
                            <h3>"Everywhere"</h3>
                            <dl class="keys">
                                {rows.into_iter().map(|(k, d)| view! { <div><dt>{k.split("  ").map(|p| view! { <kbd>{p.to_string()}</kbd> }).collect_view()}</dt><dd>{d}</dd></div> }).collect_view()}
                            </dl>
                        </section>
                        <section>
                            <h3>"Go to"</h3>
                            <dl class="keys">
                                {nav.into_iter().map(|(k, d)| view! { <div><dt>{k.split(' ').map(|p| view! { <kbd>{p.to_string()}</kbd> }).collect_view()}</dt><dd>{d}</dd></div> }).collect_view()}
                            </dl>
                            <p class="muted small">"Press g, then the letter. Tab reaches every control, including the cells on the map; arrow keys pan the map when it has focus."</p>
                        </section>
                    </div>
                </Modal>
            }
        })
    }
}
