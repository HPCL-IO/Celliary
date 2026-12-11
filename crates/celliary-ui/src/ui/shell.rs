use crate::dto::*;
use crate::fmt;
use crate::live;
use crate::map::WorldMap;
use crate::store::*;
use crate::ui::action::{ActionHost, RevealHost, Toasts};
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::palette::{Help, Palette};
use crate::ui::{
    admins, alerting, apm, apps, cell, costs, data, drills, journal, logs, network, releases,
    secrets, server, signin, units, upgrades,
};
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::time::Duration;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

pub struct NavItem {
    pub route: Route,
    pub icon: &'static str,
    pub label: &'static str,
    pub key: &'static str,
}

pub fn nav_items() -> Vec<NavItem> {
    vec![
        NavItem {
            route: Route::Map,
            icon: "map",
            label: "Map",
            key: "m",
        },
        NavItem {
            route: Route::Apps,
            icon: "layers",
            label: "Apps",
            key: "a",
        },
        NavItem {
            route: Route::Releases,
            icon: "release",
            label: "Releases",
            key: "r",
        },
        NavItem {
            route: Route::Upgrades,
            icon: "upgrade",
            label: "Upgrades",
            key: "u",
        },
        NavItem {
            route: Route::Apm,
            icon: "activity",
            label: "APM",
            key: "p",
        },
        NavItem {
            route: Route::Logs,
            icon: "logs",
            label: "Logs",
            key: "l",
        },
        NavItem {
            route: Route::Journal,
            icon: "journal",
            label: "Audit",
            key: "j",
        },
        NavItem {
            route: Route::Alerting,
            icon: "bell",
            label: "On duty",
            key: "o",
        },
        NavItem {
            route: Route::Network,
            icon: "network",
            label: "Network",
            key: "w",
        },
        NavItem {
            route: Route::Secrets,
            icon: "lock",
            label: "Secrets",
            key: "n",
        },
        NavItem {
            route: Route::Data,
            icon: "database",
            label: "Data",
            key: "b",
        },
        NavItem {
            route: Route::Units,
            icon: "units",
            label: "Units",
            key: "h",
        },
        NavItem {
            route: Route::Costs,
            icon: "coins",
            label: "Costs",
            key: "c",
        },
        NavItem {
            route: Route::Admins,
            icon: "users",
            label: "Admins",
            key: "d",
        },
        NavItem {
            route: Route::Drills,
            icon: "zap",
            label: "Drills",
            key: "s",
        },
    ]
}

fn same_section(a: &Route, b: &Route) -> bool {
    match (a, b) {
        (Route::Map | Route::Cell(_) | Route::Server(_), Route::Map) => true,
        (Route::Apm | Route::Trace(_), Route::Apm) => true,
        (Route::Journal | Route::Conflicts, Route::Journal) => true,
        (x, y) => x == y,
    }
}

#[component]
pub fn App() -> impl IntoView {
    let c = ctx();
    let mq = window()
        .match_media("(prefers-color-scheme: dark)")
        .ok()
        .flatten();
    let sys_dark = RwSignal::new(mq.as_ref().map(|m| m.matches()).unwrap_or(false));
    if let Some(m) = mq {
        let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            let dark = window()
                .match_media("(prefers-color-scheme: dark)")
                .ok()
                .flatten()
                .map(|m| m.matches())
                .unwrap_or(false);
            sys_dark.set(dark);
        });
        let _ = m.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    Effect::new(move |_| {
        let dark = match c.theme.get() {
            Theme::Dark => true,
            Theme::Light => false,
            Theme::System => sys_dark.get(),
        };
        if let Some(html) = document().document_element() {
            let _ = html.set_attribute("data-theme", if dark { "dark" } else { "light" });
        }
        c.dark.set(dark);
    });
    let _hash = window_event_listener_untyped("hashchange", move |_| {
        let r = Route::parse(&window().location().hash().unwrap_or_default());
        if c.route.get_untracked() != r {
            c.route.set(r);
        }
    });
    set_interval(move || c.clock.set(fmt::now_ms()), Duration::from_secs(5));
    Effect::new(move |_| {
        let t = c.route.get().title();
        let name = c.overview.with(|o| {
            o.as_ref()
                .and_then(|o| o.comb.as_ref().map(|c| c.name.clone()))
        });
        let bad = c.overview.with(|o| {
            o.as_ref()
                .map(|o| o.cells.iter().filter(|x| x.status != "healthy").count())
                .unwrap_or(0)
        });
        let prefix = if bad > 0 {
            format!("({bad}) ")
        } else {
            String::new()
        };
        document().set_title(&format!(
            "{prefix}{t} · {} · Celliary",
            name.unwrap_or_else(|| "Panel".into())
        ));
    });

    let ready = RwSignal::new(!c.demo);
    let boot_err: RwSignal<Option<String>> = RwSignal::new(None);
    if c.demo {
        spawn_local(async move {
            match crate::demo::load().await {
                Ok(()) => {
                    let admin = crate::demo::admin().unwrap_or_default();
                    c.session.set(Some(Session {
                        token: "demo".into(),
                        expires_ms: 0,
                        admin,
                    }));
                    ready.set(true);
                }
                Err(e) => boot_err.set(Some(e)),
            }
        });
    }
    let signed = Memo::new(move |_| c.session.with(|s| s.is_some()));
    view! {
        <Show
            when=move || ready.get()
            fallback=move || view! {
                <div class="boot">
                    <div class="boot-hex"><Icon name="hex" /></div>
                    {move || match boot_err.get() {
                        Some(e) => view! {
                            <p class="inline-error" role="alert">"The demo could not start: " {e}</p>
                            <a class="btn" href="./">"Back to sign in"</a>
                        }.into_any(),
                        None => view! { <p class="muted">"Loading the demo comb…"</p> }.into_any(),
                    }}
                </div>
            }
        >
            <Show when=move || signed.get() fallback=|| view! { <signin::SignIn /> }>
                <Shell />
            </Show>
        </Show>
    }
}

fn typing(e: &web_sys::KeyboardEvent) -> bool {
    let Some(t) = e
        .target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
    else {
        return false;
    };
    let tag = t.tag_name().to_lowercase();
    if matches!(tag.as_str(), "input" | "textarea" | "select") {
        return true;
    }
    if t.class_list().contains("maplibregl-canvas") {
        return true;
    }
    t.dyn_into::<web_sys::HtmlElement>()
        .map(|h| h.is_content_editable())
        .unwrap_or(false)
}

fn cycle_cell(c: Ctx, dir: i32) {
    let mut cells: Vec<(u8, String)> = c.overview.with_untracked(|o| {
        o.as_ref()
            .map(|o| {
                o.cells
                    .iter()
                    .map(|x| {
                        let r = match x.status.as_str() {
                            "outage" => 0,
                            "danger" => 1,
                            _ => 2,
                        };
                        (r, x.id.clone())
                    })
                    .collect()
            })
            .unwrap_or_default()
    });
    if cells.is_empty() {
        return;
    }
    cells.sort();
    let cur = match c.route.get_untracked() {
        Route::Cell(id) => cells.iter().position(|x| x.1 == id),
        _ => None,
    };
    let n = cells.len() as i32;
    let next = match cur {
        Some(i) => (i as i32 + dir).rem_euclid(n) as usize,
        None => {
            if dir > 0 {
                0
            } else {
                (n - 1) as usize
            }
        }
    };
    c.go(Route::Cell(cells[next].1.clone()));
}

fn keydown(c: Ctx, e: web_sys::KeyboardEvent, pending_g: StoredValue<f64>) {
    let key = e.key();
    let ctrl = e.ctrl_key() || e.meta_key();
    if ctrl && key.eq_ignore_ascii_case("k") {
        e.prevent_default();
        let open = c.palette.get_untracked();
        c.palette.set(!open);
        return;
    }
    let modal = c.palette.get_untracked()
        || c.help.get_untracked()
        || c.more.get_untracked()
        || c.dialog.with_untracked(|d| d.is_some());
    if modal {
        return;
    }
    if key == "Escape" {
        if c.tray.get_untracked() {
            c.tray.set(false);
        } else if c.pick.with_untracked(|p| p.is_some()) {
            c.pick.set(None);
        } else if c.route.get_untracked() != Route::Map {
            c.go(Route::Map);
        }
        return;
    }
    if ctrl || e.alt_key() || typing(&e) {
        return;
    }
    let now = js_sys::Date::now();
    if now - pending_g.get_value() < 1500.0 {
        pending_g.set_value(0.0);
        if let Some(item) = nav_items().into_iter().find(|i| i.key == key) {
            e.prevent_default();
            c.go(item.route);
            return;
        }
        if key == "x" {
            c.go(Route::Conflicts);
            return;
        }
    }
    match key.as_str() {
        "g" => pending_g.set_value(now),
        "?" => {
            e.prevent_default();
            c.help.set(true);
        }
        "/" => {
            e.prevent_default();
            c.palette.set(true);
        }
        "a" => c.tray.update(|t| *t = !*t),
        "t" => c.set_theme(c.theme.get_untracked().next()),
        "j" | "]" => cycle_cell(c, 1),
        "k" | "[" => cycle_cell(c, -1),
        "f" => {
            if !c.route.get_untracked().on_map() {
                c.go(Route::Map);
            }
            c.map(MapCmd::Fit);
        }
        "+" | "=" => c.map(MapCmd::ZoomIn),
        "-" | "_" => c.map(MapCmd::ZoomOut),
        "o" => {
            let g = !c.globe.get_untracked();
            c.globe.set(g);
            save(false, "celliary.globe", if g { Some("1") } else { None });
        }
        _ => {}
    }
}

#[component]
fn Shell() -> impl IntoView {
    let c = ctx();
    live::start(c);
    refresh_state();
    on_cleanup(live::stop);
    let pending_g = StoredValue::new(0.0f64);
    let handle = window_event_listener(ev::keydown, move |e| keydown(c, e, pending_g));
    on_cleanup(move || handle.remove());
    let skip = move |_| {
        if let Some(m) = document()
            .get_element_by_id("main")
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = m.focus();
        }
    };
    view! {
        <div class="app" class:is-demo=c.demo>
            <button class="skip" on:click=skip>"Skip to content"</button>
            <TopBar />
            <SplitBanner />
            <OverviewError />
            <div class="body">
                <Rail />
                <main id="main" class="main" tabindex="-1">
                    <WorldMap />
                    <DrawerHost />
                    <PageHost />
                </main>
            </div>
            <BottomNav />
            <AlertsTray />
            <MoreSheet />
            <Palette />
            <Help />
            <ActionHost />
            <RevealHost />
            <Toasts />
        </div>
    }
}

#[component]
fn OverviewError() -> impl IntoView {
    let c = ctx();
    move || {
        c.overview_err.get().map(|e| {
            let lost = e.status == 0;
            view! {
                <div class="conn-banner" role="alert">
                    <Icon name=if lost { "split" } else { "danger" } />
                    <p>{if lost { "This panel does not answer. Showing the last known state.".to_string() } else { e.text() }}</p>
                </div>
            }
        })
    }
}

#[component]
fn TopBar() -> impl IntoView {
    let c = ctx();
    let counts = Memo::new(move |_| {
        c.overview.with(|o| {
            o.as_ref()
                .map(|o| {
                    let n = |s: &str| o.cells.iter().filter(|c| c.status == s).count();
                    (n("healthy"), n("danger"), n("outage"))
                })
                .unwrap_or((0, 0, 0))
        })
    });
    let alerts = Memo::new(move |_| {
        c.overview.with(|o| {
            o.as_ref()
                .map(|o| {
                    let worst =
                        o.alerts.iter().map(|a| a.severity.clone()).max_by_key(|s| {
                            match s.as_str() {
                                "critical" => 2,
                                "warning" => 1,
                                _ => 0,
                            }
                        });
                    (o.alerts.len(), worst.unwrap_or_default())
                })
                .unwrap_or((0, String::new()))
        })
    });
    let comb = Memo::new(move |_| {
        c.overview.with(|o| {
            o.as_ref()
                .and_then(|o| o.comb.as_ref().map(|c| c.name.clone()))
                .unwrap_or_default()
        })
    });
    let me = Memo::new(move |_| c.overview.with(|o| o.as_ref().and_then(|o| o.me.clone())));
    let first_bad = move |status: &'static str| {
        let id = c.overview.with_untracked(|o| {
            o.as_ref().and_then(|o| {
                o.cells
                    .iter()
                    .find(|x| x.status == status)
                    .map(|x| x.id.clone())
            })
        });
        if let Some(id) = id {
            c.go(Route::Cell(id));
        }
    };
    view! {
        <header class="topbar">
            <button class="brand" aria-label="Celliary: back to the map" on:click=move |_| c.go(Route::Map)>
                <span class="brand-mark"><Icon name="hex" /></span>
                <span class="brand-name">"Celliary"</span>
            </button>
            {c.demo.then(|| view! { <span class="chip t-accent demo-chip" title="Data is local to this browser. Nothing is sent anywhere.">"Demo"</span> })}
            <span class="comb-name">{move || comb.get()}</span>
            {move || me.get().map(|m| view! { <span class="via muted" title="The panel you are connected to">"via " {m.cell} " · " {m.server}</span> })}
            <div class="pills" role="group" aria-label="Cells by status">
                {move || {
                    let (ok, danger, outage) = counts.get();
                    view! {
                        <span class="pill s-healthy" title="Healthy cells"><Icon name="healthy" /><span class="num">{ok}</span><span class="sr">" healthy"</span></span>
                        {(danger > 0).then(|| view! {
                            <button class="pill s-danger" on:click=move |_| first_bad("danger") aria-label=format!("{danger} in danger. Open the first")>
                                <Icon name="danger" /><span class="num">{danger}</span><span class="pill-word">"danger"</span>
                            </button>
                        })}
                        {(outage > 0).then(|| view! {
                            <button class="pill s-outage" on:click=move |_| first_bad("outage") aria-label=format!("{outage} in outage. Open the first")>
                                <Icon name="outage" /><span class="num">{outage}</span><span class="pill-word">"outage"</span>
                            </button>
                        })}
                    }
                }}
            </div>
            <span class="grow"></span>
            <button class="search-btn" on:click=move |_| c.palette.set(true) aria-label="Search and commands (Ctrl+K)">
                <Icon name="search" />
                <span class="search-text">"Search or run a command"</span>
                <kbd>"Ctrl K"</kbd>
            </button>
            <LiveDot />
            <button
                class=move || format!("icon-btn bell hide-phone sev-{}", alerts.get().1)
                aria-label=move || format!("Alerts: {} active", alerts.get().0)
                aria-expanded=move || c.tray.get().to_string()
                title="Alerts (a)"
                on:click=move |_| c.tray.update(|t| *t = !*t)
            >
                <Icon name="bell" />
                {move || (alerts.get().0 > 0).then(|| view! { <span class="bell-count num">{alerts.get().0}</span> })}
            </button>
            <button
                class="icon-btn hide-phone"
                aria-label=move || format!("{}. Switch theme", c.theme.get().label())
                title="Theme (t)"
                on:click=move |_| c.set_theme(c.theme.get_untracked().next())
            >
                {move || view! { <Icon name=match c.theme.get() { Theme::System => "monitor", Theme::Light => "sun", Theme::Dark => "moon" } /> }}
            </button>
            <button class="icon-btn hide-phone" aria-label="Keyboard shortcuts" title="Keyboard shortcuts (?)" on:click=move |_| c.help.set(true)>
                <Icon name="keyboard" />
            </button>
            <AdminMenu />
        </header>
    }
}

#[component]
fn LiveDot() -> impl IntoView {
    let c = ctx();
    view! {
        <span
            class=move || {
                format!(
                    "live {}",
                    match c.live.get() {
                        Live::On => "on",
                        Live::Demo => "demo",
                        Live::Connecting => "wait",
                        Live::Lost => "lost",
                    }
                )
            }
            role="status"
            title="Updates arrive as they happen"
        >
            <span class="live-dot" aria-hidden="true"></span>
            <span class="live-text">
                {move || match c.live.get() {
                    Live::On => "Live",
                    Live::Demo => "Live demo",
                    Live::Connecting => "Connecting",
                    Live::Lost => "Reconnecting",
                }}
            </span>
        </span>
    }
}

pub fn sign_out() {
    let c = ctx();
    if c.demo {
        save(true, "celliary.demo", None);
        let _ = window().location().set_href("./");
        return;
    }
    spawn_local(async move {
        let _ = crate::api::post::<serde_json::Value>("/logout", &serde_json::json!({})).await;
    });
    live::stop();
    c.session_ended("");
    c.notice.set(None);
}

#[component]
fn AdminMenu() -> impl IntoView {
    let c = ctx();
    let open = RwSignal::new(false);
    let admin = Memo::new(move |_| {
        c.session
            .with(|s| s.as_ref().map(|s| s.admin.clone()).unwrap_or_default())
    });
    let initials = move || {
        let a = admin.get();
        let src = if a.name.is_empty() { a.id } else { a.name };
        src.split_whitespace()
            .filter_map(|w| w.chars().next())
            .take(2)
            .collect::<String>()
            .to_uppercase()
    };
    let close = move || open.set(false);
    view! {
        <div class="menu-wrap">
            <button class="avatar" aria-haspopup="menu" aria-expanded=move || open.get().to_string() aria-label="Account" on:click=move |_| open.update(|o| *o = !*o)>
                {initials}
            </button>
            <Show when=move || open.get()>
                <div class="menu-backdrop" on:click=move |_| close()></div>
                <div class="menu" role="menu">
                    <div class="menu-head">
                        <p class="strong">{move || admin.get().name}</p>
                        <p class="muted">{move || format!("{} · {}", admin.get().role, admin.get().scope.label())}</p>
                    </div>
                    <button role="menuitem" class="menu-item" on:click=move |_| { close(); c.help.set(true); }>
                        <Icon name="keyboard" />"Keyboard shortcuts"
                    </button>
                    <button role="menuitem" class="menu-item" on:click=move |_| { close(); c.go(Route::Admins); }>
                        <Icon name="users" />"Admins"
                    </button>
                    <button role="menuitem" class="menu-item" on:click=move |_| { close(); sign_out(); }>
                        <Icon name="logout" />{if c.demo { "Leave the demo" } else { "Sign out" }}
                    </button>
                </div>
            </Show>
        </div>
    }
}

#[component]
fn Rail() -> impl IntoView {
    let c = ctx();
    view! {
        <nav class="rail" aria-label="Main">
            {nav_items()
                .into_iter()
                .map(|item| {
                    let r = item.route.clone();
                    let r2 = item.route.clone();
                    let current = Memo::new(move |_| same_section(&c.route.get(), &r2));
                    view! {
                        <button
                            class="rail-item"
                            class:active=move || current.get()
                            aria-current=move || if current.get() { Some("page") } else { None }
                            title=format!("{} (g then {})", item.label, item.key)
                            on:click=move |_| c.go(r.clone())
                        >
                            <Icon name=item.icon />
                            <span>{item.label}</span>
                        </button>
                    }
                })
                .collect_view()}
        </nav>
    }
}

#[component]
fn BottomNav() -> impl IntoView {
    let c = ctx();
    let count = Memo::new(move |_| {
        c.overview
            .with(|o| o.as_ref().map(|o| o.alerts.len()).unwrap_or(0))
    });
    let tab = move |r: Route, icon: &'static str, label: &'static str| {
        let r2 = r.clone();
        view! {
            <button class="tab" class:active=move || same_section(&c.route.get(), &r2) on:click=move |_| c.go(r.clone())>
                <Icon name=icon />
                <span>{label}</span>
            </button>
        }
    };
    view! {
        <nav class="bottom-nav" aria-label="Main">
            {tab(Route::Map, "map", "Map")}
            {tab(Route::Apps, "layers", "Apps")}
            {tab(Route::Releases, "release", "Releases")}
            <button class="tab" class:active=move || c.tray.get() on:click=move |_| c.tray.update(|t| *t = !*t)>
                <Icon name="bell" />
                <span>"Alerts"</span>
                {move || (count.get() > 0).then(|| view! { <span class="tab-count num">{count.get()}</span> })}
            </button>
            <button class="tab" on:click=move |_| c.more.set(true)>
                <Icon name="more" />
                <span>"More"</span>
            </button>
        </nav>
    }
}

#[component]
fn MoreSheet() -> impl IntoView {
    let c = ctx();
    move || {
        c.more.get().then(|| {
            let close = Callback::new(move |_| c.more.set(false));
            view! {
                <Modal label="All screens" on_close=close class="sheet">
                    <header class="modal-head">
                        <h2>"Go to"</h2>
                        <button class="icon-btn" aria-label="Close" on:click=move |_| c.more.set(false)><Icon name="x" /></button>
                    </header>
                    <div class="more-grid">
                        {nav_items().into_iter().map(|i| {
                            let r = i.route.clone();
                            view! {
                                <button class="more-item" on:click=move |_| { c.more.set(false); c.go(r.clone()); }>
                                    <Icon name=i.icon />
                                    <span>{i.label}</span>
                                </button>
                            }
                        }).collect_view()}
                        <button class="more-item" on:click=move |_| { c.more.set(false); c.go(Route::Conflicts); }>
                            <Icon name="conflict" /><span>"Conflicts"</span>
                        </button>
                        <button class="more-item" on:click=move |_| { c.more.set(false); c.palette.set(true); }>
                            <Icon name="search" /><span>"Search"</span>
                        </button>
                        <button class="more-item" on:click=move |_| c.set_theme(c.theme.get_untracked().next())>
                            <Icon name="sun" /><span>{move || c.theme.get().label()}</span>
                        </button>
                        <button class="more-item" on:click=move |_| { c.more.set(false); sign_out(); }>
                            <Icon name="logout" /><span>{if c.demo { "Leave demo" } else { "Sign out" }}</span>
                        </button>
                    </div>
                </Modal>
            }
        })
    }
}

#[component]
fn SplitBanner() -> impl IntoView {
    let c = ctx();
    let split = Memo::new(move |_| {
        c.overview.with(|o| {
            o.as_ref()
                .map(|o| (o.split.clone(), o.journal.conflicts))
                .filter(|(s, _)| s.split)
        })
    });
    move || {
        split.get().map(|(s, conflicts)| {
            let now = c.clock.get();
            let names: Vec<String> = s
                .unreachable
                .iter()
                .map(|u| match u.since_ms {
                    Some(t) => format!("{} since {} ({})", u.cell, fmt::clock(t), fmt::span(now.saturating_sub(t))),
                    None => format!("{} (never reached)", u.cell),
                })
                .collect();
            let first = s.unreachable.first().map(|u| u.cell.clone());
            view! {
                <div class="split-banner" role="status">
                    <Icon name="split" />
                    <p>
                        <strong>"Split. "</strong>
                        {format!("{} unreachable: ", fmt::plural(s.unreachable.len() as u64, "cell is", "cells are"))}
                        <span class="split-cells">{names.join(", ")}</span>
                        <span class="split-more">
                            {format!(". {} reachable keep full rights; changes merge when they reconnect. Failover and removals ask for confirmation.", fmt::plural(s.reachable.len() as u64, "cell", "cells"))}
                        </span>
                    </p>
                    <span class="grow"></span>
                    {first.map(|f| view! { <button class="btn sm ghost-on-color" on:click=move |_| c.go(Route::Cell(f.clone()))>"Show"</button> })}
                    <button class="btn sm ghost-on-color" on:click=move |_| c.go(Route::Conflicts)>
                        {format!("Conflicts ({conflicts})")}
                    </button>
                </div>
            }
        })
    }
}

#[derive(Clone, PartialEq)]
enum DrawerKind {
    None,
    Cell(String),
    Server(String),
}

#[component]
fn DrawerHost() -> impl IntoView {
    let c = ctx();
    let kind = Memo::new(move |_| match c.route.get() {
        Route::Cell(id) => DrawerKind::Cell(id),
        Route::Server(id) => DrawerKind::Server(id),
        _ => DrawerKind::None,
    });
    move || match kind.get() {
        DrawerKind::None => ().into_any(),
        DrawerKind::Cell(id) => view! { <cell::CellPanel id=id /> }.into_any(),
        DrawerKind::Server(id) => view! { <server::ServerPanel id=id /> }.into_any(),
    }
}

#[derive(Clone, PartialEq)]
enum PageKind {
    None,
    Apps,
    Releases,
    Apm,
    Trace(String),
    Logs,
    Journal(bool),
    Costs,
    Admins,
    Secrets,
    Drills,
    Network,
    Data,
    Alerting,
    Upgrades,
    Units,
}

#[component]
fn PageHost() -> impl IntoView {
    let c = ctx();
    let kind = Memo::new(move |_| match c.route.get() {
        Route::Apps => PageKind::Apps,
        Route::Releases => PageKind::Releases,
        Route::Apm => PageKind::Apm,
        Route::Trace(id) => PageKind::Trace(id),
        Route::Logs => PageKind::Logs,
        Route::Journal => PageKind::Journal(false),
        Route::Conflicts => PageKind::Journal(true),
        Route::Costs => PageKind::Costs,
        Route::Admins => PageKind::Admins,
        Route::Secrets => PageKind::Secrets,
        Route::Drills => PageKind::Drills,
        Route::Network => PageKind::Network,
        Route::Data => PageKind::Data,
        Route::Alerting => PageKind::Alerting,
        Route::Upgrades => PageKind::Upgrades,
        Route::Units => PageKind::Units,
        _ => PageKind::None,
    });
    move || match kind.get() {
        PageKind::None => ().into_any(),
        PageKind::Apps => view! { <apps::AppsPage /> }.into_any(),
        PageKind::Releases => view! { <releases::ReleasesPage /> }.into_any(),
        PageKind::Apm => view! { <apm::ApmPage /> }.into_any(),
        PageKind::Trace(id) => view! { <apm::TracePage id=id /> }.into_any(),
        PageKind::Logs => view! { <logs::LogsPage /> }.into_any(),
        PageKind::Journal(conflicts) => {
            view! { <journal::JournalPage conflicts=conflicts /> }.into_any()
        }
        PageKind::Costs => view! { <costs::CostsPage /> }.into_any(),
        PageKind::Admins => view! { <admins::AdminsPage /> }.into_any(),
        PageKind::Secrets => view! { <secrets::SecretsPage /> }.into_any(),
        PageKind::Drills => view! { <drills::DrillsPage /> }.into_any(),
        PageKind::Network => view! { <network::NetworkPage /> }.into_any(),
        PageKind::Data => view! { <data::DataPage /> }.into_any(),
        PageKind::Alerting => view! { <alerting::AlertingPage /> }.into_any(),
        PageKind::Upgrades => view! { <upgrades::UpgradesPage /> }.into_any(),
        PageKind::Units => view! { <units::UnitsPage /> }.into_any(),
    }
}

#[component]
pub fn Page(
    #[prop(into)] title: String,
    #[prop(optional, into)] sub: String,
    #[prop(optional, into)] actions: Option<ViewFn>,
    children: Children,
) -> impl IntoView {
    let c = ctx();
    focus_id("page-title");
    view! {
        <div class="page" role="region" aria-labelledby="page-title">
            <header class="page-head">
                <button class="icon-btn back" aria-label="Back to the map (Esc)" on:click=move |_| c.go(Route::Map)>
                    <Icon name="map" />
                </button>
                <div class="page-titles">
                    <h1 id="page-title" tabindex="-1">{title}</h1>
                    {(!sub.is_empty()).then(|| view! { <p class="muted">{sub.clone()}</p> })}
                </div>
                <span class="grow"></span>
                <div class="page-actions">{actions.map(|a| a.run())}</div>
            </header>
            <div class="page-body">{children()}</div>
        </div>
    }
}

#[component]
fn AlertsTray() -> impl IntoView {
    let c = ctx();
    let alerts = Memo::new(move |_| {
        c.overview
            .with(|o| o.as_ref().map(|o| o.alerts.clone()).unwrap_or_default())
    });
    Effect::new(move |_| {
        if c.tray.get() {
            focus_id("tray-title");
        }
    });
    view! {
        <Show when=move || c.tray.get()>
            <aside class="tray" aria-labelledby="tray-title">
                <header class="drawer-head">
                    <Icon name="bell" />
                    <h2 id="tray-title" tabindex="-1">"Alerts"</h2>
                    <span class="count">{move || alerts.get().len()}</span>
                    <span class="grow"></span>
                    <button class="icon-btn" aria-label="Close alerts (Esc)" on:click=move |_| c.tray.set(false)><Icon name="x" /></button>
                </header>
                <div class="drawer-scroll">
                    {move || {
                        let list = alerts.get();
                        if list.is_empty() {
                            return view! {
                                <Empty title="All quiet" text="No active alerts in the comb." icon="healthy">
                                    <button class="btn sm ghost" on:click=move |_| { c.tray.set(false); c.go_tab(Route::Alerting, "channels"); }>"Alert channels and on-duty"</button>
                                </Empty>
                            }.into_any();
                        }
                        view! {
                            <ul class="alert-list">
                                <For each=move || alerts.get() key=|a| (a.id.clone(), a.acked.is_some(), a.deliveries.len()) let:a>
                                    <AlertRow a=a />
                                </For>
                            </ul>
                        }.into_any()
                    }}
                </div>
                <footer class="tray-foot">
                    <button class="btn sm ghost" on:click=move |_| { c.tray.set(false); c.go(Route::Alerting); }>
                        <Icon name="bell" />"Channels, deliveries and on-duty"
                    </button>
                </footer>
            </aside>
        </Show>
    }
}

#[component]
pub fn AlertRow(a: Alert) -> impl IntoView {
    let c = ctx();
    let cell = a.cell.clone();
    let server = a.server.clone();
    let a2 = a.clone();
    let raised = a.raised.wall_ms;
    let acked = a.acked.clone();
    let resolved = a.resolved.map(|r| r.wall_ms);
    let id = a.id.clone();
    let busy = RwSignal::new(false);
    let names = Memo::new(move |_| {
        c.state.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.channels
                        .values()
                        .map(|ch| (ch.id.clone(), ch.name.clone()))
                        .collect::<std::collections::BTreeMap<_, _>>()
                })
                .unwrap_or_default()
        })
    });
    let ack = move |_| {
        let id = id.clone();
        busy.set(true);
        spawn_local(async move {
            let path = format!("/ops/alerts/{}/ack", crate::api::q(&id));
            match crate::api::call("POST", &path, Some(&serde_json::json!({})), true).await {
                Ok(_) => {
                    c.toast(
                        Tone::Good,
                        "Acknowledged",
                        Some("Other admins see that you are on it; escalation stops.".into()),
                        None,
                    );
                    c.bump();
                    refresh_overview();
                    refresh_state();
                }
                Err(e) if e.code == "already_acknowledged" => {
                    c.toast(Tone::Info, "Already acknowledged", Some(e.text()), None);
                    refresh_overview();
                }
                Err(e) => c.toast(Tone::Bad, "Acknowledge failed", Some(e.text()), None),
            }
            busy.try_set(false);
        });
    };
    let mut deliveries = a.deliveries.clone();
    deliveries.sort_by_key(|d| std::cmp::Reverse(d.at));
    let mut latest: Vec<Delivery> = Vec::new();
    for d in deliveries {
        if !latest.iter().any(|x| x.channel == d.channel) {
            latest.push(d);
        }
    }
    view! {
        <li class=format!("alert-row s-{}", a.severity) class:acked=acked.is_some()>
            <span class="alert-icon"><Icon name=status_icon(&a.severity) /></span>
            <div class="alert-main">
                <p class="alert-text">{a.text.clone()}</p>
                <p class="muted small">
                    <span class="sev">{status_label(&a.severity)}</span>
                    " · "
                    {move || fmt::ago(raised, c.clock.get())}
                    {cell.clone().map(|cl| {
                        let cl2 = cl.clone();
                        view! {
                            " · "
                            <button class="link" on:click=move |_| { c.tray.set(false); c.go(Route::Cell(cl2.clone())); }>{cl}</button>
                        }
                    })}
                    {server.clone().map(|sv| {
                        let sv2 = sv.clone();
                        view! {
                            " · "
                            <button class="link mono" on:click=move |_| { c.tray.set(false); c.go(Route::Server(sv2.clone())); }>{sv}</button>
                        }
                    })}
                </p>
                {acked.clone().map(|k| view! {
                    <p class="ack-line small">
                        <Icon name="ack" />
                        "Acknowledged by " <strong>{k.admin.clone()}</strong> " · " {move || fmt::ago(k.at.wall_ms, c.clock.get())}
                    </p>
                })}
                {(!latest.is_empty()).then(|| view! {
                    <ul class="deliveries" aria-label="Deliveries by channel">
                        {latest.into_iter().map(|d| {
                            let name = names.with_untracked(|n| n.get(&d.channel).cloned()).unwrap_or_else(|| d.channel.clone());
                            let tip = format!("{} · {} · {}", name, if d.ok { "delivered" } else { "failed" }, d.detail);
                            view! {
                                <li class=if d.ok { "delivery ok" } else { "delivery bad" } title=tip>
                                    <Icon name=if d.ok { "check" } else { "x" } />
                                    <span>{name}</span>
                                    <span class="sr">{if d.ok { ": delivered" } else { ": failed" }}</span>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                })}
            </div>
            <div class="alert-actions">
                {resolved.map(|r| view! { <span class="chip t-good" title=fmt::stamp(r, c.clock.get_untracked())><Icon name="check" />{move || format!("Resolved {}", fmt::ago(r, c.clock.get()))}</span> })}
                {(acked.is_none() && resolved.is_none()).then(|| view! {
                    <button class="btn sm" disabled=move || busy.get() aria-busy=move || busy.get().to_string() on:click=ack title="Tell other admins you are on it">
                        <Icon name="ack" />"Ack"
                    </button>
                })}
                {resolved.is_none().then(|| view! { <button class="btn sm ghost" on:click=move |_| c.open(acts::resolve_alert(&a2))>"Resolve"</button> })}
            </div>
        </li>
    }
}
