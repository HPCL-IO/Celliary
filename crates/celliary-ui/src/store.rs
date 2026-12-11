use crate::api::{self, ApiErr};
use crate::dto::*;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    Map,
    Cell(String),
    Server(String),
    Apps,
    Releases,
    Apm,
    Trace(String),
    Logs,
    Journal,
    Conflicts,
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

impl Route {
    pub fn parse(hash: &str) -> Route {
        let h = hash.trim_start_matches('#').trim_start_matches('/');
        let parts: Vec<&str> = h.split('/').filter(|p| !p.is_empty()).collect();
        let dec = |s: &str| {
            js_sys::decode_uri_component(s)
                .map(String::from)
                .unwrap_or_else(|_| s.to_string())
        };
        match parts.as_slice() {
            ["cell", id] => Route::Cell(dec(id)),
            ["server", id] => Route::Server(dec(id)),
            ["apps"] => Route::Apps,
            ["releases"] => Route::Releases,
            ["apm"] => Route::Apm,
            ["apm", "trace", id] => Route::Trace(dec(id)),
            ["logs"] => Route::Logs,
            ["journal"] => Route::Journal,
            ["conflicts"] => Route::Conflicts,
            ["costs"] => Route::Costs,
            ["admins"] => Route::Admins,
            ["dns"] | ["secrets"] => Route::Secrets,
            ["drills"] => Route::Drills,
            ["network"] => Route::Network,
            ["data"] => Route::Data,
            ["alerting"] => Route::Alerting,
            ["upgrades"] => Route::Upgrades,
            ["units"] => Route::Units,
            _ => Route::Map,
        }
    }

    pub fn hash(&self) -> String {
        match self {
            Route::Map => "#/".into(),
            Route::Cell(id) => format!("#/cell/{}", api::q(id)),
            Route::Server(id) => format!("#/server/{}", api::q(id)),
            Route::Apps => "#/apps".into(),
            Route::Releases => "#/releases".into(),
            Route::Apm => "#/apm".into(),
            Route::Trace(id) => format!("#/apm/trace/{}", api::q(id)),
            Route::Logs => "#/logs".into(),
            Route::Journal => "#/journal".into(),
            Route::Conflicts => "#/conflicts".into(),
            Route::Costs => "#/costs".into(),
            Route::Admins => "#/admins".into(),
            Route::Secrets => "#/secrets".into(),
            Route::Drills => "#/drills".into(),
            Route::Network => "#/network".into(),
            Route::Data => "#/data".into(),
            Route::Alerting => "#/alerting".into(),
            Route::Upgrades => "#/upgrades".into(),
            Route::Units => "#/units".into(),
        }
    }

    pub fn on_map(&self) -> bool {
        matches!(self, Route::Map | Route::Cell(_) | Route::Server(_))
    }

    pub fn title(&self) -> &'static str {
        match self {
            Route::Map | Route::Cell(_) | Route::Server(_) => "Map",
            Route::Apps => "Levels and applications",
            Route::Releases => "Releases",
            Route::Apm | Route::Trace(_) => "APM",
            Route::Logs => "Logs",
            Route::Journal => "Audit log",
            Route::Conflicts => "Conflicts",
            Route::Costs => "Costs",
            Route::Admins => "Admins",
            Route::Secrets => "Secrets, certificates and DNS",
            Route::Drills => "Drills",
            Route::Network => "Network",
            Route::Data => "Data services and backups",
            Route::Alerting => "Alerts and on-duty",
            Route::Upgrades => "Celliary upgrades",
            Route::Units => "Units and names",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Theme {
    System,
    Light,
    Dark,
}

impl Theme {
    pub fn next(self) -> Theme {
        match self {
            Theme::System => Theme::Light,
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Theme::System => "System theme",
            Theme::Light => "Light theme",
            Theme::Dark => "Dark theme",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Live {
    Connecting,
    On,
    Lost,
    Demo,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub token: String,
    pub expires_ms: u64,
    pub admin: AdminInfo,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Info,
    Good,
    Bad,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub tone: Tone,
    pub text: String,
    pub detail: Option<String>,
    pub undo: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text,
    Mono,
    Number,
    Select(Vec<(String, String)>),
    Checks(Vec<(String, String)>),
    DateTime,
    Secret,
    Area,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    pub value: String,
    pub hint: Option<String>,
}

impl Field {
    pub fn new(key: &str, label: &str, kind: FieldKind, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            kind,
            value: value.into(),
            hint: None,
        }
    }

    pub fn hint(mut self, h: &str) -> Self {
        self.hint = Some(h.into());
        self
    }
}

pub type Values = BTreeMap<String, String>;
pub type Builder = Arc<dyn Fn(&Values) -> Result<Value, String> + Send + Sync>;
pub type Done = Arc<dyn Fn(Value) + Send + Sync>;

pub fn request(method: &str, path: impl Into<String>, body: Value) -> Value {
    serde_json::json!({ "method": method, "path": path.into(), "body": body })
}

#[derive(Clone)]
pub struct ActionSpec {
    pub title: String,
    pub verb: String,
    pub danger: bool,
    pub intro: Option<String>,
    pub fields: Vec<Field>,
    pub build: Builder,
    pub then: Option<Route>,
    pub direct: bool,
    pub notes: Vec<String>,
    pub typed: Option<String>,
    pub done: Option<Done>,
}

impl ActionSpec {
    pub fn fixed(title: &str, verb: &str, danger: bool, action: Value) -> Self {
        Self {
            title: title.into(),
            verb: verb.into(),
            danger,
            intro: None,
            fields: Vec::new(),
            build: Arc::new(move |_| Ok(action.clone())),
            then: None,
            direct: false,
            notes: Vec::new(),
            typed: None,
            done: None,
        }
    }

    pub fn form(
        title: &str,
        verb: &str,
        danger: bool,
        fields: Vec<Field>,
        build: impl Fn(&Values) -> Result<Value, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            verb: verb.into(),
            danger,
            intro: None,
            fields,
            build: Arc::new(build),
            then: None,
            direct: false,
            notes: Vec::new(),
            typed: None,
            done: None,
        }
    }

    pub fn call(
        title: &str,
        verb: &str,
        danger: bool,
        fields: Vec<Field>,
        build: impl Fn(&Values) -> Result<Value, String> + Send + Sync + 'static,
    ) -> Self {
        let mut s = Self::form(title, verb, danger, fields, build);
        s.direct = true;
        s
    }

    pub fn notes(mut self, n: &[&str]) -> Self {
        self.notes = n.iter().map(|x| x.to_string()).collect();
        self
    }

    pub fn note(mut self, n: impl Into<String>) -> Self {
        self.notes.push(n.into());
        self
    }

    pub fn typed(mut self, word: impl Into<String>) -> Self {
        self.typed = Some(word.into());
        self
    }

    pub fn done(mut self, f: impl Fn(Value) + Send + Sync + 'static) -> Self {
        self.done = Some(Arc::new(f));
        self
    }

    pub fn intro(mut self, s: impl Into<String>) -> Self {
        self.intro = Some(s.into());
        self
    }

    pub fn then(mut self, r: Route) -> Self {
        self.then = Some(r);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reveal {
    pub title: String,
    pub label: String,
    pub value: String,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub cell: String,
    pub guardians: Vec<Guardian>,
}

#[derive(Clone, Copy)]
pub struct Ctx {
    pub demo: bool,
    pub session: RwSignal<Option<Session>>,
    pub notice: RwSignal<Option<String>>,
    pub route: RwSignal<Route>,
    pub overview: RwSignal<Option<Overview>>,
    pub overview_err: RwSignal<Option<ApiErr>>,
    pub state: RwSignal<Option<CombState>>,
    pub server_now: RwSignal<u64>,
    pub clock: RwSignal<u64>,
    pub pulse: RwSignal<u64>,
    pub version: RwSignal<u64>,
    pub slow: RwSignal<u64>,
    pub live: RwSignal<Live>,
    pub theme: RwSignal<Theme>,
    pub dark: RwSignal<bool>,
    pub dialog: RwSignal<Option<ActionSpec>>,
    pub toasts: RwSignal<Vec<Toast>>,
    pub palette: RwSignal<bool>,
    pub help: RwSignal<bool>,
    pub tray: RwSignal<bool>,
    pub more: RwSignal<bool>,
    pub pick: RwSignal<Option<Pick>>,
    pub globe: RwSignal<bool>,
    pub map_cmd: RwSignal<Option<(u64, MapCmd)>>,
    pub change: RwSignal<Option<Change>>,
    pub reveal: RwSignal<Option<Reveal>>,
    pub tab_hint: RwSignal<Option<(Route, &'static str)>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MapCmd {
    Fit,
    ZoomIn,
    ZoomOut,
}

thread_local! {
    static CTX: OnceCell<Ctx> = const { OnceCell::new() };
}

pub fn ctx() -> Ctx {
    CTX.with(|c| *c.get().expect("context is set at start"))
}

fn storage(session: bool) -> Option<web_sys::Storage> {
    let w = window();
    if session {
        w.session_storage().ok().flatten()
    } else {
        w.local_storage().ok().flatten()
    }
}

pub fn load(session: bool, key: &str) -> Option<String> {
    storage(session).and_then(|s| s.get_item(key).ok().flatten())
}

pub fn save(session: bool, key: &str, value: Option<&str>) {
    if let Some(s) = storage(session) {
        let _ = match value {
            Some(v) => s.set_item(key, v),
            None => s.remove_item(key),
        };
    }
}

fn detect_demo() -> bool {
    let search = window().location().search().unwrap_or_default();
    let on = search
        .trim_start_matches('?')
        .split('&')
        .any(|p| p == "demo=1" || p == "demo");
    if on {
        save(true, "celliary.demo", Some("1"));
    }
    on || load(true, "celliary.demo").as_deref() == Some("1")
}

fn stored_session() -> Option<Session> {
    let token = load(true, "celliary.token")?;
    let expires_ms = load(true, "celliary.expires")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if expires_ms != 0 && expires_ms < crate::fmt::now_ms() {
        return None;
    }
    let admin = load(true, "celliary.admin")
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    Some(Session {
        token,
        expires_ms,
        admin,
    })
}

impl Ctx {
    pub fn init() -> Ctx {
        let demo = detect_demo();
        let theme = match load(false, "celliary.theme").as_deref() {
            Some("light") => Theme::Light,
            Some("dark") => Theme::Dark,
            _ => Theme::System,
        };
        let route = Route::parse(&window().location().hash().unwrap_or_default());
        let c = Ctx {
            demo,
            session: RwSignal::new(if demo { None } else { stored_session() }),
            notice: RwSignal::new(None),
            route: RwSignal::new(route),
            overview: RwSignal::new(None),
            overview_err: RwSignal::new(None),
            state: RwSignal::new(None),
            server_now: RwSignal::new(crate::fmt::now_ms()),
            clock: RwSignal::new(crate::fmt::now_ms()),
            pulse: RwSignal::new(0),
            version: RwSignal::new(0),
            slow: RwSignal::new(0),
            live: RwSignal::new(if demo { Live::Demo } else { Live::Connecting }),
            theme: RwSignal::new(theme),
            dark: RwSignal::new(false),
            dialog: RwSignal::new(None),
            toasts: RwSignal::new(Vec::new()),
            palette: RwSignal::new(false),
            help: RwSignal::new(false),
            tray: RwSignal::new(false),
            more: RwSignal::new(false),
            pick: RwSignal::new(None),
            globe: RwSignal::new(load(false, "celliary.globe").as_deref() == Some("1")),
            map_cmd: RwSignal::new(None),
            change: RwSignal::new(None),
            reveal: RwSignal::new(None),
            tab_hint: RwSignal::new(None),
        };
        CTX.with(|cell| {
            let _ = cell.set(c);
        });
        c
    }

    pub fn go_tab(&self, r: Route, tab: &'static str) {
        self.tab_hint.set(Some((r.clone(), tab)));
        self.go(r);
    }

    pub fn go(&self, r: Route) {
        let h = r.hash();
        if window().location().hash().unwrap_or_default() != h {
            let _ = window().location().set_hash(&h);
        }
        self.route.set(r);
    }

    pub fn set_theme(&self, t: Theme) {
        self.theme.set(t);
        save(
            false,
            "celliary.theme",
            if t == Theme::System {
                None
            } else {
                Some(t.key())
            },
        );
    }

    pub fn signed_in(&self, s: Session) {
        save(true, "celliary.token", Some(&s.token));
        save(true, "celliary.expires", Some(&s.expires_ms.to_string()));
        save(
            true,
            "celliary.admin",
            serde_json::to_string(&s.admin).ok().as_deref(),
        );
        self.notice.set(None);
        self.session.set(Some(s));
    }

    pub fn session_ended(&self, why: &str) {
        save(true, "celliary.token", None);
        save(true, "celliary.expires", None);
        save(true, "celliary.admin", None);
        if self.session.get_untracked().is_some() {
            self.notice.set(Some(why.to_string()));
        }
        self.session.set(None);
        self.overview.set(None);
        self.state.set(None);
        self.dialog.set(None);
        self.reveal.set(None);
    }

    pub fn toast(
        &self,
        tone: Tone,
        text: impl Into<String>,
        detail: Option<String>,
        undo: Option<Value>,
    ) {
        let id = (js_sys::Math::random() * 1e15) as u64;
        let t = Toast {
            id,
            tone,
            text: text.into(),
            detail,
            undo,
        };
        self.toasts.update(|list| {
            list.push(t);
            while list.len() > 4 {
                list.remove(0);
            }
        });
        let toasts = self.toasts;
        let wait = if tone == Tone::Bad { 12_000 } else { 9_000 };
        set_timeout(
            move || {
                toasts.try_update(|l| l.retain(|t| t.id != id));
            },
            std::time::Duration::from_millis(wait),
        );
    }

    pub fn bump(&self) {
        self.change.set(None);
        self.pulse.update(|p| *p += 1);
        self.version.update(|p| *p += 1);
    }

    pub fn open(&self, spec: ActionSpec) {
        self.dialog.set(Some(spec));
    }

    pub fn map(&self, cmd: MapCmd) {
        let n = crate::fmt::now_ms();
        self.map_cmd.set(Some((n, cmd)));
    }

    pub fn cell(&self, id: &str) -> Option<CellCard> {
        self.overview.with_untracked(|o| {
            o.as_ref()
                .and_then(|o| o.cells.iter().find(|c| c.id == id).cloned())
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Load<T> {
    pub data: Option<T>,
    pub err: Option<ApiErr>,
    pub busy: bool,
}

impl<T> Default for Load<T> {
    fn default() -> Self {
        Self {
            data: None,
            err: None,
            busy: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Every {
    Pulse,
    Version,
    Slow,
    Once,
    Kinds(&'static [&'static str]),
    SlowOr(&'static [&'static str]),
}

pub fn touches(kinds: &[&str]) -> bool {
    let c = ctx();
    c.change.with_untracked(|ch| match ch {
        None => true,
        Some(ch) => {
            ch.full || ch.kinds.is_empty() || ch.kinds.iter().any(|k| kinds.contains(&k.as_str()))
        }
    })
}

pub fn fetch_on<T>(path: impl Fn() -> Option<String> + 'static, every: Every) -> RwSignal<Load<T>>
where
    T: DeserializeOwned + PartialEq + Clone + Send + Sync + 'static,
{
    let c = ctx();
    let sig: RwSignal<Load<T>> = RwSignal::new(Load::default());
    let last: StoredValue<Option<String>> = StoredValue::new(None);
    let seq: StoredValue<u64> = StoredValue::new(0);
    let busy: StoredValue<bool> = StoredValue::new(false);
    let marks: StoredValue<(u64, u64)> = StoredValue::new((0, 0));
    Effect::new(move |_| {
        let p = path();
        let mut skip = false;
        match every {
            Every::Pulse => c.pulse.track(),
            Every::Version => c.version.track(),
            Every::Slow => c.slow.track(),
            Every::Once => {}
            Every::Kinds(kinds) | Every::SlowOr(kinds) => {
                let v = c.version.get();
                let sl = if matches!(every, Every::SlowOr(_)) {
                    c.slow.get()
                } else {
                    0
                };
                let (lv, ls) = marks.get_value();
                marks.set_value((v, sl));
                skip = v != lv && sl == ls && !touches(kinds);
            }
        }
        let Some(p) = p else {
            sig.set(Load {
                data: None,
                err: None,
                busy: false,
            });
            last.set_value(None);
            return;
        };
        let changed = last.with_value(|l| l.as_deref() != Some(p.as_str()));
        if skip && !changed && sig.with_untracked(|l| l.data.is_some() || l.err.is_some()) {
            return;
        }
        if changed {
            last.set_value(Some(p.clone()));
            sig.set(Load::default());
        } else if busy.get_value() {
            return;
        }
        let n = seq.get_value() + 1;
        seq.set_value(n);
        busy.set_value(true);
        spawn_local(async move {
            let r = api::get::<T>(&p).await;
            if seq.try_get_value() != Some(n) {
                return;
            }
            busy.try_set_value(false);
            sig.try_update(|l| {
                match r {
                    Ok(d) => {
                        if l.data.as_ref() != Some(&d) {
                            l.data = Some(d);
                        }
                        l.err = None;
                    }
                    Err(e) => {
                        if changed {
                            l.data = None;
                        }
                        l.err = Some(e);
                    }
                }
                l.busy = false;
            });
        });
    });
    sig
}

thread_local! {
    static STATE_AT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn refresh_overview() {
    let c = ctx();
    spawn_local(async move {
        match api::get::<Overview>("/overview").await {
            Ok(mut o) => {
                let now = o.now_ms;
                o.now_ms = 0;
                let old_version = c
                    .overview
                    .with_untracked(|x| x.as_ref().map(|x| x.journal.version));
                if c.overview.with_untracked(|x| x.as_ref() != Some(&o)) {
                    let v = o.journal.version;
                    c.overview.set(Some(o));
                    if old_version != Some(v) && STATE_AT.with(|s| s.get()) != v {
                        refresh_state_at(v);
                    }
                }
                if now > 0 {
                    c.server_now.set(now);
                }
                if c.overview_err.with_untracked(|e| e.is_some()) {
                    c.overview_err.set(None);
                }
            }
            Err(e) => {
                if e.status != 401 {
                    c.overview_err.set(Some(e));
                }
            }
        }
    });
}

pub fn refresh_state_at(version: u64) {
    STATE_AT.with(|s| s.set(version));
    refresh_state();
}

pub fn refresh_state() {
    let c = ctx();
    spawn_local(async move {
        if let Ok(s) = api::get::<CombState>("/state").await
            && c.state.with_untracked(|x| x.as_ref() != Some(&s))
        {
            c.state.set(Some(s));
        }
    });
}
