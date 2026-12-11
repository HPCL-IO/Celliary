use crate::core::{Core, SdkError};
use crate::handoff::ItemType;
use crate::ids::{AppRef, Recipient, UnitRef};
use crate::token;
use axum::Json;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get, post};
use celliary_core::{CellId, ServerId};
use celliary_duty::NodeHandle;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub const SPEC: &str = include_str!("../openapi/app.json");

pub struct ApiState {
    pub core: Arc<Core>,
    pub node: Arc<dyn NodeHandle>,
}

type S = Arc<ApiState>;

pub struct ApiError(pub SdkError);

impl From<SdkError> for ApiError {
    fn from(e: SdkError) -> Self {
        ApiError(e)
    }
}

fn status_of(e: &SdkError) -> (StatusCode, &'static str) {
    match e {
        SdkError::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
        SdkError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
        SdkError::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
        SdkError::Unauthorized(_) => (StatusCode::UNAUTHORIZED, "unauthorized"),
        SdkError::Moved { .. } => (StatusCode::CONFLICT, "moved"),
        SdkError::Fenced { .. } => (StatusCode::LOCKED, "fenced"),
        SdkError::Behind { .. } => (StatusCode::SERVICE_UNAVAILABLE, "behind"),
        SdkError::Taken { .. } => (StatusCode::CONFLICT, "taken"),
        SdkError::Exists { .. } => (StatusCode::CONFLICT, "exists"),
        SdkError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
        SdkError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        SdkError::TooLarge { .. } => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
        SdkError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = status_of(&self.0);
        let mut body = json!({ "error": code, "message": self.0.to_string() });
        let extra = match &self.0 {
            SdkError::Moved { home } | SdkError::Exists { home } => Some(json!({ "home": home })),
            SdkError::Fenced { epoch, relocation } => {
                Some(json!({ "epoch": epoch, "relocation": relocation, "retry_ms": 1000 }))
            }
            SdkError::Behind { known } => Some(json!({ "known": known, "retry_ms": 1000 })),
            SdkError::Taken { holder } => Some(json!({ "holder": holder })),
            SdkError::TooLarge { limit } => Some(json!({ "limit": limit })),
            _ => None,
        };
        if let (Some(extra), Some(obj)) = (extra, body.as_object_mut()) {
            obj.insert("details".into(), extra);
        }
        (status, Json(body)).into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;

pub struct AppAuth {
    pub app: AppRef,
    pub issuer: ServerId,
}

impl FromRequestParts<S> for AppAuth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, s: &S) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let Some(tok) = header.strip_prefix("Bearer ") else {
            return Err(ApiError(SdkError::Unauthorized(
                "send the application token as Authorization: Bearer <token>".into(),
            )));
        };
        let state = s.node.state();
        let (app, issuer) = token::verify(&state, tok)
            .map_err(|e| ApiError(SdkError::Unauthorized(e.to_string())))?;
        Ok(AppAuth { app, issuer })
    }
}

fn unit_of(kind: String, unit: String) -> ApiResult<UnitRef> {
    UnitRef::new(kind, unit).map_err(|e| ApiError(SdkError::BadRequest(e.to_string())))
}

pub fn routes() -> Vec<(Method, &'static str, MethodRouter<S>)> {
    vec![
        (Method::GET, "/app/v1/openapi.json", get(openapi)),
        (Method::GET, "/app/v1/whoami", get(whoami)),
        (Method::GET, "/app/v1/units", get(list_units)),
        (Method::GET, "/app/v1/units/{kind}/{unit}", get(get_unit)),
        (
            Method::PUT,
            "/app/v1/units/{kind}/{unit}",
            axum::routing::put(create_unit),
        ),
        (
            Method::POST,
            "/app/v1/units/{kind}/{unit}/guard",
            post(guard),
        ),
        (
            Method::POST,
            "/app/v1/units/{kind}/{unit}/relocate",
            post(relocate),
        ),
        (
            Method::POST,
            "/app/v1/units/{kind}/{unit}/failover",
            post(failover),
        ),
        (Method::GET, "/app/v1/relocations/{id}", get(get_relocation)),
        (
            Method::POST,
            "/app/v1/relocations/{id}/bundle",
            post(bundle),
        ),
        (
            Method::POST,
            "/app/v1/relocations/{id}/imported",
            post(imported),
        ),
        (Method::POST, "/app/v1/relocations/{id}/abort", post(abort)),
        (Method::GET, "/app/v1/names/{space}/{name}", get(get_name)),
        (
            Method::POST,
            "/app/v1/names/{space}/{name}/claim",
            post(claim),
        ),
        (
            Method::POST,
            "/app/v1/names/{space}/{name}/release",
            post(release),
        ),
        (Method::POST, "/app/v1/handoff", post(handoff)),
        (Method::GET, "/app/v1/feed", get(feed)),
        (Method::POST, "/app/v1/feed/ack", post(ack)),
        (Method::GET, "/app/v1/cellmap", get(cellmap)),
    ]
}

pub fn router(core: Arc<Core>, node: Arc<dyn NodeHandle>) -> axum::Router {
    let mut r: axum::Router<S> = axum::Router::new();
    for (_, path, handler) in routes() {
        r = r.route(path, handler);
    }
    r.layer(axum::extract::DefaultBodyLimit::max(
        core.cfg.max_bundle_bytes.saturating_mul(4) / 3 + 64 * 1024,
    ))
    .with_state(Arc::new(ApiState { core, node }))
}

async fn openapi() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        SPEC,
    )
}

async fn whoami(State(s): State<S>, a: AppAuth) -> Json<Value> {
    Json(json!({
        "level": a.app.level,
        "app": a.app.app,
        "issuer": a.issuer,
        "server": s.node.server(),
        "cell": s.node.cell(),
    }))
}

#[derive(Deserialize)]
struct ListQuery {
    kind: Option<String>,
    cell: Option<CellId>,
    limit: Option<usize>,
}

async fn list_units(State(s): State<S>, a: AppAuth, Query(q): Query<ListQuery>) -> Json<Value> {
    let units = s.core.list_units(
        s.node.as_ref(),
        &a.app,
        q.kind.as_deref(),
        q.cell.as_ref(),
        q.limit.unwrap_or(1_000).min(10_000),
    );
    Json(json!({ "units": units }))
}

async fn get_unit(
    State(s): State<S>,
    a: AppAuth,
    Path((kind, unit)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let u = unit_of(kind, unit)?;
    Ok(Json(json!(s.core.unit_info(
        s.node.as_ref(),
        &a.app,
        &u
    )?)))
}

async fn create_unit(
    State(s): State<S>,
    a: AppAuth,
    Path((kind, unit)): Path<(String, String)>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let u = unit_of(kind, unit)?;
    let info = s.core.create_unit(s.node.as_ref(), &a.app, &u)?;
    Ok((StatusCode::CREATED, Json(json!(info))))
}

#[derive(Deserialize)]
struct GuardBody {
    epoch: u64,
}

async fn guard(
    State(s): State<S>,
    a: AppAuth,
    Path((kind, unit)): Path<(String, String)>,
    Json(b): Json<GuardBody>,
) -> ApiResult<Json<Value>> {
    let u = unit_of(kind, unit)?;
    let epoch = s.core.guard(s.node.as_ref(), &a.app, &u, b.epoch)?;
    Ok(Json(json!({ "ok": true, "epoch": epoch })))
}

#[derive(Deserialize)]
struct RelocateBody {
    to: CellId,
}

async fn relocate(
    State(s): State<S>,
    a: AppAuth,
    Path((kind, unit)): Path<(String, String)>,
    Json(b): Json<RelocateBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let u = unit_of(kind, unit)?;
    let r = s
        .core
        .relocate(s.node.as_ref(), &a.app, &u, &b.to, "app")
        .await?;
    Ok((StatusCode::ACCEPTED, Json(json!(r))))
}

async fn failover(
    State(s): State<S>,
    a: AppAuth,
    Path((kind, unit)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let u = unit_of(kind, unit)?;
    Ok(Json(json!(
        s.core.failover(s.node.as_ref(), &a.app, &u, false).await?
    )))
}

async fn get_relocation(
    State(s): State<S>,
    a: AppAuth,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let r = s.core.relocation(s.node.as_ref(), &id).await?;
    if r.app != a.app {
        return Err(ApiError(SdkError::NotFound(format!("no relocation {id}"))));
    }
    Ok(Json(json!(r)))
}

#[derive(Deserialize)]
struct BundleBody {
    bundle: String,
    digest: Option<String>,
}

async fn bundle(
    State(s): State<S>,
    a: AppAuth,
    Path(id): Path<String>,
    Json(b): Json<BundleBody>,
) -> ApiResult<Json<Value>> {
    s.core
        .upload_bundle(s.node.as_ref(), &a.app, &id, &b.bundle, b.digest)
        .await?;
    Ok(Json(json!({ "stored": true })))
}

#[derive(Deserialize)]
struct ImportedBody {
    server: ServerId,
}

async fn imported(
    State(s): State<S>,
    a: AppAuth,
    Path(id): Path<String>,
    Json(b): Json<ImportedBody>,
) -> ApiResult<Json<Value>> {
    let st = s
        .core
        .imported(s.node.as_ref(), &a.app, &id, &b.server)
        .await?;
    Ok(Json(json!({ "state": st })))
}

async fn abort(State(s): State<S>, a: AppAuth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(
        s.core.abort(s.node.as_ref(), Some(&a.app), &id).await?
    )))
}

async fn get_name(
    State(s): State<S>,
    a: AppAuth,
    Path((space, name)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(s.core.name(
        s.node.as_ref(),
        &a.app,
        &space,
        &name
    )?)))
}

#[derive(Deserialize)]
struct HolderBody {
    kind: String,
    unit: String,
}

async fn claim(
    State(s): State<S>,
    a: AppAuth,
    Path((space, name)): Path<(String, String)>,
    Json(b): Json<HolderBody>,
) -> ApiResult<Json<Value>> {
    let u = unit_of(b.kind, b.unit)?;
    Ok(Json(json!(
        s.core
            .claim(s.node.as_ref(), &a.app, &space, &name, &u)
            .await?
    )))
}

async fn release(
    State(s): State<S>,
    a: AppAuth,
    Path((space, name)): Path<(String, String)>,
    Json(b): Json<HolderBody>,
) -> ApiResult<StatusCode> {
    let u = unit_of(b.kind, b.unit)?;
    s.core
        .release(s.node.as_ref(), &a.app, &space, &name, &u)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct HandoffBody {
    to: Recipient,
    op: String,
    #[serde(default)]
    body: Value,
    #[serde(default)]
    merge: bool,
}

async fn handoff(
    State(s): State<S>,
    a: AppAuth,
    Json(b): Json<HandoffBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let kind = if b.merge {
        ItemType::Merge
    } else {
        ItemType::Handoff
    };
    let e = s
        .core
        .send(s.node.as_ref(), &a.app, &b.to, &b.op, b.body, kind)?;
    let status = if e.duplicate {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, Json(json!(e))))
}

#[derive(Deserialize)]
struct FeedQuery {
    limit: Option<usize>,
}

async fn feed(
    State(s): State<S>,
    a: AppAuth,
    Query(q): Query<FeedQuery>,
) -> ApiResult<Json<Value>> {
    let items = s
        .core
        .pull(s.node.as_ref(), &a.app, q.limit.unwrap_or(50))
        .await?;
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
struct AckItem {
    server: ServerId,
    id: u64,
}

#[derive(Deserialize)]
struct AckBody {
    items: Vec<AckItem>,
}

async fn ack(State(s): State<S>, a: AppAuth, Json(b): Json<AckBody>) -> ApiResult<Json<Value>> {
    let items: Vec<(ServerId, u64)> = b.items.into_iter().map(|i| (i.server, i.id)).collect();
    let n = s.core.ack(s.node.as_ref(), &a.app, &items).await?;
    Ok(Json(json!({ "acked": n })))
}

async fn cellmap(State(s): State<S>, _a: AppAuth) -> ApiResult<Json<Value>> {
    Ok(Json(json!(s.core.cellmap(s.node.as_ref()).await?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn spec_operations() -> BTreeSet<(String, String)> {
        let doc: Value = serde_json::from_str(SPEC).unwrap();
        let mut out = BTreeSet::new();
        for (path, item) in doc["paths"].as_object().unwrap() {
            for method in item.as_object().unwrap().keys() {
                if ["get", "post", "put", "patch", "delete"].contains(&method.as_str()) {
                    out.insert((method.clone(), path.clone()));
                }
            }
        }
        out
    }

    #[test]
    fn every_route_is_documented_and_every_documented_route_exists() {
        let routes: BTreeSet<(String, String)> = routes()
            .into_iter()
            .map(|(m, p, _)| (m.as_str().to_lowercase(), p.to_string()))
            .collect();
        assert_eq!(routes, spec_operations());
    }

    #[test]
    fn every_schema_reference_resolves() {
        fn refs(v: &Value, out: &mut BTreeSet<String>) {
            match v {
                Value::Object(m) => {
                    for (k, x) in m {
                        if k == "$ref"
                            && let Some(s) = x.as_str()
                        {
                            out.insert(s.trim_start_matches("#/components/schemas/").to_string());
                        }
                        refs(x, out);
                    }
                }
                Value::Array(a) => a.iter().for_each(|x| refs(x, out)),
                _ => {}
            }
        }
        let doc: Value = serde_json::from_str(SPEC).unwrap();
        let mut used = BTreeSet::new();
        refs(&doc, &mut used);
        let defined: BTreeSet<String> = doc["components"]["schemas"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        let missing: Vec<_> = used.difference(&defined).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn errors_carry_their_details() {
        let r = ApiError(SdkError::Moved {
            home: crate::epoch::Home {
                cell: CellId::new("madrid").unwrap(),
                epoch: 7,
            },
        })
        .into_response();
        assert_eq!(r.status(), StatusCode::CONFLICT);
        let r = ApiError(SdkError::Fenced {
            epoch: 1,
            relocation: "x".into(),
        })
        .into_response();
        assert_eq!(r.status(), StatusCode::LOCKED);
    }
}
