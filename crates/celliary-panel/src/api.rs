use crate::auth::{self, Authed};
use crate::consequences::{self, Preview};
use crate::ctx::Panel;
use crate::error::{ApiError, ApiResult};
use crate::views::{self, CellDetail, CostSummary, Latency, Overview, ServerDetail};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use celliary_cell::Placement;
use celliary_core::action::Draft;
use celliary_core::*;
use celliary_journal::WriteError;
use futures::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;

pub async fn health(State(p): State<Panel>) -> Json<Value> {
    let me = p.me();
    Json(json!({
        "ok": true,
        "server": me.as_ref().map(|m| m.0.to_string()),
        "cell": me.as_ref().map(|m| m.1.to_string()),
        "version": env!("CARGO_PKG_VERSION"),
        "now_ms": p.now_ms(),
    }))
}

pub async fn openapi() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        crate::openapi::spec(),
    )
}

#[derive(Deserialize)]
pub struct PasswordLogin {
    pub admin: AdminId,
    pub password: String,
    pub otp: Option<String>,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub token: String,
    pub expires_ms: u64,
    pub admin: AdminInfo,
}

pub(crate) fn session(p: &Panel, admin: &AdminInfo) -> ApiResult<Json<LoginResponse>> {
    let (token, expires_ms) = auth::issue(p, admin)?;
    Ok(Json(LoginResponse {
        token,
        expires_ms,
        admin: admin.public_view(),
    }))
}

pub async fn login(
    State(p): State<Panel>,
    Json(body): Json<PasswordLogin>,
) -> ApiResult<Json<LoginResponse>> {
    let admin = auth::login_password(&p, &body.admin, body.password, body.otp).await?;
    session(&p, &admin)
}

#[derive(Deserialize)]
pub struct ChallengeRequest {
    pub admin: AdminId,
}

pub async fn login_challenge(
    State(p): State<Panel>,
    Json(body): Json<ChallengeRequest>,
) -> Json<Value> {
    let c = auth::challenge(&p, &body.admin);
    Json(json!({
        "nonce": c.nonce,
        "expires_ms": c.expires * 1000,
        "message": String::from_utf8_lossy(&c.message()),
    }))
}

#[derive(Deserialize)]
pub struct KeyLogin {
    pub admin: AdminId,
    pub nonce: String,
    pub signature: String,
}

pub async fn login_key(
    State(p): State<Panel>,
    Json(body): Json<KeyLogin>,
) -> ApiResult<Json<LoginResponse>> {
    let admin = auth::login_key(&p, &body.admin, &body.nonce, &body.signature)?;
    session(&p, &admin)
}

pub async fn logout(State(p): State<Panel>, Authed(_, token): Authed) -> StatusCode {
    auth::end(&p, &token);
    StatusCode::NO_CONTENT
}

pub async fn me(State(p): State<Panel>, Authed(admin, _): Authed) -> Json<Value> {
    Json(
        json!({ "admin": admin.public_view(), "server": p.me().map(|m| m.0), "cell": p.me().map(|m| m.1) }),
    )
}

pub async fn overview(State(p): State<Panel>, _a: Authed) -> Json<Overview> {
    Json(views::overview(&p))
}

pub async fn state(State(p): State<Panel>, _a: Authed) -> Json<CombState> {
    Json(views::sanitized(&p.journal.state()))
}

pub async fn cell(
    State(p): State<Panel>,
    _a: Authed,
    Path(cell): Path<String>,
) -> ApiResult<Json<CellDetail>> {
    let cell = CellId::new(cell).map_err(|e| ApiError::bad_request(e.to_string()))?;
    views::cell_detail(&p, &cell)
        .await
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("no cell {cell}")))
}

pub async fn server(
    State(p): State<Panel>,
    _a: Authed,
    Path(server): Path<String>,
) -> ApiResult<Json<ServerDetail>> {
    let server = ServerId::new(server).map_err(|e| ApiError::bad_request(e.to_string()))?;
    views::server_detail(&p, &server)
        .await
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("no server {server}")))
}

#[derive(Deserialize)]
pub struct JournalQuery {
    pub before: Option<String>,
    pub limit: Option<usize>,
    pub kind: Option<String>,
    pub cell: Option<String>,
    pub author: Option<String>,
}

#[derive(Serialize)]
pub struct JournalRow {
    pub entry: Entry,
    pub committed: bool,
    pub rejected: Option<String>,
}

#[derive(Serialize)]
pub struct JournalPage {
    pub entries: Vec<JournalRow>,
    pub next: Option<String>,
}

fn cursor(e: &Entry) -> String {
    format!(
        "{}.{}.{}.{}",
        e.hlc.wall_ms, e.hlc.counter, e.id.origin, e.id.seq
    )
}

fn parse_cursor(s: &str) -> Option<OrderKey> {
    let mut it = s.splitn(4, '.');
    let wall = it.next()?.parse().ok()?;
    let counter = it.next()?.parse().ok()?;
    let origin = ServerId::new(it.next()?).ok()?;
    let seq = it.next()?.parse().ok()?;
    Some((Hlc::new(wall, counter), origin, seq))
}

pub async fn journal(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<JournalQuery>,
) -> ApiResult<Json<JournalPage>> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let before = match &q.before {
        Some(c) => Some(parse_cursor(c).ok_or_else(|| ApiError::bad_request("bad cursor"))?),
        None => None,
    };
    let entries = p.journal.page(before.as_ref(), limit, |e| {
        q.kind.as_deref().is_none_or(|k| e.action.kind() == k)
            && q.cell.as_deref().is_none_or(|c| {
                e.cell.as_ref().is_some_and(|x| x.as_str() == c)
                    || e.action.cell().is_some_and(|x| x.as_str() == c)
            })
            && q.author
                .as_deref()
                .is_none_or(|a| matches!(&e.author, Author::Admin(x) if x.as_str() == a))
    });
    let rejected: BTreeMap<EntryId, String> = p.journal.with_state(|s| {
        s.rejected
            .iter()
            .map(|r| (r.id.clone(), r.reason.clone()))
            .collect()
    });
    let next = (entries.len() == limit)
        .then(|| entries.last().map(cursor))
        .flatten();
    let entries = entries
        .into_iter()
        .map(|mut e| {
            let view = e.action.public_view();
            e.set_action(view);
            JournalRow {
                committed: p.journal.committed(&e.id),
                rejected: rejected.get(&e.id).cloned(),
                entry: e,
            }
        })
        .collect();
    Ok(Json(JournalPage { entries, next }))
}

pub async fn conflicts(State(p): State<Panel>, _a: Authed) -> Json<Vec<Conflict>> {
    Json(p.journal.with_state(|s| s.conflicts.clone()))
}

#[derive(Deserialize)]
pub struct ActionRequest {
    pub action: Action,
    #[serde(default)]
    pub split_confirmed: bool,
    #[serde(default)]
    pub root_sigs: Vec<String>,
}

impl ActionRequest {
    fn draft(self) -> Draft {
        let mut d = Draft::new(self.action);
        d.split_confirmed = self.split_confirmed;
        d.root_sigs = self.root_sigs;
        d
    }
}

pub async fn preview(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(req): Json<ActionRequest>,
) -> Json<Preview> {
    Json(consequences::preview(&p, &admin, &req.draft()))
}

pub async fn act(
    State(p): State<Panel>,
    Authed(admin, token): Authed,
    Json(req): Json<ActionRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let draft = req.draft();
    let preview = consequences::preview(&p, &admin, &draft);
    let revoking_self = matches!(&draft.action, Action::AdminRevoke { admin: a } if a == &admin.id);
    match p
        .journal
        .write(draft, Author::Admin(admin.id.clone()), p.now_ms())
    {
        Ok(e) => {
            if revoking_self {
                auth::end(&p, &token);
            }
            Ok((
                StatusCode::CREATED,
                Json(
                    json!({ "entry": e.id, "hlc": e.hlc, "committed": p.journal.committed(&e.id), "undo": preview.undo }),
                ),
            ))
        }
        Err(e) => Err(write_error(e)),
    }
}

pub fn write_error(e: WriteError) -> ApiError {
    match e {
        WriteError::SplitConfirmationNeeded(cells) => ApiError::new(
            StatusCode::CONFLICT,
            "split_confirmation_needed",
            "some cells are unreachable; confirm the action explicitly",
        )
        .with(json!({ "unreachable": cells })),
        WriteError::Rejected(reason)
            if reason.contains("may not") || reason.contains("revoked") =>
        {
            ApiError::forbidden(reason)
        }
        WriteError::Rejected(reason) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "rejected", reason)
        }
        WriteError::ClockOff => {
            ApiError::unavailable("this server's clock is being repaired; use another server")
        }
        e => ApiError::internal(e.to_string()),
    }
}

pub fn write_as(p: &Panel, admin: &AdminInfo, draft: Draft) -> ApiResult<Entry> {
    p.journal
        .write(draft, Author::Admin(admin.id.clone()), p.now_ms())
        .map_err(write_error)
}

pub async fn duty(p: &Panel, duty: &str, call: &str, body: Value) -> ApiResult<Value> {
    let tools = p
        .tools
        .as_ref()
        .ok_or_else(|| ApiError::unavailable("this panel has no access to its server's duties"))?;
    tools
        .duty(duty, call, body)
        .await
        .map_err(|(status, message)| match status {
            400 => ApiError::bad_request(message),
            403 => ApiError::forbidden(message),
            404 => ApiError::not_found(message),
            _ => ApiError::new(StatusCode::BAD_GATEWAY, "duty_failed", message),
        })
}

pub async fn events(
    State(p): State<Panel>,
    _a: Authed,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = p.journal.subscribe();
    let seen = p.journal.vv();
    let stream = futures::stream::unfold((rx, p, seen), |(mut rx, p, seen)| async move {
        let changed = tokio::select! {
            r = rx.changed() => r.is_ok(),
            _ = tokio::time::sleep(Duration::from_secs(2)) => false,
        };
        let version = *rx.borrow_and_update();
        let (event, seen) = if changed {
            let now_vv = p.journal.vv();
            let mut change = views::changes(&p.journal, &seen, &now_vv);
            change.version = version;
            change.now_ms = p.now_ms();
            let data = serde_json::to_string(&change).unwrap_or_default();
            (Event::default().event("version").data(data), now_vv)
        } else {
            let data = json!({ "version": version, "now_ms": p.now_ms() }).to_string();
            (Event::default().event("tick").data(data), seen)
        };
        Some((Ok(event), (rx, p, seen)))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

pub async fn latency(State(p): State<Panel>, _a: Authed) -> Json<Latency> {
    Json(views::latency(&p).await)
}

#[derive(Deserialize)]
pub struct ReleasesQuery {
    pub level: Option<String>,
    pub app: Option<String>,
    #[serde(default)]
    pub active: bool,
    pub limit: Option<usize>,
}

pub async fn releases(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<ReleasesQuery>,
) -> Json<Vec<views::ReleaseView>> {
    Json(views::releases(
        &p,
        q.level.as_deref(),
        q.app.as_deref(),
        q.active,
        q.limit.unwrap_or(100).clamp(1, 500),
    ))
}

pub async fn costs(State(p): State<Panel>, _a: Authed) -> Json<CostSummary> {
    Json(views::costs(&p))
}

#[derive(Deserialize)]
pub struct PlacementQuery {
    pub cell: Option<String>,
}

pub async fn placement(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<PlacementQuery>,
) -> Json<Placement> {
    let state = p.journal.state();
    let (_, mut placement) = p.placement(&state);
    if let Some(c) = q.cell {
        placement.assignments.retain(|a| a.cell.as_str() == c);
        placement.unplaced.retain(|u| u.cell.as_str() == c);
    }
    Json(placement)
}

#[derive(Deserialize)]
pub struct ManifestRequest {
    pub format: String,
    pub name: Option<String>,
    pub text: String,
}

pub async fn validate_manifest(
    State(p): State<Panel>,
    _a: Authed,
    Json(req): Json<ManifestRequest>,
) -> ApiResult<Json<Value>> {
    let tools = p
        .manifests
        .as_ref()
        .ok_or_else(|| ApiError::unavailable("manifest tools are not configured"))?;
    Ok(Json(tools.validate(
        &req.format,
        req.name.as_deref().unwrap_or("app"),
        &req.text,
    )))
}

async fn obs(
    p: &Panel,
    what: &str,
    mut params: BTreeMap<String, String>,
) -> ApiResult<Json<Value>> {
    let obs = p
        .obs
        .as_ref()
        .ok_or_else(|| ApiError::unavailable("the observability store is not configured"))?;
    params.remove("token");
    obs.query(what, &params)
        .await
        .map(Json)
        .map_err(|e| match e {
            crate::ObsError::BadRequest(m) => {
                ApiError::new(StatusCode::BAD_REQUEST, "bad_request", m)
            }
            crate::ObsError::Upstream(m) => {
                ApiError::new(StatusCode::BAD_GATEWAY, "observability", m)
            }
        })
}

pub async fn apm_services(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<BTreeMap<String, String>>,
) -> ApiResult<Json<Value>> {
    obs(&p, "services", q).await
}

pub async fn apm_map(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<BTreeMap<String, String>>,
) -> ApiResult<Json<Value>> {
    obs(&p, "map", q).await
}

pub async fn apm_trace(
    State(p): State<Panel>,
    _a: Authed,
    Path(trace): Path<String>,
) -> ApiResult<Json<Value>> {
    obs(
        &p,
        "trace",
        BTreeMap::from([("trace_id".to_string(), trace)]),
    )
    .await
}

pub async fn apm_slow(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<BTreeMap<String, String>>,
) -> ApiResult<Json<Value>> {
    obs(&p, "slow", q).await
}

pub async fn apm_errors(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<BTreeMap<String, String>>,
) -> ApiResult<Json<Value>> {
    obs(&p, "errors", q).await
}

pub async fn logs(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<BTreeMap<String, String>>,
) -> ApiResult<Json<Value>> {
    obs(&p, "logs", q).await
}

pub async fn node_metrics(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<BTreeMap<String, String>>,
) -> ApiResult<Json<Value>> {
    obs(&p, "node", q).await
}
