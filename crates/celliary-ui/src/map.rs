use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Serialize;
use std::collections::BTreeMap;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/js/map.js")]
extern "C" {
    #[wasm_bindgen(catch)]
    async fn map_init(id: &str, on_select: &js_sys::Function) -> Result<JsValue, JsValue>;
    fn map_set_data(json: &str);
    fn map_theme();
    fn map_projection(on: bool);
    fn map_frame(
        west: f64,
        south: f64,
        east: f64,
        north: f64,
        right: f64,
        bottom: f64,
        max_zoom: f64,
    );
    fn map_fit(right: f64, bottom: f64);
    fn map_zoom(delta: f64);
    fn map_destroy();
}

#[derive(Serialize)]
struct MCell {
    id: String,
    name: String,
    lon: f64,
    lat: f64,
    status: String,
    sub: String,
    glyph: String,
    aria: String,
    selected: bool,
    reachable: bool,
    quarantined: bool,
    served_by: Option<String>,
    pick: Option<String>,
}

#[derive(Serialize)]
struct MLine {
    key: String,
    a: [f64; 2],
    b: [f64; 2],
    label: String,
    lost: bool,
    hot: bool,
    mode: String,
}

#[derive(Serialize)]
struct MSite {
    id: String,
    lon: f64,
    lat: f64,
    label: String,
    aria: String,
    down: bool,
}

#[derive(Serialize)]
struct MServer {
    id: String,
    lon: f64,
    lat: f64,
    ox: f64,
    oy: f64,
    state: String,
    aria: String,
    selected: bool,
    voter: bool,
}

#[derive(Serialize)]
struct MapData {
    cells: Vec<MCell>,
    faces: Vec<MLine>,
    guards: Vec<MLine>,
    links: Vec<MLine>,
    sites: Vec<MSite>,
    servers: Vec<MServer>,
}

fn phone() -> bool {
    window()
        .inner_width()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(1200.0)
        < 760.0
}

pub fn pads(drawer: bool) -> (f64, f64) {
    if !drawer {
        return (0.0, 0.0);
    }
    if phone() {
        let h = document()
            .get_element_by_id("world-map")
            .map(|e| e.client_height() as f64)
            .filter(|h| *h > 0.0)
            .unwrap_or(600.0);
        (0.0, h * 0.58)
    } else {
        (460.0, 0.0)
    }
}

fn build(c: Ctx, mesh: Option<Vec<Line>>) -> Option<String> {
    let route = c.route.get();
    let pick = c.pick.get();
    let state = c.state.get();
    c.overview.with(|o| {
        let o = o.as_ref()?;
        let sel_server = match &route {
            Route::Server(id) => Some(id.clone()),
            _ => None,
        };
        let sel_cell = match &route {
            Route::Cell(id) => Some(id.clone()),
            Route::Server(id) => state
                .as_ref()
                .and_then(|s| s.servers.get(id))
                .map(|s| s.cell.clone()),
            _ => None,
        };
        let geo: BTreeMap<&str, &CellCard> = o.cells.iter().map(|c| (c.id.as_str(), c)).collect();
        let mut cells = Vec::new();
        for card in &o.cells {
            let pick_mode = pick.as_ref().and_then(|p| {
                if p.cell == card.id {
                    Some("subject".to_string())
                } else {
                    p.guardians
                        .iter()
                        .find(|g| g.cell == card.id)
                        .map(|g| g.mode.clone())
                }
            });
            let glyph = if !card.reachable {
                "?"
            } else {
                match card.status.as_str() {
                    "outage" => "×",
                    "danger" => "!",
                    _ => "",
                }
            };
            let sub = if !card.reachable {
                "unreachable".to_string()
            } else if card.status == "healthy" {
                if card.quarantined.is_some() {
                    "quarantined".into()
                } else {
                    format!("{} servers", card.servers_total)
                }
            } else {
                card.status.clone()
            };
            let mut aria = format!("{}, {}", card.name, card.status);
            if !card.reachable {
                aria.push_str(", unreachable from here");
            }
            if let Some(r) = card.reasons.first() {
                aria.push_str(&format!(": {}", r.text));
            }
            if let Some(g) = &card.served_by {
                aria.push_str(&format!(", served by {g}"));
            }
            if card.quarantined.is_some() {
                aria.push_str(", quarantined");
            }
            if let Some(m) = &pick_mode {
                aria.push_str(&format!(", picked as {m}"));
            }
            cells.push(MCell {
                id: card.id.clone(),
                name: card.name.clone(),
                lon: card.geo.lon,
                lat: card.geo.lat,
                status: card.status.clone(),
                sub,
                glyph: glyph.into(),
                aria,
                selected: sel_cell.as_deref() == Some(card.id.as_str()),
                reachable: card.reachable,
                quarantined: card.quarantined.is_some(),
                served_by: card.served_by.clone(),
                pick: pick_mode,
            });
        }
        let mut faces = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let focus = sel_cell
            .clone()
            .or_else(|| o.me.as_ref().map(|m| m.cell.clone()));
        let pairs: Vec<&Line> = mesh
            .iter()
            .flatten()
            .chain(o.faces.iter())
            .filter(|f| f.from != f.to && focus.as_deref().is_none_or(|x| f.from == x || f.to == x))
            .collect();
        for f in pairs {
            let (Some(a), Some(b)) = (geo.get(f.from.as_str()), geo.get(f.to.as_str())) else {
                continue;
            };
            let key = if f.from < f.to {
                format!("{}|{}", f.from, f.to)
            } else {
                format!("{}|{}", f.to, f.from)
            };
            if !seen.insert(key.clone()) {
                continue;
            }
            let lost = !a.reachable || !b.reachable;
            let hot = sel_cell.as_deref().is_some_and(|s| s == a.id || s == b.id);
            faces.push(MLine {
                key,
                a: [a.geo.lon, a.geo.lat],
                b: [b.geo.lon, b.geo.lat],
                label: if lost {
                    "no answer".into()
                } else {
                    fmt::ms(f.rtt_ms)
                },
                lost,
                hot,
                mode: String::new(),
            });
        }
        let mut guards = Vec::new();
        let guard_src: Option<(String, Vec<Guardian>)> = match &pick {
            Some(p) => Some((p.cell.clone(), p.guardians.clone())),
            None => sel_cell
                .as_ref()
                .and_then(|s| geo.get(s.as_str()))
                .map(|c| (c.id.clone(), c.guardians.clone())),
        };
        if let Some((cell, gs)) = guard_src
            && let Some(a) = geo.get(cell.as_str())
        {
            for g in gs {
                if let Some(b) = geo.get(g.cell.as_str()) {
                    guards.push(MLine {
                        key: format!("{}>{}", a.id, b.id),
                        a: [a.geo.lon, a.geo.lat],
                        b: [b.geo.lon, b.geo.lat],
                        label: String::new(),
                        lost: false,
                        hot: false,
                        mode: g.mode.clone(),
                    });
                }
            }
        }
        let mut sites = Vec::new();
        let mut servers = Vec::new();
        let mut links = Vec::new();
        if let Some(st) = state.as_ref() {
            let mut by_site: BTreeMap<&str, Vec<&ServerInfo>> = BTreeMap::new();
            for s in st.live_servers() {
                by_site.entry(s.site.as_str()).or_default().push(s);
            }
            let mut cell_sites: BTreeMap<&str, Vec<&Site>> = BTreeMap::new();
            for site in st.sites.values() {
                cell_sites.entry(site.cell.as_str()).or_default().push(site);
                let list = by_site.get(site.id.as_str()).cloned().unwrap_or_default();
                let reachable = geo.get(site.cell.as_str()).is_none_or(|c| c.reachable);
                let down = !list.is_empty() && list.iter().all(|s| s.state.state != "active");
                sites.push(MSite {
                    id: site.id.clone(),
                    lon: site.geo.lon,
                    lat: site.geo.lat,
                    label: format!("{} · {}", site.id, site.name),
                    aria: format!(
                        "Site {} in {}, {} servers{}",
                        site.id,
                        site.name,
                        list.len(),
                        if down { ", down" } else { "" }
                    ),
                    down,
                });
                let n = list.len().max(1) as f64;
                let r = if list.len() > 4 { 30.0 } else { 26.0 };
                for (i, s) in list.iter().enumerate() {
                    let ang = (-90.0 + i as f64 * 360.0 / n).to_radians();
                    let state = if !reachable {
                        "unknown".to_string()
                    } else {
                        s.state.state.clone()
                    };
                    servers.push(MServer {
                        id: s.id.clone(),
                        lon: site.geo.lon,
                        lat: site.geo.lat,
                        ox: (r * ang.cos()).round(),
                        oy: (r * ang.sin()).round(),
                        aria: format!("Server {}, {}, roles {}", s.id, state, s.roles.join(", ")),
                        state,
                        selected: sel_server.as_deref() == Some(s.id.as_str()),
                        voter: s.has("voter"),
                    });
                }
            }
            for list in cell_sites.values() {
                for i in 0..list.len() {
                    for j in (i + 1)..list.len() {
                        links.push(MLine {
                            key: format!("{}-{}", list[i].id, list[j].id),
                            a: [list[i].geo.lon, list[i].geo.lat],
                            b: [list[j].geo.lon, list[j].geo.lat],
                            label: String::new(),
                            lost: false,
                            hot: false,
                            mode: String::new(),
                        });
                    }
                }
            }
        }
        serde_json::to_string(&MapData {
            cells,
            faces,
            guards,
            links,
            sites,
            servers,
        })
        .ok()
    })
}

fn on_select(kind: String, id: String) {
    let c = ctx();
    if let Some(p) = c.pick.get_untracked() {
        if kind == "cell" {
            if id == p.cell {
                return;
            }
            c.pick.update(|p| {
                if let Some(p) = p {
                    match p.guardians.iter().position(|g| g.cell == id) {
                        Some(i) if p.guardians[i].mode == "hot" => {
                            p.guardians[i].mode = "cold".into()
                        }
                        Some(i) => {
                            p.guardians.remove(i);
                        }
                        None => p.guardians.push(Guardian {
                            cell: id.clone(),
                            mode: "hot".into(),
                        }),
                    }
                }
            });
        }
        return;
    }
    match kind.as_str() {
        "cell" => c.go(Route::Cell(id)),
        "server" => c.go(Route::Server(id)),
        "site" => {
            let cell = c.state.with_untracked(|s| {
                s.as_ref()
                    .and_then(|s| s.sites.get(&id))
                    .map(|x| x.cell.clone())
            });
            if let Some(cell) = cell {
                c.go(Route::Cell(cell));
            }
        }
        _ => {}
    }
}

#[component]
pub fn WorldMap() -> impl IntoView {
    let c = ctx();
    let ready = RwSignal::new(false);
    let failed: RwSignal<Option<String>> = RwSignal::new(None);
    request_animation_frame(move || {
        spawn_local(async move {
            let cb = Closure::<dyn FnMut(String, String)>::new(on_select);
            let f: js_sys::Function = cb.into_js_value().unchecked_into();
            match map_init("world-map", &f).await {
                Ok(v) if v.as_bool() == Some(true) => {
                    ready.try_set(true);
                }
                Ok(_) => {
                    failed.try_set(Some("The map container was not found.".into()));
                }
                Err(e) => {
                    let msg = e
                        .as_string()
                        .or_else(|| {
                            js_sys::Reflect::get(&e, &"message".into())
                                .ok()
                                .and_then(|m| m.as_string())
                        })
                        .unwrap_or_else(|| "unknown error".into());
                    failed.try_set(Some(format!("The map did not load: {msg}")));
                }
            }
        });
    });
    on_cleanup(map_destroy);

    let mesh = fetch_on::<Latency>(|| Some("/latency".into()), Every::Slow);
    Effect::new(move |_| {
        let data = build(c, mesh.with(|m| m.data.as_ref().map(|d| d.cells.clone())));
        if ready.get()
            && let Some(d) = data
        {
            map_set_data(&d);
        }
    });
    Effect::new(move |_| {
        c.dark.track();
        if ready.get() {
            request_animation_frame(map_theme);
        }
    });
    Effect::new(move |_| {
        let g = c.globe.get();
        if ready.get() {
            map_projection(g);
        }
    });
    let fitted = StoredValue::new(false);
    let flown: StoredValue<Option<String>> = StoredValue::new(None);
    let away = StoredValue::new(false);
    Effect::new(move |_| {
        if !ready.get() {
            return;
        }
        let route = c.route.get();
        let have = c.overview.with(|o| o.is_some());
        let have_state = c.state.with(|s| s.is_some());
        if !have {
            return;
        }
        let target = match &route {
            Route::Cell(id) => c
                .overview
                .with_untracked(|o| {
                    o.as_ref()
                        .and_then(|o| o.cells.iter().find(|x| &x.id == id))
                        .map(|x| x.geo)
                })
                .map(|g| {
                    let mut pts = vec![g];
                    c.state.with_untracked(|s| {
                        if let Some(s) = s.as_ref() {
                            pts.extend(s.sites.values().filter(|x| &x.cell == id).map(|x| x.geo));
                        }
                    });
                    (format!("c:{id}:{}", pts.len()), pts, 11.5)
                }),
            Route::Server(id) if have_state => c.state.with_untracked(|s| {
                let s = s.as_ref()?;
                let srv = s.servers.get(id)?;
                let site = s.sites.get(&srv.site)?;
                Some((format!("s:{id}"), vec![site.geo], 12.0))
            }),
            _ => None,
        };
        match target {
            Some((key, pts, z)) => {
                if flown.get_value().as_deref() != Some(key.as_str()) {
                    flown.set_value(Some(key));
                    away.set_value(true);
                    let (r, b) = pads(true);
                    let west = pts.iter().map(|g| g.lon).fold(f64::INFINITY, f64::min);
                    let east = pts.iter().map(|g| g.lon).fold(f64::NEG_INFINITY, f64::max);
                    let south = pts.iter().map(|g| g.lat).fold(f64::INFINITY, f64::min);
                    let north = pts.iter().map(|g| g.lat).fold(f64::NEG_INFINITY, f64::max);
                    map_frame(west, south, east, north, r, b, z);
                }
            }
            None => {
                flown.set_value(None);
                if !fitted.get_value() {
                    fitted.set_value(true);
                    request_animation_frame(|| map_fit(0.0, 0.0));
                } else if route == Route::Map && away.get_value() {
                    away.set_value(false);
                    request_animation_frame(|| map_fit(0.0, 0.0));
                }
            }
        }
    });
    Effect::new(move |_| {
        if let Some((_, cmd)) = c.map_cmd.get() {
            if !ready.get_untracked() {
                return;
            }
            let drawer = matches!(c.route.get_untracked(), Route::Cell(_) | Route::Server(_));
            let (r, b) = pads(drawer);
            match cmd {
                MapCmd::Fit => map_fit(r, b),
                MapCmd::ZoomIn => map_zoom(1.0),
                MapCmd::ZoomOut => map_zoom(-1.0),
            }
        }
    });

    let covered = Memo::new(move |_| {
        !matches!(
            c.route.get(),
            Route::Map | Route::Cell(_) | Route::Server(_)
        )
    });
    view! {
        <div class="map-wrap" inert=move || covered.get() aria-hidden=move || covered.get().then_some("true")>
            <div id="world-map" class="map" role="region" aria-label="World map of cells. Tab to reach the cells; arrow keys pan when the map has focus."></div>
            <Show when=move || !ready.get() && failed.get().is_none()>
                <div class="map-loading" aria-hidden="true">
                    <div class="map-loading-hex"><Icon name="hex" /></div>
                </div>
            </Show>
            {move || failed.get().map(|f| view! { <div class="map-failed"><Empty title="The map is not available" text=f icon="map" /></div> })}
            <Summary />
            <Legend />
            <MapControls />
            <PickBar />
        </div>
    }
}

#[component]
fn Summary() -> impl IntoView {
    let c = ctx();
    let counts = Memo::new(move |_| {
        c.overview.with(|o| {
            o.as_ref().map(|o| {
                let n = |s: &str| o.cells.iter().filter(|c| c.status == s).count();
                (
                    o.cells.len(),
                    n("healthy"),
                    n("danger"),
                    n("outage"),
                    o.servers,
                    o.levels,
                    o.apps,
                    o.monthly_cost.clone(),
                    o.journal.uncommitted,
                    o.comb
                        .as_ref()
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| "Comb".into()),
                )
            })
        })
    });
    view! {
        <section class="map-card summary" class:tucked=move || matches!(c.route.get(), Route::Cell(_) | Route::Server(_)) aria-label="Comb summary">
            {move || match counts.get() {
                None => view! { <Skeleton lines=3 /> }.into_any(),
                Some((cells, ok, danger, outage, servers, levels, apps, cost, pending, name)) => view! {
                    <div class="summary-head">
                        <h1>{name}</h1>
                        <span class="muted">{fmt::plural(cells as u64, "cell", "cells")}</span>
                    </div>
                    <div class="summary-status">
                        <span class="dot-stat s-healthy"><Icon name="healthy" /><b class="num">{ok}</b>" healthy"</span>
                        {(danger > 0).then(|| view! { <span class="dot-stat s-danger"><Icon name="danger" /><b class="num">{danger}</b>" in danger"</span> })}
                        {(outage > 0).then(|| view! { <span class="dot-stat s-outage"><Icon name="outage" /><b class="num">{outage}</b>" in outage"</span> })}
                    </div>
                    <dl class="summary-grid">
                        <div><dt>"Servers"</dt><dd class="num">{servers}</dd></div>
                        <div><dt>"Levels"</dt><dd class="num">{levels}</dd></div>
                        <div><dt>"Apps"</dt><dd class="num">{apps}</dd></div>
                        <div><dt>"Per month"</dt><dd class="num">{fmt::monies(&cost)}</dd></div>
                    </dl>
                    {(pending > 0).then(|| view! {
                        <p class="pending-note"><Icon name="clock" />{fmt::plural(pending, "change waits", "changes wait")}" for a second site"</p>
                    })}
                }.into_any(),
            }}
        </section>
    }
}

#[component]
fn Legend() -> impl IntoView {
    let open = RwSignal::new(false);
    view! {
        <div class="map-card legend" class:open=move || open.get()>
            <button class="legend-toggle" aria-expanded=move || open.get().to_string() on:click=move |_| open.update(|o| *o = !*o)>
                <Icon name="info" />
                <span>"Legend"</span>
            </button>
            <Show when=move || open.get()>
                <ul class="legend-list">
                    <li><span class="lg-hex s-healthy"></span>"Healthy"</li>
                    <li><span class="lg-hex s-danger">"!"</span>"Danger: works, has a problem"</li>
                    <li><span class="lg-hex s-outage">"×"</span>"Outage: does not work"</li>
                    <li><span class="lg-hex is-lost">"?"</span>"Unreachable from here"</li>
                    <li><span class="lg-hex is-quarantined"></span>"Quarantined"</li>
                    <li><span class="lg-hex is-served"></span>"Served by a guardian"</li>
                    <li><span class="lg-line"></span>"Face, with round trip"</li>
                    <li><span class="lg-line lost"></span>"Face that does not answer"</li>
                    <li><span class="lg-line guard"></span>"Guardian of the selected cell"</li>
                </ul>
                <p class="credit">"MapLibre · Natural Earth"</p>
            </Show>
        </div>
    }
}

#[component]
fn MapControls() -> impl IntoView {
    let c = ctx();
    view! {
        <div class="map-controls" role="group" aria-label="Map controls">
            <button class="icon-btn" aria-label="Zoom in" title="Zoom in (+)" on:click=move |_| c.map(MapCmd::ZoomIn)><Icon name="plus" /></button>
            <button class="icon-btn" aria-label="Zoom out" title="Zoom out (-)" on:click=move |_| c.map(MapCmd::ZoomOut)><Icon name="minus" /></button>
            <button class="icon-btn" aria-label="Show the whole comb" title="Show the whole comb (f)" on:click=move |_| c.map(MapCmd::Fit)><Icon name="fit" /></button>
            <button
                class="icon-btn"
                class:on=move || c.globe.get()
                aria-pressed=move || c.globe.get().to_string()
                aria-label="Globe view"
                title="Globe view (o)"
                on:click=move |_| {
                    let g = !c.globe.get_untracked();
                    c.globe.set(g);
                    save(false, "celliary.globe", if g { Some("1") } else { None });
                }
            >
                <Icon name="globe" />
            </button>
        </div>
    }
}

#[component]
fn PickBar() -> impl IntoView {
    let c = ctx();
    view! {
        {move || c.pick.get().map(|p| {
            let cell = p.cell.clone();
            let gs = p.guardians.clone();
            let review = move |_| {
                if let Some(p) = c.pick.get_untracked() {
                    c.pick.set(None);
                    c.open(acts::set_guardians(&p.cell, &p.guardians));
                }
            };
            view! {
                <div class="pick-bar" role="region" aria-label="Pick guardians">
                    <div class="pick-head">
                        <Icon name="shield" />
                        <p>
                            <strong>"Guardians of " {cell.clone()}</strong>
                            <span class="muted">"Click cells on the map: first hot, again cold, a third time removes."</span>
                        </p>
                    </div>
                    <ul class="pick-list">
                        {if gs.is_empty() {
                            view! { <li class="muted">"No guardian picked."</li> }.into_any()
                        } else {
                            gs.into_iter().map(|g| {
                                let id = g.cell.clone();
                                let id2 = g.cell.clone();
                                let mode = g.mode.clone();
                                let km = c.overview.with_untracked(|o| {
                                    let o = o.as_ref()?;
                                    let a = o.cells.iter().find(|x| x.id == cell)?;
                                    let b = o.cells.iter().find(|x| x.id == id)?;
                                    Some(a.geo.km(&b.geo))
                                });
                                view! {
                                    <li class=format!("pick-item m-{mode}")>
                                        <span class="pick-name">{id.clone()}</span>
                                        <button
                                            class="chip-btn"
                                            aria-label=format!("{id}: {mode}. Switch mode")
                                            on:click=move |_| on_select("cell".into(), id2.clone())
                                        >
                                            {fmt::title(&mode)}
                                        </button>
                                        {km.map(|k| view! { <span class="muted num">{format!("{k:.0} km")}</span> })}
                                        <button class="icon-btn sm" aria-label=format!("Remove {id}") on:click=move |_| {
                                            let id = id.clone();
                                            c.pick.update(|p| if let Some(p) = p { p.guardians.retain(|g| g.cell != id) });
                                        }><Icon name="x" /></button>
                                    </li>
                                }
                            }).collect_view().into_any()
                        }}
                    </ul>
                    <div class="pick-actions">
                        <button class="btn ghost" on:click=move |_| c.pick.set(None)>"Cancel"</button>
                        <button class="btn primary" on:click=review>"Review"</button>
                    </div>
                </div>
            }
        })}
    }
}
