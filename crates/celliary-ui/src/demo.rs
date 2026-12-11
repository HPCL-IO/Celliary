use crate::api::ApiErr;
use crate::dto::*;
use crate::fmt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

mod extra;

#[derive(Deserialize, Default)]
#[serde(default)]
struct Fixture {
    base_ms: u64,
    me: Me,
    admin: AdminInfo,
    state: CombState,
    reports: BTreeMap<String, ServerReport>,
    assignments: Vec<Assignment>,
    unplaced: Vec<Unplaced>,
    unreachable: Vec<Unreachable>,
    faces: Vec<Line>,
    journal: Vec<JournalRow>,
    apm: Value,
    logs: Vec<Value>,
}

struct World {
    me: Me,
    admin: AdminInfo,
    state: CombState,
    reports: BTreeMap<String, ServerReport>,
    assignments: Vec<Assignment>,
    unplaced: Vec<Unplaced>,
    unreachable: Vec<Unreachable>,
    faces: Vec<Line>,
    journal: Vec<JournalRow>,
    apm: Value,
    logs: Vec<Value>,
    version: u64,
    ticks: u64,
    pending: Vec<(EntryId, u64)>,
    paces: BTreeMap<String, (u64, u64)>,
    base: BTreeMap<String, (f64, f64)>,
    seq: u64,
    extra: extra::Extra,
}

thread_local! {
    static WORLD: RefCell<Option<World>> = const { RefCell::new(None) };
}

const SILENT_OUTAGE_MS: u64 = 3_600_000;
const DEAD_AFTER_MS: u64 = 120_000;

fn rnd() -> f64 {
    js_sys::Math::random()
}

fn now() -> u64 {
    fmt::now_ms()
}

fn shift(v: &mut Value, delta: i64, key: Option<&str>) {
    const KEYS: [&str; 5] = ["wall_ms", "at_ms", "since_ms", "until_ms", "ts_ms"];
    match v {
        Value::Object(m) => {
            let seen = key == Some("seen");
            for (k, x) in m.iter_mut() {
                if (KEYS.contains(&k.as_str()) || seen) && x.is_u64() {
                    let n = x.as_u64().unwrap_or(0) as i64 + delta;
                    *x = json!(n.max(0) as u64);
                } else {
                    shift(x, delta, Some(k));
                }
            }
        }
        Value::Array(a) => {
            for x in a.iter_mut() {
                shift(x, delta, key);
            }
        }
        _ => {}
    }
}

pub async fn load() -> Result<(), String> {
    let w = web_sys::window().ok_or("no window")?;
    let resp = JsFuture::from(w.fetch_with_str("fixtures/demo.json"))
        .await
        .map_err(|_| "the demo data did not load".to_string())?;
    let resp: web_sys::Response = resp.dyn_into().map_err(|_| "bad response".to_string())?;
    if !resp.ok() {
        return Err(format!("the demo data did not load ({})", resp.status()));
    }
    let text = JsFuture::from(resp.text().map_err(|_| "bad body".to_string())?)
        .await
        .map_err(|_| "bad body".to_string())?;
    let text = text.as_string().unwrap_or_default();
    let mut v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let base = v.get("base_ms").and_then(Value::as_u64).unwrap_or(0);
    let delta = now() as i64 - base as i64;
    shift(&mut v, delta, None);
    let f: Fixture = serde_json::from_value(v).map_err(|e| e.to_string())?;
    let _ = f.base_ms;
    let mut paces = BTreeMap::new();
    for r in f.state.releases.values() {
        if !matches!(r.state.state.as_str(), "done" | "rolled_back") {
            paces.insert(
                r.id.clone(),
                (if r.level == "staging" { 20 } else { 40 }, 0),
            );
        }
    }
    let base = f
        .reports
        .iter()
        .map(|(k, r)| {
            (
                k.clone(),
                (
                    r.observation.cpu_percent as f64,
                    r.observation.memory_percent as f64,
                ),
            )
        })
        .collect();
    let pending = f
        .journal
        .iter()
        .filter(|r| !r.committed && r.rejected.is_none())
        .map(|r| (r.entry.id.clone(), 0))
        .collect();
    let seq = f
        .journal
        .iter()
        .filter(|r| r.entry.id.origin == f.me.server)
        .map(|r| r.entry.id.seq)
        .max()
        .unwrap_or(0)
        + 1000;
    let mut world = World {
        me: f.me,
        admin: f.admin,
        state: f.state,
        reports: f.reports,
        assignments: f.assignments,
        unplaced: f.unplaced,
        unreachable: f.unreachable,
        faces: f.faces,
        journal: f.journal,
        apm: f.apm,
        logs: f.logs,
        version: 1,
        ticks: 0,
        pending,
        paces,
        base,
        seq,
        extra: extra::Extra::default(),
    };
    extra::seed(&mut world);
    WORLD.with(|cell| *cell.borrow_mut() = Some(world));
    Ok(())
}

pub fn admin() -> Option<AdminInfo> {
    WORLD.with(|w| w.borrow().as_ref().map(|w| w.admin.clone()))
}

pub async fn wait() {
    crate::api::sleep(60 + (rnd() * 160.0) as i32).await;
}

pub fn handle(method: &str, path: &str, body: Option<&Value>) -> Result<Value, ApiErr> {
    WORLD.with(|cell| {
        let mut guard = cell.borrow_mut();
        match guard.as_mut() {
            Some(w) => w.route(method, path, body),
            None => Err(ApiErr::new(503, "unavailable", "the demo is still loading")),
        }
    })
}

pub fn tick() -> bool {
    WORLD.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .map(|w| w.tick())
            .unwrap_or(false)
    })
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn query(q: &str) -> BTreeMap<String, String> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let dec = |x: &str| {
                js_sys::decode_uri_component(&x.replace('+', " "))
                    .map(String::from)
                    .unwrap_or_else(|_| x.to_string())
            };
            (dec(k), dec(v))
        })
        .collect()
}

fn not_found(what: &str) -> ApiErr {
    ApiErr::new(404, "not_found", what)
}

fn to<T: serde::Serialize>(v: &T) -> Result<Value, ApiErr> {
    serde_json::to_value(v).map_err(|e| ApiErr::new(500, "internal", e.to_string()))
}

fn severity_rank(s: &str) -> u8 {
    match s {
        "critical" => 2,
        "warning" => 1,
        _ => 0,
    }
}

fn status_name(r: u8) -> &'static str {
    match r {
        2 => "outage",
        1 => "danger",
        _ => "healthy",
    }
}

fn reason(kind: &str, text: impl Into<String>) -> Reason {
    Reason {
        kind: kind.into(),
        text: text.into(),
    }
}

impl World {
    fn route(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, ApiErr> {
        let (p, q) = path.split_once('?').unwrap_or((path, ""));
        let q = query(q);
        let seg: Vec<&str> = p.trim_matches('/').split('/').collect();
        let empty = Value::Null;
        let body = body.unwrap_or(&empty);
        match (method, seg.as_slice()) {
            ("GET", ["health"]) => Ok(
                json!({ "ok": true, "server": self.me.server, "cell": self.me.cell, "version": "1.0.0", "now_ms": now() }),
            ),
            ("GET", ["me"]) => {
                Ok(json!({ "admin": self.admin, "server": self.me.server, "cell": self.me.cell }))
            }
            ("POST", ["login"]) => Ok(
                json!({ "token": "demo", "expires_ms": now() + 43_200_000, "admin": self.admin }),
            ),
            ("POST", ["logout"]) => Ok(Value::Null),
            ("GET", ["overview"]) => to(&self.overview()),
            ("GET", ["state"]) => to(&self.state),
            ("GET", ["cells", id]) => self
                .cell_detail(id)
                .ok_or_else(|| not_found(&format!("no cell {id}")))
                .and_then(|d| to(&d)),
            ("GET", ["servers", id]) => self
                .server_detail(id)
                .ok_or_else(|| not_found(&format!("no server {id}")))
                .and_then(|d| to(&d)),
            ("GET", ["journal"]) => self.journal_page(&q),
            ("GET", ["conflicts"]) => to(&self.state.conflicts),
            ("POST", ["actions", "preview"]) => {
                let action = body.get("action").cloned().unwrap_or(Value::Null);
                let confirmed = body
                    .get("split_confirmed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                to(&self.preview(&action, confirmed))
            }
            ("POST", ["actions"]) => {
                let action = body.get("action").cloned().unwrap_or(Value::Null);
                let confirmed = body
                    .get("split_confirmed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.act(action, confirmed)
            }
            ("GET", ["latency"]) => Ok(self.latency_view()),
            ("GET", ["costs"]) => to(&self.costs()),
            ("GET", ["placement"]) => {
                let cell = q.get("cell");
                let a: Vec<&Assignment> = self
                    .assignments
                    .iter()
                    .filter(|a| cell.is_none_or(|c| &a.cell == c))
                    .collect();
                let u: Vec<&Unplaced> = self
                    .unplaced
                    .iter()
                    .filter(|a| cell.is_none_or(|c| &a.cell == c))
                    .collect();
                Ok(json!({ "assignments": a, "unplaced": u }))
            }
            ("POST", ["manifests", "validate"]) => Ok(validate(
                s(body, "format"),
                body.get("name").and_then(Value::as_str).unwrap_or("app"),
                s(body, "text"),
            )),
            ("GET", ["apm", "services"]) => {
                Ok(json!({ "rows": self.apm.get("services").cloned().unwrap_or(json!([])) }))
            }
            ("GET", ["apm", "map"]) => Ok(self.apm.get("map").cloned().unwrap_or(json!({}))),
            ("GET", ["apm", "traces", id]) => self
                .apm
                .get("traces")
                .and_then(|t| t.get(*id))
                .cloned()
                .ok_or_else(|| not_found("no such trace")),
            ("GET", ["apm", "slow"]) => {
                let svc = q.get("service").cloned().unwrap_or_default();
                let mut rows: Vec<Value> = self
                    .apm
                    .get("slow")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|r| {
                        svc.is_empty()
                            || s(r, "service") == svc
                            || self.trace_touches(s(r, "trace_id"), &svc)
                    })
                    .collect();
                rows.sort_by(|a, b| {
                    b.get("duration_ms")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0)
                        .total_cmp(&a.get("duration_ms").and_then(Value::as_f64).unwrap_or(0.0))
                });
                Ok(json!({ "rows": rows }))
            }
            ("GET", ["apm", "errors"]) => {
                let svc = q.get("service").cloned().unwrap_or_default();
                let rows: Vec<Value> = self
                    .apm
                    .get("errors")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|r| svc.is_empty() || s(r, "service") == svc)
                    .collect();
                Ok(json!({ "rows": rows }))
            }
            ("GET", ["logs"]) => Ok(self.logs(&q)),
            ("GET", ["metrics", "node"]) => Ok(self.series(
                q.get("server").map(String::as_str).unwrap_or(""),
                q.get("metric").map(String::as_str).unwrap_or("cpu"),
            )),
            _ => self
                .route_extra(method, seg.as_slice(), &q, body)
                .unwrap_or_else(|| Err(not_found(&format!("no route {method} {p}")))),
        }
    }

    fn trace_touches(&self, trace: &str, svc: &str) -> bool {
        self.apm
            .get("traces")
            .and_then(|t| t.get(trace))
            .and_then(|t| t.get("spans"))
            .and_then(Value::as_array)
            .is_some_and(|spans| spans.iter().any(|sp| s(sp, "service") == svc))
    }

    fn is_unreachable(&self, cell: &str) -> Option<&Unreachable> {
        self.unreachable.iter().find(|u| u.cell == cell)
    }

    fn fresh(&self, srv: &str) -> bool {
        self.reports
            .get(srv)
            .is_some_and(|r| r.observation.up && now().saturating_sub(r.at_ms) <= DEAD_AFTER_MS)
    }

    fn up(&self, s: &ServerInfo) -> bool {
        s.state.state == "active" && self.is_unreachable(&s.cell).is_none() && self.fresh(&s.id)
    }

    fn cell_servers<'a>(&'a self, cell: &'a str) -> impl Iterator<Item = &'a ServerInfo> + 'a {
        self.state
            .servers
            .values()
            .filter(move |s| s.cell == cell && s.state.state != "removed")
    }

    fn home_of(&self, cell: &str) -> String {
        let mut home = cell.to_string();
        for t in &self.state.takeovers {
            if t.cell == cell {
                home = t.guardian.clone();
            }
        }
        home
    }

    fn health(&self, cell: &str) -> (String, Vec<Reason>, u8, u32, u32) {
        let servers: Vec<&ServerInfo> = self.cell_servers(cell).collect();
        let total = servers.len() as u32;
        if let Some(u) = self.is_unreachable(cell) {
            let mut rank = 0u8;
            let mut reasons = Vec::new();
            for a in self
                .state
                .alerts
                .values()
                .filter(|a| a.resolved.is_none() && a.cell.as_deref() == Some(cell))
            {
                if a.key.ends_with("/silent") {
                    continue;
                }
                rank = rank.max(severity_rank(&a.severity));
                if severity_rank(&a.severity) >= 1 {
                    reasons.push(reason("alert", a.text.clone()));
                }
            }
            let long = u
                .since_ms
                .is_none_or(|t| now().saturating_sub(t) > SILENT_OUTAGE_MS);
            if long {
                rank = 2;
                reasons.insert(0, reason("silent", "the cell does not answer"));
            } else {
                rank = rank.max(1);
                reasons.insert(
                    0,
                    reason("unreachable", "the cell is unreachable from here"),
                );
            }
            return (status_name(rank).into(), reasons, 0, 0, total);
        }
        let mut outage = Vec::new();
        let mut danger = Vec::new();
        let up = |s: &ServerInfo| self.up(s);
        let mut voter_sites = BTreeSet::new();
        let mut all_voter_sites = BTreeSet::new();
        for s in &servers {
            if s.has("voter") {
                all_voter_sites.insert(s.site.clone());
                if up(s) {
                    voter_sites.insert(s.site.clone());
                }
            }
        }
        let need = if all_voter_sites.len() >= 3 {
            2
        } else {
            all_voter_sites.len().clamp(1, 2)
        };
        if voter_sites.len() < need {
            outage.push(reason(
                "no_voter_quorum",
                format!(
                    "voters are reachable on {} site(s), two are needed",
                    voter_sites.len()
                ),
            ));
        }
        if servers.iter().any(|s| s.has("entry"))
            && !servers.iter().any(|s| s.has("entry") && up(s))
        {
            outage.push(reason("no_entry", "no entry server is up"));
        }
        if servers.iter().any(|s| s.has("worker"))
            && !servers.iter().any(|s| s.has("worker") && up(s))
        {
            outage.push(reason("no_worker", "no worker server is up"));
        }
        let info = self.state.cells.get(cell);
        let mut site_down = BTreeSet::new();
        for site in self.state.sites.values().filter(|x| x.cell == cell) {
            let on: Vec<&&ServerInfo> = servers.iter().filter(|s| s.site == site.id).collect();
            if !on.is_empty() && !on.iter().any(|s| up(s)) {
                danger.push(reason("site_down", format!("site {} is down", site.id)));
                site_down.insert(site.id.clone());
            }
            if let Some(c) = info
                && c.spare_rule > 0
            {
                let have = on.iter().filter(|s| s.has("spare") && up(s)).count() as u32;
                if have < c.spare_rule {
                    danger.push(reason(
                        "spares_short",
                        format!(
                            "site {} has {have} spare(s), the rule asks for {}",
                            site.id, c.spare_rule
                        ),
                    ));
                }
            }
        }
        let mut used = 0u64;
        let mut cap = 0u64;
        for s in &servers {
            match s.state.state.as_str() {
                "quarantined" => danger.push(reason(
                    "server_quarantined",
                    format!(
                        "server {} is quarantined: {}",
                        s.id,
                        s.state.reason.clone().unwrap_or_default()
                    ),
                )),
                "dead" => {
                    if !site_down.contains(&s.site) {
                        danger.push(reason("server_down", format!("server {} is down", s.id)));
                    }
                }
                "active" => match self.reports.get(&s.id) {
                    Some(r) if self.fresh(&s.id) => {
                        let o = &r.observation;
                        if o.clock_offset_ms.abs() > 250 {
                            danger.push(reason(
                                "clock_drift",
                                format!("server {} clock is off by {} ms", s.id, o.clock_offset_ms),
                            ));
                        }
                        if o.disk_percent >= 85 {
                            danger.push(reason(
                                "disk_full",
                                format!("server {} disk is {}% full", s.id, o.disk_percent),
                            ));
                        }
                        if !s.has("spare") {
                            used += o.cpu_percent.max(o.memory_percent) as u64;
                            cap += 100;
                        }
                    }
                    _ => {
                        if !site_down.contains(&s.site) {
                            danger.push(reason("server_down", format!("server {} is down", s.id)));
                        }
                    }
                },
                _ => {}
            }
        }
        let capacity = (used * 100).checked_div(cap).unwrap_or(0).min(100) as u8;
        if capacity >= 80 {
            danger.push(reason(
                "capacity_high",
                format!("cell capacity is {capacity}% used"),
            ));
        }
        if let Some(c) = info {
            if let Some(r) = &c.quarantined {
                danger.push(reason(
                    "cell_quarantined",
                    format!("cell is quarantined: {r}"),
                ));
            }
            if c.guardians.is_empty() && self.state.cells.len() > 1 {
                danger.push(reason("guardian_missing", "cell has no guardian"));
            }
        }
        let home = self.home_of(cell);
        if home != cell {
            danger.push(reason(
                "served_by_guardian",
                format!("users are served by guardian {home}"),
            ));
        }
        let ups = servers.iter().filter(|s| up(s)).count() as u32;
        let status = if !outage.is_empty() {
            "outage"
        } else if !danger.is_empty() {
            "danger"
        } else {
            "healthy"
        };
        outage.extend(danger);
        (status.into(), outage, capacity, ups, total)
    }

    fn card(&self, c: &CellInfo) -> CellCard {
        let (status, reasons, capacity, up, total) = self.health(&c.id);
        let home = self.home_of(&c.id);
        CellCard {
            id: c.id.clone(),
            name: c.name.clone(),
            zone: c.zone.clone(),
            city: c.city.clone(),
            geo: c.geo,
            status,
            reasons,
            capacity_percent: capacity,
            servers_up: up,
            servers_total: total,
            sites: self
                .state
                .sites
                .values()
                .filter(|s| s.cell == c.id)
                .cloned()
                .collect(),
            guardians: c.guardians.clone(),
            quarantined: c.quarantined.clone(),
            served_by: (home != c.id).then_some(home),
            reachable: self.is_unreachable(&c.id).is_none(),
            live: c.id == self.me.cell,
        }
    }

    fn overview(&self) -> Overview {
        let mut alerts: Vec<Alert> = self
            .state
            .alerts
            .values()
            .filter(|a| a.resolved.is_none())
            .cloned()
            .collect();
        alerts.sort_by(|a, b| {
            severity_rank(&b.severity)
                .cmp(&severity_rank(&a.severity))
                .then(b.raised.cmp(&a.raised))
        });
        let unreachable: BTreeSet<&str> =
            self.unreachable.iter().map(|u| u.cell.as_str()).collect();
        Overview {
            now_ms: now(),
            comb: self.state.comb.clone(),
            me: Some(self.me.clone()),
            cells: self.state.cells.values().map(|c| self.card(c)).collect(),
            split: SplitView {
                split: !self.unreachable.is_empty(),
                reachable: self
                    .state
                    .cells
                    .keys()
                    .filter(|c| !unreachable.contains(c.as_str()))
                    .cloned()
                    .collect(),
                unreachable: self.unreachable.clone(),
            },
            alerts,
            journal: JournalSummary {
                entries: self.journal.len() as u64,
                uncommitted: self.pending.len() as u64,
                parked: 0,
                conflicts: self.state.conflicts.len() as u64,
                rejected: self.state.rejected.len() as u64,
                version: self.version,
            },
            faces: self.faces.clone(),
            servers: self.state.live_servers().count() as u64,
            levels: self.state.levels.len() as u64,
            apps: self.state.apps.values().map(|m| m.len() as u64).sum(),
            monthly_cost: self.monthly(),
        }
    }

    fn monthly(&self) -> Vec<Money> {
        let mut t: BTreeMap<String, i64> = BTreeMap::new();
        for s in self.state.live_servers() {
            if let Some(p) = &s.price {
                *t.entry(p.currency.clone()).or_default() += p.cents;
            }
        }
        for c in self.state.costs.values() {
            *t.entry(c.monthly.currency.clone()).or_default() += c.monthly.cents;
        }
        t.into_iter()
            .map(|(currency, cents)| Money { cents, currency })
            .collect()
    }

    fn row(&self, s: &ServerInfo) -> ServerRow {
        let report = if self.is_unreachable(&s.cell).is_some() {
            None
        } else {
            self.reports.get(&s.id).cloned()
        };
        ServerRow {
            info: s.clone(),
            report,
            assignments: self
                .assignments
                .iter()
                .filter(|a| a.server == s.id)
                .cloned()
                .collect(),
        }
    }

    fn port_hits(&self, p: &PortRule, cell: &str, server: Option<&ServerInfo>) -> bool {
        let t = &p.target;
        match t.kind.as_str() {
            "server" => {
                let target = t.server.as_deref().unwrap_or("");
                match server {
                    Some(s) => s.id == target,
                    None => self
                        .state
                        .servers
                        .get(target)
                        .is_some_and(|x| x.cell == cell),
                }
            }
            "cell" => t.cell.as_deref() == Some(cell),
            "role" => {
                t.cell.as_deref() == Some(cell)
                    && server.is_none_or(|s| s.has(t.role.as_deref().unwrap_or("")))
            }
            _ => false,
        }
    }

    fn cell_detail(&self, id: &str) -> Option<CellDetail> {
        let c = self.state.cells.get(id)?;
        let card = self.card(c);
        let reachable = self.is_unreachable(id).is_none();
        Some(CellDetail {
            health: reachable.then(|| HealthView {
                cell: id.to_string(),
                status: card.status.clone(),
                reasons: card
                    .reasons
                    .iter()
                    .map(|r| json!({ "kind": r.kind, "text": r.text }))
                    .collect(),
                capacity_percent: card.capacity_percent,
                servers_up: card.servers_up,
                servers_total: card.servers_total,
            }),
            card,
            servers: self.cell_servers(id).map(|s| self.row(s)).collect(),
            unplaced: self
                .unplaced
                .iter()
                .filter(|u| u.cell == id)
                .cloned()
                .collect(),
            costs: self
                .state
                .costs
                .values()
                .filter(|x| x.scope.kind == "cell" && x.scope.cell.as_deref() == Some(id))
                .cloned()
                .collect(),
            guardian_of: self
                .state
                .cells
                .values()
                .filter(|x| x.guardians.iter().any(|g| g.cell == id))
                .map(|x| x.id.clone())
                .collect(),
            ports: self
                .state
                .ports
                .values()
                .filter(|p| self.port_hits(p, id, None))
                .cloned()
                .collect(),
        })
    }

    fn server_detail(&self, id: &str) -> Option<ServerDetail> {
        let s = self.state.servers.get(id)?;
        let key = format!("/server/{id}/");
        Some(ServerDetail {
            row: self.row(s),
            site: self.state.sites.get(&s.site).cloned(),
            ports: self
                .state
                .ports
                .values()
                .filter(|p| self.port_hits(p, &s.cell, Some(s)))
                .cloned()
                .collect(),
            alerts: self
                .state
                .alerts
                .values()
                .filter(|a| a.resolved.is_none() && a.key.contains(&key))
                .cloned()
                .collect(),
        })
    }

    fn journal_page(&self, q: &BTreeMap<String, String>) -> Result<Value, ApiErr> {
        let limit: usize = q
            .get("limit")
            .and_then(|l| l.parse().ok())
            .unwrap_or(100)
            .clamp(1, 500);
        let kind = q.get("kind").filter(|k| !k.is_empty());
        let cell = q.get("cell").filter(|k| !k.is_empty());
        let author = q.get("author").filter(|k| !k.is_empty());
        let cursor = |r: &JournalRow| {
            format!(
                "{}.{}.{}.{}",
                r.entry.hlc.wall_ms, r.entry.hlc.counter, r.entry.id.origin, r.entry.id.seq
            )
        };
        let mut rows: Vec<&JournalRow> = self
            .journal
            .iter()
            .filter(|r| kind.is_none_or(|k| s(&r.entry.action, "type") == k))
            .filter(|r| {
                cell.is_none_or(|c| {
                    r.entry.cell.as_deref() == Some(c.as_str()) || s(&r.entry.action, "cell") == c
                })
            })
            .filter(|r| {
                author.is_none_or(|a| {
                    r.entry.author.kind == "admin"
                        && r.entry.author.id.as_deref() == Some(a.as_str())
                })
            })
            .collect();
        rows.reverse();
        if let Some(b) = q.get("before").filter(|b| !b.is_empty()) {
            let pos = rows
                .iter()
                .position(|r| &cursor(r) == b)
                .ok_or_else(|| ApiErr::new(400, "bad_request", "bad cursor"))?;
            rows = rows.split_off(pos + 1);
        }
        rows.truncate(limit);
        let next = (rows.len() == limit)
            .then(|| rows.last().map(|r| cursor(r)))
            .flatten();
        let rows: Vec<JournalRow> = rows.into_iter().cloned().collect();
        to(&JournalPage {
            entries: rows,
            next,
        })
    }

    fn costs(&self) -> CostSummary {
        let mut by_cell: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
        let mut by_level: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
        let mut missing = Vec::new();
        for s in self.state.live_servers() {
            let Some(p) = &s.price else {
                missing.push(s.id.clone());
                continue;
            };
            *by_cell
                .entry(s.cell.clone())
                .or_default()
                .entry(p.currency.clone())
                .or_default() += p.cents;
            let here: Vec<&Assignment> = self
                .assignments
                .iter()
                .filter(|a| a.server == s.id)
                .collect();
            if !here.is_empty() {
                let share = 1.0 / here.len() as f64;
                for a in here {
                    *by_level
                        .entry(a.level.clone())
                        .or_default()
                        .entry(p.currency.clone())
                        .or_default() += (p.cents as f64 * share).round() as i64;
                }
            }
        }
        let mut comb_items = Vec::new();
        for c in self.state.costs.values() {
            if c.scope.kind == "cell" {
                if let Some(cell) = &c.scope.cell {
                    *by_cell
                        .entry(cell.clone())
                        .or_default()
                        .entry(c.monthly.currency.clone())
                        .or_default() += c.monthly.cents;
                }
            } else {
                comb_items.push(CostLine {
                    name: c.name.clone(),
                    monthly: c.monthly.clone(),
                });
            }
        }
        let vecs = |m: BTreeMap<String, BTreeMap<String, i64>>| -> BTreeMap<String, Vec<Money>> {
            m.into_iter()
                .map(|(k, v)| {
                    (
                        k,
                        v.into_iter()
                            .map(|(currency, cents)| Money { cents, currency })
                            .collect(),
                    )
                })
                .collect()
        };
        CostSummary {
            total: self.monthly(),
            by_cell: vecs(by_cell),
            by_level: vecs(by_level),
            comb_items,
            servers_without_price: missing,
        }
    }

    fn logs(&self, q: &BTreeMap<String, String>) -> Value {
        let text = q.get("q").map(|x| x.to_lowercase()).unwrap_or_default();
        let get = |k: &str| q.get(k).filter(|v| !v.is_empty()).cloned();
        let (cell, server, sev, app, level) = (
            get("cell"),
            get("server"),
            get("severity"),
            get("app"),
            get("level"),
        );
        let limit: usize = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(200);
        let since = q
            .get("since")
            .and_then(|x| parse_window(x))
            .unwrap_or(u64::MAX);
        let cut = now().saturating_sub(since);
        let rows: Vec<&Value> = self
            .logs
            .iter()
            .filter(|r| r.get("ts_ms").and_then(Value::as_u64).unwrap_or(0) >= cut)
            .filter(|r| cell.as_ref().is_none_or(|c| s(r, "cell") == c))
            .filter(|r| server.as_ref().is_none_or(|c| s(r, "server") == c))
            .filter(|r| app.as_ref().is_none_or(|c| s(r, "app") == c))
            .filter(|r| level.as_ref().is_none_or(|c| s(r, "level") == c))
            .filter(|r| {
                sev.as_ref().is_none_or(|v| {
                    let rank = |x: &str| match x {
                        "error" => 2,
                        "warn" | "warning" => 1,
                        _ => 0,
                    };
                    rank(s(r, "severity")) >= rank(v)
                })
            })
            .filter(|r| {
                text.is_empty()
                    || [
                        s(r, "message"),
                        s(r, "component"),
                        s(r, "app"),
                        s(r, "server"),
                    ]
                    .iter()
                    .any(|f| f.to_lowercase().contains(&text))
                    || s(r, "trace_id") == text
            })
            .take(limit)
            .collect();
        json!({ "rows": rows })
    }

    fn series(&self, server: &str, metric: &str) -> Value {
        let Some(r) = self.reports.get(server) else {
            return json!({ "points": [] });
        };
        let cur = match metric {
            "memory" => r.observation.memory_percent as f64,
            "disk" => r.observation.disk_percent as f64,
            "net_in" => r.net_in_bps as f64,
            "net_out" => r.net_out_bps as f64,
            _ => r.observation.cpu_percent as f64,
        };
        let n = 60;
        let t = now();
        let mut seed = server
            .bytes()
            .fold(7u64, |a, b| a.wrapping_mul(31).wrapping_add(b as u64))
            ^ metric.len() as u64;
        let mut v = cur;
        let mut pts = Vec::with_capacity(n);
        for i in 0..n {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let jitter = ((seed >> 33) % 1000) as f64 / 1000.0 - 0.5;
            let scale = if metric.starts_with("net") {
                cur * 0.12
            } else {
                4.0
            };
            v = (v + jitter * scale).max(0.0);
            if !metric.starts_with("net") {
                v = v.min(100.0);
            }
            pts.push(json!([
                t - (n - 1 - i) as u64 * 60_000,
                (v * 10.0).round() / 10.0
            ]));
        }
        if let Some(last) = pts.last_mut() {
            *last = json!([t, cur]);
        }
        json!({ "points": pts })
    }

    fn tick(&mut self) -> bool {
        self.ticks += 1;
        let t = now();
        let mut changed = false;
        for (id, r) in self.reports.iter_mut() {
            let dead = self
                .state
                .servers
                .get(id)
                .is_some_and(|s| s.state.state == "dead" || s.state.state == "removed");
            if dead {
                continue;
            }
            r.at_ms = t - (rnd() * 1500.0) as u64;
            let (bc, bm) = self.base.get(id).copied().unwrap_or((30.0, 40.0));
            let o = &mut r.observation;
            let nc = (o.cpu_percent as f64 + (rnd() - 0.5) * 7.0)
                .clamp((bc - 12.0).max(0.0), (bc + 12.0).min(100.0));
            o.cpu_percent = nc.round() as u8;
            let nm = (o.memory_percent as f64 + (rnd() - 0.5) * 2.0)
                .clamp((bm - 5.0).max(0.0), (bm + 5.0).min(100.0));
            o.memory_percent = nm.round() as u8;
            r.net_in_bps = ((r.net_in_bps as f64) * (0.9 + rnd() * 0.2)).max(1000.0) as u64;
            r.net_out_bps = ((r.net_out_bps as f64) * (0.9 + rnd() * 0.2)).max(1000.0) as u64;
            for v in r.rtt_ms.values_mut() {
                *v = ((*v * (0.95 + rnd() * 0.1)) * 100.0).round() / 100.0;
            }
            for i in r.instances.iter_mut() {
                i.requests_per_s = ((i.requests_per_s as f64 * (0.92 + rnd() * 0.16)) * 10.0)
                    .round() as f32
                    / 10.0;
                i.cpu_percent = ((i.cpu_percent as f64 * (0.9 + rnd() * 0.2)).clamp(0.5, 95.0)
                    * 10.0)
                    .round() as f32
                    / 10.0;
            }
            for p in r.top.iter_mut() {
                p.cpu_percent = ((p.cpu_percent as f64 * (0.85 + rnd() * 0.3)).clamp(0.0, 99.0)
                    * 10.0)
                    .round() as f32
                    / 10.0;
            }
            r.top
                .sort_by(|a, b| b.cpu_percent.total_cmp(&a.cpu_percent));
        }
        for f in self.faces.iter_mut() {
            f.rtt_ms = ((f.rtt_ms * (0.98 + rnd() * 0.04)) * 10.0).round() / 10.0;
        }
        if let Some(rows) = self.apm.get_mut("services").and_then(Value::as_array_mut) {
            for r in rows.iter_mut() {
                if let Some(v) = r.get("requests_per_s").and_then(Value::as_f64) {
                    r["requests_per_s"] =
                        json!(((v * (0.97 + rnd() * 0.06)) * 10.0).round() / 10.0);
                }
            }
        }
        if rnd() < 0.7 {
            self.add_log(t);
        }
        let ticks = self.ticks;
        let before = self.pending.len();
        let mut done = Vec::new();
        self.pending.retain(|(id, at)| {
            if ticks >= at + 2 {
                done.push(id.clone());
                false
            } else {
                true
            }
        });
        for r in self.journal.iter_mut() {
            if done.contains(&r.entry.id) {
                r.committed = true;
            }
        }
        if before != self.pending.len() {
            changed = true;
        }
        let ids: Vec<String> = self.paces.keys().cloned().collect();
        for id in ids {
            let (pace, last) = self.paces[&id];
            if ticks.saturating_sub(last) >= pace {
                self.paces.insert(id.clone(), (pace, ticks));
                if self.step_release(&id) {
                    changed = true;
                }
            }
        }
        if self.tick_extra() {
            changed = true;
        }
        if changed {
            self.version += 1;
        }
        changed
    }

    fn add_log(&mut self, t: u64) {
        let Some(tpl) = self.apm.get("templates").and_then(Value::as_array).cloned() else {
            return;
        };
        if tpl.is_empty() {
            return;
        }
        let pick = &tpl[(rnd() * tpl.len() as f64) as usize % tpl.len()];
        let part = |i: usize| pick.get(i).cloned().unwrap_or(Value::Null);
        let servers: Vec<&ServerInfo> = self
            .state
            .servers
            .values()
            .filter(|s| s.state.state == "active" && self.is_unreachable(&s.cell).is_none())
            .collect();
        if servers.is_empty() {
            return;
        }
        let srv = servers[(rnd() * servers.len() as f64) as usize % servers.len()];
        let msg = part(4)
            .as_str()
            .unwrap_or("")
            .replace("{ms}", &((rnd() * 400.0) as u64 + 3).to_string())
            .replace("{n}", "4");
        self.logs.insert(
            0,
            json!({ "ts_ms": t, "cell": srv.cell, "server": srv.id, "level": part(1), "app": part(2), "component": part(3), "severity": part(0), "message": msg, "trace_id": null }),
        );
        self.logs.truncate(400);
    }

    fn app_cells(&self, level: &str, app: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for a in &self.assignments {
            if a.level == level && a.app == app && !out.contains(&a.cell) {
                out.push(a.cell.clone());
            }
        }
        out
    }

    fn app_servers(&self, level: &str, app: &str, cell: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for a in &self.assignments {
            if a.level == level && a.app == app && a.cell == cell && !out.contains(&a.server) {
                out.push(a.server.clone());
            }
        }
        out
    }

    fn step_release(&mut self, id: &str) -> bool {
        let Some(r) = self.state.releases.get(id).cloned() else {
            self.paces.remove(id);
            return false;
        };
        let cells = self.app_cells(&r.level, &r.app);
        let home = cells
            .first()
            .cloned()
            .unwrap_or_else(|| self.me.cell.clone());
        let servers = self.app_servers(&r.level, &r.app, &home);
        let waves = if cells.len() <= 1 {
            0
        } else {
            (cells.len() as u32 - 1).div_ceil(2)
        };
        let st = &r.state;
        let next = match st.state.as_str() {
            "planned" => ReleaseState {
                state: "canary".into(),
                server: servers.first().cloned().or(Some(self.me.server.clone())),
                ..Default::default()
            },
            "canary" => ReleaseState {
                state: "cell".into(),
                cell: Some(home.clone()),
                done: Some(1),
                total: Some(servers.len().max(1) as u32),
                ..Default::default()
            },
            "cell" => {
                let (d, t) = (st.done.unwrap_or(0), st.total.unwrap_or(1));
                if d < t {
                    ReleaseState {
                        state: "cell".into(),
                        cell: st.cell.clone(),
                        done: Some(d + 1),
                        total: Some(t),
                        ..Default::default()
                    }
                } else if waves > 0 {
                    ReleaseState {
                        state: "wave".into(),
                        wave: Some(1),
                        of: Some(waves),
                        ..Default::default()
                    }
                } else {
                    ReleaseState {
                        state: "done".into(),
                        ..Default::default()
                    }
                }
            }
            "wave" => {
                let (w, of) = (st.wave.unwrap_or(1), st.of.unwrap_or(1));
                if w < of {
                    ReleaseState {
                        state: "wave".into(),
                        wave: Some(w + 1),
                        of: Some(of),
                        ..Default::default()
                    }
                } else {
                    ReleaseState {
                        state: "done".into(),
                        ..Default::default()
                    }
                }
            }
            _ => {
                self.paces.remove(id);
                return false;
            }
        };
        let final_state = next.state == "done";
        let t = now();
        if let Some(rel) = self.state.releases.get_mut(id) {
            rel.state = next.clone();
            rel.updated = Hlc {
                wall_ms: t,
                counter: 0,
            };
            rel.history.push(ReleaseStep {
                at: rel.updated,
                state: next.clone(),
            });
        }
        if final_state {
            self.paces.remove(id);
            if let Some(app) = self
                .state
                .apps
                .get_mut(&r.level)
                .and_then(|m| m.get_mut(&r.app))
            {
                app.previous_version = Some(app.version.clone());
                app.version = r.version.clone();
            }
            for rep in self.reports.values_mut() {
                for i in rep.instances.iter_mut() {
                    if i.level == r.level && i.app == r.app {
                        i.version = r.version.clone();
                    }
                }
            }
        }
        let author = Author {
            kind: "controller".into(),
            id: Some(home.clone()),
        };
        let action = json!({ "type": "release_progress", "release": id, "state": next });
        self.push_entry(action, author, Some(home), true);
        true
    }

    fn push_entry(
        &mut self,
        action: Value,
        author: Author,
        cell: Option<String>,
        committed: bool,
    ) -> EntryId {
        self.seq += 1;
        let t = now();
        let id = EntryId {
            origin: self.me.server.clone(),
            seq: self.seq,
        };
        let entry = Entry {
            id: id.clone(),
            hlc: Hlc {
                wall_ms: t,
                counter: 0,
            },
            cell,
            author,
            seen: BTreeMap::new(),
            action,
            split_confirmed: false,
            root_sigs: Vec::new(),
            sig: "demo".into(),
        };
        self.journal.push(JournalRow {
            entry,
            committed,
            rejected: None,
        });
        if !committed {
            self.pending.push((id.clone(), self.ticks));
        }
        id
    }

    fn km(&self, a: &str, b: &str) -> Option<f64> {
        Some(
            self.state
                .cells
                .get(a)?
                .geo
                .km(&self.state.cells.get(b)?.geo),
        )
    }

    fn check(&self, a: &Value) -> Result<(), String> {
        let kind = s(a, "type");
        let server_ok = |id: &str| {
            self.state
                .servers
                .get(id)
                .filter(|x| x.state.state != "removed")
                .ok_or(format!("no server {id}"))
        };
        let cell_ok = |id: &str| self.state.cells.get(id).ok_or(format!("no cell {id}"));
        let level_ok = |id: &str| self.state.levels.get(id).ok_or(format!("no level {id}"));
        match kind {
            "" => return Err("the action has no type".into()),
            "server_quarantine" => {
                let x = server_ok(s(a, "server"))?;
                if x.state.state != "active" {
                    return Err(format!("server {} is {}", x.id, x.state.state));
                }
                if s(a, "reason").trim().is_empty() {
                    return Err("give a reason".into());
                }
            }
            "server_release" => {
                let x = server_ok(s(a, "server"))?;
                if x.state.state != "quarantined" {
                    return Err(format!("server {} is not quarantined", x.id));
                }
            }
            "server_set_roles" | "server_set_price" | "server_remove" | "server_dead" => {
                server_ok(s(a, "server"))?;
                if kind == "server_set_roles"
                    && a.get("roles")
                        .and_then(Value::as_array)
                        .is_none_or(|r| r.is_empty())
                {
                    return Err("pick at least one role".into());
                }
            }
            "cell_quarantine" => {
                let c = cell_ok(s(a, "cell"))?;
                if c.quarantined.is_some() {
                    return Err(format!("cell {} is already quarantined", c.id));
                }
                if s(a, "reason").trim().is_empty() {
                    return Err("give a reason".into());
                }
            }
            "cell_release" => {
                let c = cell_ok(s(a, "cell"))?;
                if c.quarantined.is_none() {
                    return Err(format!("cell {} is not quarantined", c.id));
                }
            }
            "cell_set_guardians" | "cell_set_spare_rule" => {
                let c = cell_ok(s(a, "cell"))?;
                if let Some(gs) = a.get("guardians").and_then(Value::as_array) {
                    for g in gs {
                        let gid = s(g, "cell");
                        cell_ok(gid)?;
                        if gid == c.id {
                            return Err("a cell cannot guard itself".into());
                        }
                    }
                }
            }
            "guardian_takeover" => {
                let c = cell_ok(s(a, "cell"))?;
                let g = cell_ok(s(a, "guardian"))?;
                if self.is_unreachable(&g.id).is_some() {
                    return Err(format!("guardian {} is unreachable from here", g.id));
                }
                if self.home_of(&c.id) != c.id {
                    return Err(format!(
                        "{} is already served by {}",
                        c.id,
                        self.home_of(&c.id)
                    ));
                }
            }
            "level_create" => {
                let id = s(a, "level");
                if !fmt::valid_id(id) {
                    return Err(format!(
                        "invalid level id {id:?}: use a-z, 0-9 and '-', starting with a letter"
                    ));
                }
                if self.state.levels.contains_key(id) {
                    return Err(format!("level {id} already exists"));
                }
                if let Some(from) = a
                    .get("kind")
                    .and_then(|k| k.get("from"))
                    .and_then(Value::as_str)
                {
                    level_ok(from)?;
                }
            }
            "level_remove" => {
                level_ok(s(a, "level"))?;
            }
            "app_deploy" => {
                level_ok(s(a, "level"))?;
                if !fmt::valid_id(s(a, "app")) {
                    return Err(format!("invalid application id {:?}", s(a, "app")));
                }
                if s(a, "version").trim().is_empty() {
                    return Err("give a version".into());
                }
                if s(a, "manifest").trim().is_empty() {
                    return Err("the manifest is empty".into());
                }
            }
            "app_remove" | "release_start" => {
                let (l, app) = (s(a, "level"), s(a, "app"));
                level_ok(l)?;
                if self.state.apps.get(l).and_then(|m| m.get(app)).is_none() {
                    return Err(format!("no application {app} in {l}"));
                }
                if kind == "release_start" {
                    if s(a, "version").trim().is_empty() {
                        return Err("give a version".into());
                    }
                    if self.state.releases.values().any(|r| {
                        r.level == l
                            && r.app == app
                            && !matches!(r.state.state.as_str(), "done" | "rolled_back")
                    }) {
                        return Err(format!("a release of {app} in {l} is still running"));
                    }
                }
            }
            "admin_grant" => {
                let id = s(a, "admin");
                if !fmt::valid_id(id) {
                    return Err(format!("invalid admin id {id:?}"));
                }
                if self
                    .state
                    .admins
                    .get(id)
                    .is_some_and(|x| x.revoked.is_none())
                {
                    return Err(format!("admin {id} already exists"));
                }
            }
            "admin_revoke" => {
                let id = s(a, "admin");
                match self.state.admins.get(id) {
                    None => return Err(format!("no admin {id}")),
                    Some(x) if x.revoked.is_some() => {
                        return Err(format!("admin {id} is already revoked"));
                    }
                    _ => {}
                }
            }
            "port_open" => {
                let r = a.get("rule").cloned().unwrap_or(Value::Null);
                let port = r.get("port").and_then(Value::as_u64).unwrap_or(0);
                if port == 0 || port > 65535 {
                    return Err("the port must be between 1 and 65535".into());
                }
            }
            "port_close" => {
                if !self.state.ports.contains_key(s(a, "rule")) {
                    return Err(format!("no port rule {}", s(a, "rule")));
                }
            }
            "drill_schedule" => {
                let at = a.get("at_ms").and_then(Value::as_u64).unwrap_or(0);
                if at < now() {
                    return Err("pick a time in the future".into());
                }
            }
            "cost_set" => {
                let cents = a
                    .get("item")
                    .and_then(|i| i.get("monthly"))
                    .and_then(|m| m.get("cents"))
                    .and_then(Value::as_i64)
                    .unwrap_or(-1);
                if cents < 0 {
                    return Err("enter a monthly amount".into());
                }
            }
            "cert_set" if s(a, "domain").trim().is_empty() => {
                return Err("enter a domain".into());
            }
            _ => {}
        }
        Ok(())
    }

    fn needs_root(a: &Value) -> bool {
        match s(a, "type") {
            "comb_init" | "root_threshold_set" | "cell_create" | "site_create" => true,
            "admin_grant" => a.get("scope").map(|x| s(x, "kind")) == Some("comb"),
            _ => false,
        }
    }

    fn risky(a: &Value) -> bool {
        matches!(
            s(a, "type"),
            "guardian_takeover" | "unit_home_set" | "name_claim" | "server_remove"
        )
    }

    fn moves(&self, server: &str) -> Vec<String> {
        let Some(srv) = self.state.servers.get(server) else {
            return Vec::new();
        };
        let mut load: BTreeMap<String, usize> = BTreeMap::new();
        for s in self.cell_servers(&srv.cell) {
            if s.id != server && s.has("worker") && self.up(s) {
                load.insert(
                    s.id.clone(),
                    self.assignments.iter().filter(|a| a.server == s.id).count(),
                );
            }
        }
        let mut out = Vec::new();
        for a in self.assignments.iter().filter(|a| a.server == server) {
            let busy: BTreeSet<&str> = self
                .assignments
                .iter()
                .filter(|b| {
                    b.level == a.level
                        && b.app == a.app
                        && b.component == a.component
                        && b.cell == a.cell
                })
                .map(|b| b.server.as_str())
                .collect();
            let target = load
                .iter()
                .filter(|(k, _)| !busy.contains(k.as_str()))
                .min_by_key(|(k, v)| (**v, (*k).clone()))
                .map(|(k, _)| k.clone());
            match target {
                Some(t) => {
                    *load.entry(t.clone()).or_default() += 1;
                    out.push(format!(
                        "{}/{}/{} in {}: moves from {server} to {t}",
                        a.level, a.app, a.component, a.cell
                    ));
                }
                None => out.push(format!(
                    "{}/{}/{} in {}: stops on {server} and stays unplaced",
                    a.level, a.app, a.component, a.cell
                )),
            }
        }
        out
    }

    fn loss(&self, server: &str) -> Option<String> {
        let srv = self.state.servers.get(server)?;
        let cell = srv.cell.clone();
        let others: Vec<&ServerInfo> = self
            .cell_servers(&cell)
            .filter(|x| x.id != server && self.up(x))
            .collect();
        if srv.has("entry") && !others.iter().any(|x| x.has("entry")) {
            return Some(format!(
                "{cell} has no other entry server up: the cell goes into outage."
            ));
        }
        if srv.has("worker") && !others.iter().any(|x| x.has("worker")) {
            return Some(format!(
                "{cell} has no other worker up: the cell goes into outage."
            ));
        }
        if srv.has("voter") {
            let all: BTreeSet<&str> = self
                .cell_servers(&cell)
                .filter(|x| x.has("voter"))
                .map(|x| x.site.as_str())
                .collect();
            let need = if all.len() >= 3 {
                2
            } else {
                all.len().clamp(1, 2)
            };
            let have: BTreeSet<&str> = others
                .iter()
                .filter(|x| x.has("voter"))
                .map(|x| x.site.as_str())
                .collect();
            if have.len() < need {
                return Some(format!(
                    "{cell} loses its voter quorum: the cell goes into outage."
                ));
            }
        }
        None
    }

    fn describe(&self, a: &Value) -> Vec<String> {
        let mut out = Vec::new();
        let t = now();
        match s(a, "type") {
            "server_quarantine" | "server_remove" | "server_dead" => {
                let srv = s(a, "server");
                let m = self.moves(srv);
                if m.is_empty() {
                    out.push("No component copies move.".into());
                } else {
                    out.extend(m);
                }
                let loss = self.loss(srv);
                match s(a, "type") {
                    "server_remove" => out.push(format!("{srv} is drained first, then leaves the comb; its journal entries stay.")),
                    "server_quarantine" if loss.is_some() => out.push(format!("{srv} keeps running but gets no work.")),
                    "server_quarantine" => out.push(format!("{srv} keeps running but gets no work; the cell is in danger until it returns.")),
                    _ => out.push(format!("{srv} is treated as dead; voter work moves to a spare on its site if there is one.")),
                }
                out.extend(loss);
            }
            "server_release" => {
                let srv = s(a, "server");
                out.push(format!(
                    "{srv} gets work again; the controller moves copies back as it rebalances."
                ));
                out.push("The cell leaves danger if nothing else is wrong.".into());
            }
            "server_set_roles" => {
                let srv = s(a, "server");
                let roles: Vec<&str> = a
                    .get("roles")
                    .and_then(Value::as_array)
                    .map(|r| r.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if let Some(x) = self.state.servers.get(srv) {
                    if x.has("worker") && !roles.contains(&"worker") {
                        out.extend(self.moves(srv));
                    }
                    if x.has("voter") && !roles.contains(&"voter") {
                        out.push(format!("etcd, OpenBao and the system store leave {srv}; a spare on its site takes the voter role if there is one."));
                    }
                    if !x.has("entry") && roles.contains(&"entry") {
                        out.push(format!("{srv} starts listening publicly: application listeners, ACME on port 80 and an OpenZiti edge router."));
                    }
                }
                out.push(format!("Roles of {srv} become: {}.", roles.join(", ")));
            }
            "server_set_price" => {
                let srv = s(a, "server");
                let new = a
                    .get("price")
                    .and_then(|p| serde_json::from_value::<Money>(p.clone()).ok());
                let old = self.state.servers.get(srv).and_then(|x| x.price.clone());
                match (old, new) {
                    (_, None) => out.push(format!(
                        "{srv} has no price; it is listed under servers without a price."
                    )),
                    (Some(o), Some(n)) if o.currency == n.currency => out.push(format!(
                        "Monthly cost changes by {}.",
                        fmt::money(&Money {
                            cents: n.cents - o.cents,
                            currency: n.currency.clone()
                        })
                    )),
                    (_, Some(n)) => out.push(format!("{srv} costs {} a month.", fmt::money(&n))),
                }
            }
            "cell_quarantine" => {
                let c = s(a, "cell");
                out.push(format!("Other cells stop accepting journal entries from {c} and stop moving units into it."));
                out.push(format!("Applications in {c} keep serving users meanwhile."));
                out.push(format!("{c} asks to come back once its clocks are right."));
            }
            "cell_release" => {
                out.push(format!(
                    "{} rejoins the comb; other cells accept its journal entries again.",
                    s(a, "cell")
                ));
            }
            "cell_set_guardians" => {
                let c = s(a, "cell");
                let old: Vec<String> = self
                    .state
                    .cells
                    .get(c)
                    .map(|x| x.guardians.iter().map(|g| g.cell.clone()).collect())
                    .unwrap_or_default();
                let gs = a
                    .get("guardians")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if gs.is_empty() {
                    out.push(format!("{c} has no guardian: no backups leave the cell and no takeover is possible."));
                }
                for g in &gs {
                    let id = s(g, "cell");
                    let mode = s(g, "mode");
                    if let Some(km) = self.km(c, id) {
                        out.push(format!(
                            "{id} ({mode}): {km:.0} km, round trip about {:.0} ms.",
                            km / 100.0
                        ));
                    }
                    if !old.iter().any(|o| o == id) {
                        out.push(if mode == "hot" {
                            format!("{id} starts receiving live copies and backups of {c}; the first copy takes a while.")
                        } else {
                            format!("{id} starts receiving backups of {c}.")
                        });
                    }
                }
                for o in old
                    .iter()
                    .filter(|o| !gs.iter().any(|g| s(g, "cell") == o.as_str()))
                {
                    out.push(format!(
                        "{o} stops holding copies of {c}; its backups are kept until they expire."
                    ));
                }
            }
            "cell_set_spare_rule" => {
                let c = s(a, "cell");
                let n = a
                    .get("spares_per_site")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                if n == 0 {
                    out.push(format!("{c} no longer asks for spare servers."));
                } else {
                    out.push(format!("Each site of {c} must keep {n} spare server(s)."));
                    for site in self.state.sites.values().filter(|x| x.cell == c) {
                        let have = self
                            .cell_servers(c)
                            .filter(|x| x.site == site.id && x.has("spare") && self.up(x))
                            .count() as u32;
                        if have < n {
                            out.push(format!("Site {} has {have}; the cell goes into danger and alerts repeat until more join.", site.id));
                        }
                    }
                }
            }
            "guardian_takeover" => {
                let (c, g) = (s(a, "cell"), s(a, "guardian"));
                out.push(format!(
                    "{g} starts serving the users of {c} from its copies."
                ));
                if let Some(km) = self.km(c, g) {
                    out.push(format!("{g} is about {km:.0} km away; round trips for those users grow by about {:.0} ms.", km / 100.0));
                }
                let hot =
                    self.state.cells.get(c).is_some_and(|x| {
                        x.guardians.iter().any(|y| y.cell == g && y.mode == "hot")
                    });
                out.push(if hot {
                    "The hot guardian holds live copies; its lag was under 2 s at the last report.".to_string()
                } else {
                    "The guardian is cold: databases are restored from the last backup first, which takes longer.".to_string()
                });
                out.push("Writes that reached only the lost cell after its last copy are not in the guardian.".into());
            }
            "level_create" => {
                let id = s(a, "level");
                match a.get("kind").and_then(|k| k.get("from")).and_then(Value::as_str) {
                    Some(from) => {
                        let n = self.state.apps.get(from).map(|m| m.len()).unwrap_or(0);
                        out.push(format!("Copies the manifests of {from} ({n} application(s)) with their own databases, secrets and domains; resources are smaller and squeezed first."));
                        out.push(format!("Domains get the prefix {}.", a.get("domain_prefix").and_then(Value::as_str).unwrap_or("stage")));
                    }
                    None => out.push(format!("Creates level {id} with its own network, secrets and quotas. It starts empty.")),
                }
            }
            "level_remove" => {
                let l = s(a, "level");
                let n = self.state.apps.get(l).map(|m| m.len()).unwrap_or(0);
                out.push(format!(
                    "Stops {n} application(s) in {l} and removes its network policies."
                ));
                out.push(
                    "Databases and buckets are kept for 30 days before they are deleted.".into(),
                );
            }
            "app_deploy" => {
                let (l, app, v) = (s(a, "level"), s(a, "app"), s(a, "version"));
                match self.state.apps.get(l).and_then(|m| m.get(app)) {
                    Some(old) => {
                        out.push(format!("Stores the manifest of {app} {v} in {l}."));
                        out.push(format!(
                            "{} keeps running until you start a release.",
                            old.version
                        ));
                    }
                    None => {
                        out.push(format!("Adds {app} {v} to {l}."));
                        out.push("The controllers of its cells place the components on workers within a minute.".into());
                    }
                }
            }
            "app_remove" => {
                let (l, app) = (s(a, "level"), s(a, "app"));
                let n = self
                    .assignments
                    .iter()
                    .filter(|x| x.level == l && x.app == app)
                    .count();
                out.push(format!(
                    "Stops {n} cop(ies) of {app} in {l}, draining each first."
                ));
                out.push("Its databases and buckets are kept for 30 days.".into());
            }
            "release_start" => {
                let (l, app, v) = (s(a, "level"), s(a, "app"), s(a, "version"));
                let cells = self.app_cells(l, app);
                if let Some(home) = cells.first() {
                    let servers = self.app_servers(l, app, home);
                    let waves = if cells.len() <= 1 {
                        0
                    } else {
                        (cells.len() - 1).div_ceil(2)
                    };
                    out.push(format!(
                        "Version {v} starts on one server of {home} ({}), then the other {} server(s) of {home} one by one, then {waves} wave(s) over {} other cell(s).",
                        servers.first().cloned().unwrap_or_else(|| "none placed yet".into()),
                        servers.len().saturating_sub(1),
                        cells.len() - 1
                    ));
                    out.push("A failed health check or a rise in errors switches traffic back to the old version, which keeps running until the release is done.".into());
                    for c in cells.iter().filter(|c| self.is_unreachable(c).is_some()) {
                        out.push(format!("{c} is unreachable; it catches up with this release when it reconnects."));
                    }
                } else {
                    out.push("The application is not placed in any cell yet.".into());
                }
            }
            "port_open" => {
                let r = a.get("rule").cloned().unwrap_or(Value::Null);
                let target = r.get("target").map(target_label).unwrap_or_default();
                let until = r
                    .get("until_ms")
                    .and_then(Value::as_u64)
                    .map(|u| format!(" until {} ({})", fmt::stamp(u, t), fmt::ago(u, t)))
                    .unwrap_or_else(|| " with no end time".into());
                out.push(format!(
                    "Opens {}/{} on {target}{until}.",
                    s(&r, "proto"),
                    r.get("port").and_then(Value::as_u64).unwrap_or(0)
                ));
                out.push("The agents apply it to their firewalls within seconds.".into());
            }
            "port_close" => {
                if let Some(p) = self.state.ports.get(s(a, "rule")) {
                    out.push(format!(
                        "Closes {}/{} on {}.",
                        p.proto,
                        p.port,
                        target_label(&serde_json::to_value(&p.target).unwrap_or_default())
                    ));
                }
            }
            "drill_schedule" => {
                let at = a.get("at_ms").and_then(Value::as_u64).unwrap_or(t);
                let k = a.get("kind").cloned().unwrap_or(Value::Null);
                out.push(format!(
                    "{} ({}): {}.",
                    fmt::stamp(at, t),
                    fmt::ago(at, t),
                    drill_label(&k)
                ));
                out.push("Admins are told in the chat beforehand.".into());
                out.push("The drill is skipped if anything is unhealthy when it is due, and stops at the first unexpected error.".into());
            }
            "drill_update" => out.push("The drill does not run.".into()),
            "admin_grant" => {
                let scope: Scope = a
                    .get("scope")
                    .and_then(|x| serde_json::from_value(x.clone()).ok())
                    .unwrap_or_default();
                out.push(format!(
                    "{} gets the {} role on the {}.",
                    s(a, "name"),
                    s(a, "role"),
                    scope.label()
                ));
                let adapters: Vec<&str> = a
                    .get("adapters")
                    .and_then(Value::as_array)
                    .map(|x| x.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if !adapters.is_empty() && adapters.iter().all(|x| *x == "password" || *x == "otp")
                {
                    out.push("Password and one-time code is the weakest way to sign in.".into());
                }
            }
            "admin_revoke" => {
                let id = s(a, "admin");
                out.push(format!(
                    "Every session of {id} ends, and every secret {id} could read is rotated."
                ));
                out.push(format!("Later actions of {id} are rejected on every cell, even ones written during a split."));
            }
            "secrets_rotate" => {
                let scope: Scope = a
                    .get("scope")
                    .and_then(|x| serde_json::from_value(x.clone()).ok())
                    .unwrap_or_default();
                out.push(format!("Rotates all secrets and internal certificates in the {}; components restart one by one.", scope.label()));
            }
            "cost_set" => {
                let item: CostItem = a
                    .get("item")
                    .and_then(|x| serde_json::from_value(x.clone()).ok())
                    .unwrap_or_default();
                let place = if item.scope.kind == "cell" {
                    item.scope.cell.clone().unwrap_or_default()
                } else {
                    "the whole comb".into()
                };
                match self.state.costs.get(&item.id) {
                    Some(old) if old.monthly.currency == item.monthly.currency => {
                        out.push(format!(
                            "{} changes from {} to {} a month.",
                            item.name,
                            fmt::money(&old.monthly),
                            fmt::money(&item.monthly)
                        ))
                    }
                    _ => out.push(format!(
                        "Adds {} a month to {place}: {}.",
                        fmt::money(&item.monthly),
                        item.name
                    )),
                }
            }
            "cost_remove" => {
                if let Some(c) = self.state.costs.get(s(a, "item")) {
                    out.push(format!(
                        "Removes {} ({} a month).",
                        c.name,
                        fmt::money(&c.monthly)
                    ));
                }
            }
            "dns_set" => {
                let m = a.get("mode").cloned().unwrap_or(Value::Null);
                out.push(match s(&m, "mode") {
                    "provider" => {
                        format!("Celliary manages records through {}.", s(&m, "provider"))
                    }
                    "manual" => "You create records by hand from the list on this page.".into(),
                    _ => "Entry servers answer DNS themselves with Hickory DNS.".into(),
                });
                out.push("Existing records stay until the new mode has written its own.".into());
            }
            "cert_set" => {
                let m = a.get("mode").cloned().unwrap_or(Value::Null);
                out.push(format!(
                    "The certificate of {} is {}.",
                    s(a, "domain"),
                    cert_label(&m)
                ));
            }
            "alert_resolve" => out.push(
                "The alert closes for every admin; it is raised again if the problem returns."
                    .into(),
            ),
            "note" => out.push("Adds a note to the audit log.".into()),
            _ => out.extend(self.describe_extra(a)),
        }
        out
    }

    fn undo(&self, a: &Value) -> Option<Value> {
        match s(a, "type") {
            "server_quarantine" => Some(json!({ "type": "server_release", "server": s(a, "server") })),
            "server_set_roles" => self.state.servers.get(s(a, "server")).map(|x| json!({ "type": "server_set_roles", "server": x.id, "roles": x.roles })),
            "server_set_price" => self.state.servers.get(s(a, "server")).map(|x| json!({ "type": "server_set_price", "server": x.id, "price": x.price })),
            "port_open" => a.get("rule").map(|r| json!({ "type": "port_close", "rule": s(r, "id") })),
            "port_close" => self.state.ports.get(s(a, "rule")).map(|r| json!({ "type": "port_open", "rule": r })),
            "cost_set" => {
                let id = a.get("item").map(|i| s(i, "id")).unwrap_or("");
                match self.state.costs.get(id) {
                    Some(old) => Some(json!({ "type": "cost_set", "item": old })),
                    None => Some(json!({ "type": "cost_remove", "item": id })),
                }
            }
            "cost_remove" => self.state.costs.get(s(a, "item")).map(|old| json!({ "type": "cost_set", "item": old })),
            "cell_set_guardians" => self.state.cells.get(s(a, "cell")).map(|c| json!({ "type": "cell_set_guardians", "cell": c.id, "guardians": c.guardians })),
            "cell_set_spare_rule" => self.state.cells.get(s(a, "cell")).map(|c| json!({ "type": "cell_set_spare_rule", "cell": c.id, "spares_per_site": c.spare_rule })),
            "app_deploy" => self
                .state
                .apps
                .get(s(a, "level"))
                .and_then(|m| m.get(s(a, "app")))
                .map(|old| json!({ "type": "app_deploy", "level": old.level, "app": old.app, "manifest": old.manifest, "version": old.version })),
            "drill_schedule" => Some(json!({ "type": "drill_update", "drill": s(a, "drill"), "state": { "state": "stopped", "reason": "cancelled" } })),
            _ => None,
        }
    }

    fn preview(&self, a: &Value, confirmed: bool) -> Preview {
        let check = self.check(a);
        let needs_split = Self::risky(a) && !confirmed && !self.unreachable.is_empty();
        Preview {
            allowed: check.is_ok() && !needs_split,
            error: check.err(),
            needs_root: Self::needs_root(a),
            needs_split_confirmation: needs_split,
            unreachable: if needs_split {
                self.unreachable.iter().map(|u| u.cell.clone()).collect()
            } else {
                Vec::new()
            },
            consequences: self.describe(a),
            undo: self.undo(a),
        }
    }

    fn act(&mut self, a: Value, confirmed: bool) -> Result<Value, ApiErr> {
        if let Err(e) = self.check(&a) {
            return Err(ApiErr::new(422, "rejected", e));
        }
        if Self::needs_root(&a) {
            return Err(ApiErr::new(
                403,
                "forbidden",
                "this action needs signatures from the root of trust",
            ));
        }
        if Self::risky(&a) && !confirmed && !self.unreachable.is_empty() {
            let cells: Vec<String> = self.unreachable.iter().map(|u| u.cell.clone()).collect();
            let mut e = ApiErr::new(
                409,
                "split_confirmation_needed",
                "some cells are unreachable; confirm the action explicitly",
            );
            e.details = Some(json!({ "unreachable": cells }));
            return Err(e);
        }
        let undo = self.undo(&a);
        self.apply(&a);
        let cell = a
            .get("cell")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| Some(self.me.cell.clone()));
        let author = Author {
            kind: "admin".into(),
            id: Some(self.admin.id.clone()),
        };
        let id = self.push_entry(a, author, cell, false);
        if let Some(last) = self.journal.last_mut() {
            last.entry.split_confirmed = confirmed;
        }
        self.version += 1;
        Ok(
            json!({ "entry": id, "hlc": { "wall_ms": now(), "counter": 0 }, "committed": false, "undo": undo }),
        )
    }

    fn reassign(&mut self, server: &str) {
        let Some(cell) = self.state.servers.get(server).map(|x| x.cell.clone()) else {
            return;
        };
        let moved: Vec<Assignment> = self
            .assignments
            .iter()
            .filter(|a| a.server == server)
            .cloned()
            .collect();
        self.assignments.retain(|a| a.server != server);
        for a in moved {
            let busy: BTreeSet<String> = self
                .assignments
                .iter()
                .filter(|b| {
                    b.level == a.level
                        && b.app == a.app
                        && b.component == a.component
                        && b.cell == a.cell
                })
                .map(|b| b.server.clone())
                .collect();
            let target = self
                .cell_servers(&cell)
                .filter(|x| {
                    x.id != server && x.has("worker") && self.up(x) && !busy.contains(&x.id)
                })
                .map(|x| {
                    (
                        self.assignments.iter().filter(|b| b.server == x.id).count(),
                        x.id.clone(),
                    )
                })
                .min();
            match target {
                Some((_, t)) => self.assignments.push(Assignment { server: t, ..a }),
                None => match self.unplaced.iter_mut().find(|u| {
                    u.level == a.level
                        && u.app == a.app
                        && u.component == a.component
                        && u.cell == a.cell
                }) {
                    Some(u) => u.missing += 1,
                    None => self.unplaced.push(Unplaced {
                        level: a.level,
                        app: a.app,
                        component: a.component,
                        cell: a.cell,
                        missing: 1,
                    }),
                },
            }
        }
    }

    fn apply(&mut self, a: &Value) {
        let t = now();
        let h = Hlc {
            wall_ms: t,
            counter: 0,
        };
        let st = &mut self.state;
        match s(a, "type") {
            "server_quarantine" => {
                let id = s(a, "server").to_string();
                if let Some(x) = st.servers.get_mut(&id) {
                    x.state = ServerState {
                        state: "quarantined".into(),
                        reason: Some(s(a, "reason").into()),
                        since: Some(h),
                    };
                }
                self.reassign(&id);
            }
            "server_release" => {
                if let Some(x) = st.servers.get_mut(s(a, "server")) {
                    x.state = ServerState {
                        state: "active".into(),
                        reason: None,
                        since: None,
                    };
                }
            }
            "server_dead" => {
                let id = s(a, "server").to_string();
                if let Some(x) = st.servers.get_mut(&id) {
                    x.state = ServerState {
                        state: "dead".into(),
                        reason: None,
                        since: Some(h),
                    };
                }
                self.reassign(&id);
            }
            "server_remove" => {
                let id = s(a, "server").to_string();
                self.reassign(&id);
                if let Some(x) = self.state.servers.get_mut(&id) {
                    x.state = ServerState {
                        state: "removed".into(),
                        reason: None,
                        since: None,
                    };
                }
                self.reports.remove(&id);
            }
            "server_set_roles" => {
                let id = s(a, "server").to_string();
                let roles: Vec<String> = a
                    .get("roles")
                    .and_then(Value::as_array)
                    .map(|r| {
                        r.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let lost_worker = st
                    .servers
                    .get(&id)
                    .is_some_and(|x| x.has("worker") && !roles.iter().any(|r| r == "worker"));
                if let Some(x) = st.servers.get_mut(&id) {
                    x.roles = roles;
                }
                if lost_worker {
                    self.reassign(&id);
                }
            }
            "server_set_price" => {
                if let Some(x) = st.servers.get_mut(s(a, "server")) {
                    x.price = a
                        .get("price")
                        .and_then(|p| serde_json::from_value(p.clone()).ok());
                }
            }
            "cell_quarantine" => {
                if let Some(c) = st.cells.get_mut(s(a, "cell")) {
                    c.quarantined = Some(s(a, "reason").into());
                }
            }
            "cell_release" => {
                if let Some(c) = st.cells.get_mut(s(a, "cell")) {
                    c.quarantined = None;
                }
            }
            "cell_set_guardians" => {
                if let Some(c) = st.cells.get_mut(s(a, "cell")) {
                    c.guardians = a
                        .get("guardians")
                        .and_then(|g| serde_json::from_value(g.clone()).ok())
                        .unwrap_or_default();
                }
            }
            "cell_set_spare_rule" => {
                if let Some(c) = st.cells.get_mut(s(a, "cell")) {
                    c.spare_rule = a
                        .get("spares_per_site")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as u32;
                }
            }
            "guardian_takeover" => {
                st.takeovers.push(Takeover {
                    cell: s(a, "cell").into(),
                    guardian: s(a, "guardian").into(),
                    at: h,
                });
            }
            "level_create" => {
                let id = s(a, "level").to_string();
                let kind: LevelKind = a
                    .get("kind")
                    .and_then(|k| serde_json::from_value(k.clone()).ok())
                    .unwrap_or_default();
                let from = kind.from.clone();
                st.levels.insert(
                    id.clone(),
                    LevelInfo {
                        id: id.clone(),
                        name: s(a, "name").into(),
                        kind,
                        priority: a.get("priority").and_then(Value::as_i64).unwrap_or(0) as i32,
                        servers: None,
                        domain_prefix: a
                            .get("domain_prefix")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        resource_share: a
                            .get("resource_share")
                            .and_then(Value::as_u64)
                            .unwrap_or(100) as u8,
                    },
                );
                if let Some(from) = from {
                    let copied: BTreeMap<String, AppInfo> = st
                        .apps
                        .get(&from)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(k, mut v)| {
                            v.level = id.clone();
                            v.deployed = h;
                            v.previous_version = None;
                            v.previous_manifest = None;
                            (k, v)
                        })
                        .collect();
                    st.apps.insert(id, copied);
                }
            }
            "level_remove" => {
                let l = s(a, "level").to_string();
                st.levels.remove(&l);
                st.apps.remove(&l);
                self.assignments.retain(|x| x.level != l);
            }
            "app_deploy" => {
                let (l, app) = (s(a, "level").to_string(), s(a, "app").to_string());
                let entry = st.apps.entry(l.clone()).or_default();
                let old = entry.get(&app).cloned();
                entry.insert(
                    app.clone(),
                    AppInfo {
                        level: l.clone(),
                        app: app.clone(),
                        manifest: s(a, "manifest").into(),
                        version: s(a, "version").into(),
                        deployed: h,
                        previous_version: old.as_ref().map(|o| o.version.clone()),
                        previous_manifest: old.as_ref().map(|o| o.manifest.clone()),
                    },
                );
                if old.is_none() {
                    let cell = self.me.cell.clone();
                    let workers: Vec<String> = self
                        .cell_servers(&cell)
                        .filter(|x| x.has("worker") && self.up(x))
                        .map(|x| x.id.clone())
                        .collect();
                    for (i, w) in workers.iter().take(2).enumerate() {
                        self.assignments.push(Assignment {
                            level: l.clone(),
                            app: app.clone(),
                            component: "web".into(),
                            cell: cell.clone(),
                            server: w.clone(),
                            slot: i as u32,
                        });
                    }
                }
            }
            "app_remove" => {
                let (l, app) = (s(a, "level").to_string(), s(a, "app").to_string());
                if let Some(m) = st.apps.get_mut(&l) {
                    m.remove(&app);
                }
                self.assignments.retain(|x| !(x.level == l && x.app == app));
                self.unplaced.retain(|x| !(x.level == l && x.app == app));
            }
            "release_start" => {
                let id = s(a, "release").to_string();
                st.releases.insert(
                    id.clone(),
                    Release {
                        id: id.clone(),
                        level: s(a, "level").into(),
                        app: s(a, "app").into(),
                        version: s(a, "version").into(),
                        from_version: a
                            .get("from_version")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        state: ReleaseState {
                            state: "planned".into(),
                            ..Default::default()
                        },
                        started: h,
                        updated: h,
                        history: vec![ReleaseStep {
                            at: h,
                            state: ReleaseState {
                                state: "planned".into(),
                                ..Default::default()
                            },
                        }],
                    },
                );
                self.paces.insert(id, (4, self.ticks));
            }
            "port_open" => {
                if let Some(r) = a
                    .get("rule")
                    .and_then(|r| serde_json::from_value::<PortRule>(r.clone()).ok())
                {
                    st.ports.insert(r.id.clone(), r);
                }
            }
            "port_close" => {
                st.ports.remove(s(a, "rule"));
            }
            "admin_grant" => {
                let id = s(a, "admin").to_string();
                st.admins.insert(
                    id.clone(),
                    AdminInfo {
                        id,
                        name: s(a, "name").into(),
                        role: s(a, "role").into(),
                        scope: a
                            .get("scope")
                            .and_then(|x| serde_json::from_value(x.clone()).ok())
                            .unwrap_or_default(),
                        public_key: None,
                        adapters: a
                            .get("adapters")
                            .and_then(|x| serde_json::from_value(x.clone()).ok())
                            .unwrap_or_default(),
                        granted: h,
                        revoked: None,
                        password_phc: None,
                        totp_sealed: None,
                    },
                );
            }
            "admin_revoke" => {
                if let Some(x) = st.admins.get_mut(s(a, "admin")) {
                    x.revoked = Some(h);
                }
                st.rotations.push(Rotation {
                    scope: Scope {
                        kind: "comb".into(),
                        id: None,
                    },
                    reason: format!("admin {} revoked", s(a, "admin")),
                    at: h,
                });
            }
            "secrets_rotate" => {
                st.rotations.push(Rotation {
                    scope: a
                        .get("scope")
                        .and_then(|x| serde_json::from_value(x.clone()).ok())
                        .unwrap_or_default(),
                    reason: s(a, "reason").into(),
                    at: h,
                });
            }
            "cost_set" => {
                if let Some(item) = a
                    .get("item")
                    .and_then(|i| serde_json::from_value::<CostItem>(i.clone()).ok())
                {
                    st.costs.insert(item.id.clone(), item);
                }
            }
            "cost_remove" => {
                st.costs.remove(s(a, "item"));
            }
            "dns_set" => st.dns = a.get("mode").cloned(),
            "cert_set" => {
                st.certs.insert(
                    s(a, "domain").into(),
                    a.get("mode").cloned().unwrap_or(Value::Null),
                );
            }
            "alert_resolve" => {
                if let Some(x) = st.alerts.get_mut(s(a, "alert")) {
                    x.resolved = Some(h);
                }
            }
            "drill_schedule" => {
                let id = s(a, "drill").to_string();
                st.drills.insert(
                    id.clone(),
                    Drill {
                        id,
                        kind: a
                            .get("kind")
                            .and_then(|k| serde_json::from_value(k.clone()).ok())
                            .unwrap_or_default(),
                        at_ms: a.get("at_ms").and_then(Value::as_u64).unwrap_or(t),
                        state: DrillState {
                            state: "scheduled".into(),
                            ..Default::default()
                        },
                    },
                );
            }
            "drill_update" => {
                if let Some(d) = st.drills.get_mut(s(a, "drill")) {
                    d.state = a
                        .get("state")
                        .and_then(|x| serde_json::from_value(x.clone()).ok())
                        .unwrap_or_default();
                }
            }
            _ => self.apply_extra(a, h),
        }
        st_last(&mut self.state, h);
    }
}

fn st_last(st: &mut CombState, h: Hlc) {
    st.last = st.last.max(h);
}

fn parse_window(s: &str) -> Option<u64> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = n.parse().ok()?;
    Some(match unit {
        "s" => n * 1000,
        "m" => n * 60_000,
        "h" => n * 3_600_000,
        "d" => n * 86_400_000,
        _ => return None,
    })
}

pub fn target_label(t: &Value) -> String {
    match s(t, "kind") {
        "server" => format!("server {}", s(t, "server")),
        "cell" => format!("every server of {}", s(t, "cell")),
        "role" => format!("{} servers of {}", s(t, "role"), s(t, "cell")),
        _ => "unknown target".into(),
    }
}

pub fn drill_label(k: &Value) -> String {
    match s(k, "kind") {
        "kill_server" => format!("kill server {}", s(k, "server")),
        "cut_site" => format!("cut site {} of {}", s(k, "site"), s(k, "cell")),
        "cell_failover" => format!(
            "fail {} over to {} and back",
            s(k, "cell"),
            s(k, "guardian")
        ),
        other => fmt::words(other),
    }
}

pub fn cert_label(m: &Value) -> String {
    match s(m, "mode") {
        "acme_http" => "issued by Let's Encrypt over HTTP on entry servers".into(),
        "acme_dns" => "issued by Let's Encrypt through the DNS provider".into(),
        "uploaded" => format!("uploaded by an admin ({})", s(m, "secret_ref")),
        other => fmt::words(other),
    }
}

fn validate(format: &str, name: &str, text: &str) -> Value {
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut comps: Vec<(String, Option<String>, Vec<String>)> = Vec::new();
    let mut app = name.to_string();
    if text.trim().is_empty() {
        errors.push("the file is empty".into());
    }
    match format {
        "toml" => {
            let mut section = String::new();
            let mut has_app = false;
            let mut health: BTreeSet<String> = BTreeSet::new();
            for (i, raw) in text.lines().enumerate() {
                let line = raw.trim();
                if line.is_empty() {
                    continue;
                }
                if line.starts_with('[') {
                    if !line.ends_with(']') {
                        errors.push(format!("line {}: a section header must end with ]", i + 1));
                        continue;
                    }
                    section = line
                        .trim_matches(|c| c == '[' || c == ']')
                        .trim()
                        .to_string();
                    if section == "app" {
                        has_app = true;
                    } else if let Some(c) = section.strip_prefix("component.") {
                        if !c.contains('.') {
                            comps.push((c.to_string(), None, Vec::new()));
                        }
                    } else if let Some(d) = section.strip_prefix("database.") {
                        notes.push(format!("database {d}: PostgreSQL turns on for this level in the cells of the application"));
                    } else if let Some(b) = section.strip_prefix("bucket.") {
                        notes.push(format!(
                            "bucket {b}: a bucket on the cell's S3 storage, copied to guardians"
                        ));
                    } else if let Some(c) = section.strip_prefix("cache.") {
                        notes.push(format!(
                            "cache {c}: a RIVET instance per cell; its data may be lost on restart"
                        ));
                    } else if let Some(q) = section.strip_prefix("queue.") {
                        notes.push(format!(
                            "queue {q}: an Iggy cluster with three replicas per cell"
                        ));
                    }
                    continue;
                }
                let Some((k, v)) = line.split_once('=') else {
                    errors.push(format!("line {}: expected key = value", i + 1));
                    continue;
                };
                let (k, v) = (k.trim(), v.trim());
                if section == "app" && k == "name" {
                    app = v.trim_matches('"').to_string();
                }
                if let Some(c) = section.strip_prefix("component.")
                    && !c.contains('.')
                {
                    if k == "image"
                        && let Some(last) = comps.last_mut()
                    {
                        last.1 = Some(v.trim_matches('"').to_string());
                    }
                    if k == "health" {
                        health.insert(c.to_string());
                    }
                    if k == "ports"
                        && let Some(last) = comps.last_mut()
                    {
                        last.2.push(v.to_string());
                    }
                }
            }
            if !has_app {
                errors.push("missing [app] section".into());
            }
            for (c, _, _) in &comps {
                if !health.contains(c) {
                    warnings.push(format!("component {c} has no health check; releases switch traffic as soon as it starts"));
                }
            }
        }
        "compose" => {
            if !text.contains("services:") {
                errors.push("no services: section".into());
            }
            let mut in_services = false;
            let mut current: Option<usize> = None;
            for raw in text.lines() {
                if raw.trim().is_empty() {
                    continue;
                }
                let indent = raw.len() - raw.trim_start().len();
                let line = raw.trim();
                if indent == 0 {
                    in_services = line.starts_with("services:");
                    current = None;
                    continue;
                }
                if !in_services {
                    continue;
                }
                if indent == 2 && line.ends_with(':') {
                    comps.push((line.trim_end_matches(':').to_string(), None, Vec::new()));
                    current = Some(comps.len() - 1);
                    continue;
                }
                let Some(ci) = current else { continue };
                if let Some(img) = line.strip_prefix("image:") {
                    comps[ci].1 = Some(img.trim().trim_matches('"').to_string());
                } else if line.starts_with("build:") {
                    errors.push(format!(
                        "{} builds from source; push an image and use image:",
                        comps[ci].0
                    ));
                } else if line.starts_with("privileged:") && line.contains("true") {
                    errors.push(format!(
                        "{} asks for privileged mode, which Celliary does not run",
                        comps[ci].0
                    ));
                } else if line.starts_with("- \"")
                    || line.starts_with("- '")
                    || (line.starts_with("- ")
                        && line.contains(':')
                        && line.chars().nth(2).is_some_and(|c| c.is_ascii_digit()))
                {
                    comps[ci].2.push(
                        line.trim_start_matches("- ")
                            .trim_matches(|c| c == '"' || c == '\'')
                            .to_string(),
                    );
                } else if line.starts_with("volumes:") {
                    notes.push(format!(
                        "volumes of {} become a bucket or a local disk; check the manifest",
                        comps[ci].0
                    ));
                } else if line.starts_with("depends_on:") {
                    notes.push(format!(
                        "depends_on of {} is ignored; components start in any order",
                        comps[ci].0
                    ));
                }
            }
            for (c, _, ports) in &comps {
                for p in ports {
                    notes.push(format!("port {p} of {c} is assumed to be HTTP"));
                }
            }
            if !comps.is_empty() {
                warnings.push("compose files have no health checks Celliary can use; add them in the manifest".into());
            }
        }
        "quadlet" => {
            if !text.contains("[Container]") {
                errors.push("no [Container] section".into());
            }
            let mut image = None;
            let mut ports = Vec::new();
            let mut health = false;
            for line in text.lines().map(str::trim) {
                if let Some(v) = line.strip_prefix("Image=") {
                    image = Some(v.to_string());
                }
                if let Some(v) = line.strip_prefix("PublishPort=") {
                    ports.push(v.to_string());
                }
                if line.starts_with("HealthCmd=") {
                    health = true;
                }
                if let Some(v) = line.strip_prefix("ContainerName=") {
                    app = v.to_string();
                }
            }
            if image.is_none() {
                errors.push("no Image= line".into());
            }
            if !health {
                warnings.push(
                    "no HealthCmd=; releases switch traffic as soon as the container starts".into(),
                );
            }
            for p in &ports {
                notes.push(format!("PublishPort={p} becomes a port of the component; only entry servers listen publicly"));
            }
            comps.push((app.clone(), image, ports));
        }
        other => errors.push(format!("unknown format {other}")),
    }
    if comps.is_empty() && errors.is_empty() {
        errors.push("no components found".into());
    }
    for (c, img, _) in &comps {
        match img {
            None => errors.push(format!("component {c} has no image")),
            Some(i) if !i.contains("@sha256:") => {
                warnings.push(format!(
                    "image of {c} is not pinned by digest; servers may run different builds"
                ));
            }
            _ => {}
        }
    }
    let mut toml = format!("[app]\nname = \"{app}\"\n");
    for (c, img, ports) in &comps {
        toml.push_str(&format!(
            "\n[component.{c}]\nimage = \"{}\"\n",
            img.clone().unwrap_or_default()
        ));
        if let Some(p) = ports.first() {
            let inner = p
                .rsplit(':')
                .next()
                .unwrap_or(p)
                .trim_matches(|ch: char| !ch.is_ascii_digit());
            if !inner.is_empty() {
                toml.push_str(&format!("ports = {{ http = {inner} }}\n"));
            }
        }
    }
    json!({
        "ok": errors.is_empty(),
        "errors": errors,
        "warnings": warnings,
        "notes": notes,
        "manifest": if format == "toml" { text.to_string() } else { toml },
        "app": app,
        "components": comps.iter().map(|c| c.0.clone()).collect::<Vec<_>>(),
    })
}
