use crate::node::Node;
use crate::wire::{Call, Envelope, NodeError};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get, post};
use celliary_core::ServerId;
use serde_json::json;
use std::sync::Arc;

pub const SPEC: &str = include_str!("../openapi/agent.json");

fn error(e: NodeError) -> Response {
    let status = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        status,
        axum::Json(json!({ "error": e.code(), "message": e.to_string() })),
    )
        .into_response()
}

fn envelope(call: Call, headers: &HeaderMap, body: Bytes) -> Result<Envelope, NodeError> {
    let h = |k: &str| {
        headers
            .get(k)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| NodeError::Forbidden(format!("missing header {k}")))
    };
    let from: ServerId = h("x-celliary-from")?
        .parse()
        .map_err(|_| NodeError::Forbidden("bad x-celliary-from".into()))?;
    let at_ms = h("x-celliary-at")?
        .parse()
        .map_err(|_| NodeError::Forbidden("bad x-celliary-at".into()))?;
    Ok(Envelope {
        call,
        from,
        at_ms,
        body: body.to_vec(),
        sig: h("x-celliary-sig")?.to_string(),
    })
}

async fn serve(node: Arc<Node>, call: Call, headers: HeaderMap, body: Bytes) -> Response {
    match envelope(call, &headers, body) {
        Ok(env) => match node.handle(env).await {
            Ok(bytes) => ([(header::CONTENT_TYPE, "application/json")], bytes).into_response(),
            Err(e) => error(e),
        },
        Err(e) => error(e),
    }
}

fn call_route(call: Call) -> MethodRouter<Arc<Node>> {
    post(
        move |State(node): State<Arc<Node>>, headers: HeaderMap, body: Bytes| {
            serve(node, call, headers, body)
        },
    )
}

async fn health(State(node): State<Arc<Node>>) -> Response {
    axum::Json(json!({
        "ok": true,
        "server": node.server,
        "cell": node.cell,
        "entries": node.journal.len(),
        "clock": node.clock_report(),
        "controller": node.is_controller(),
        "version": env!("CARGO_PKG_VERSION"),
    }))
    .into_response()
}

async fn openapi() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], SPEC).into_response()
}

pub fn routes() -> Vec<(Method, &'static str, MethodRouter<Arc<Node>>)> {
    let mut out: Vec<(Method, &'static str, MethodRouter<Arc<Node>>)> = vec![
        (Method::GET, "/agent/v1/health", get(health)),
        (Method::GET, "/agent/v1/openapi.json", get(openapi)),
    ];
    for call in Call::ALL {
        out.push((Method::POST, call.path(), call_route(call)));
    }
    out
}

pub fn router(node: Arc<Node>) -> Router {
    let mut r: Router<Arc<Node>> = Router::new();
    for (_, path, handler) in routes() {
        r = r.route(path, handler);
    }
    r.with_state(node)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_agent_route_is_documented_and_every_documented_route_exists() {
        let routes: Vec<_> = routes().into_iter().map(|(m, p, _)| (m, p)).collect();
        assert_eq!(
            celliary_panel::openapi::operations(&routes),
            celliary_panel::openapi::spec_operations(SPEC)
        );
    }
}
