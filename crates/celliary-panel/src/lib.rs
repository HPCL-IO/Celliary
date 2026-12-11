pub mod api;
pub mod api_access;
pub mod api_net;
pub mod api_ops;
pub mod api_sdk;
pub mod api_secrets;
pub mod api_services;
pub mod auth;
pub mod consequences;
pub mod ctx;
pub mod error;
pub mod openapi;
pub mod views;

pub use ctx::{
    DemandFn, ManifestTools, NodeTools, NowFn, ObsError, Observability, Panel, RemoteLive, Reports,
};

use axum::Router;
use axum::http::Method;
use axum::routing::{MethodRouter, get, post};
use tower_http::services::{ServeDir, ServeFile};

pub fn routes() -> Vec<(Method, &'static str, MethodRouter<Panel>)> {
    use api::*;
    let mut out: Vec<(Method, &'static str, MethodRouter<Panel>)> = vec![
        (Method::GET, "/api/v1/health", get(health)),
        (Method::GET, "/api/v1/openapi.json", get(openapi)),
        (Method::POST, "/api/v1/login", post(login)),
        (
            Method::POST,
            "/api/v1/login/challenge",
            post(login_challenge),
        ),
        (Method::POST, "/api/v1/login/key", post(login_key)),
        (Method::POST, "/api/v1/logout", post(logout)),
        (Method::GET, "/api/v1/me", get(me)),
        (Method::GET, "/api/v1/overview", get(overview)),
        (Method::GET, "/api/v1/state", get(state)),
        (Method::GET, "/api/v1/cells/{cell}", get(cell)),
        (Method::GET, "/api/v1/servers/{server}", get(server)),
        (Method::GET, "/api/v1/journal", get(journal)),
        (Method::GET, "/api/v1/conflicts", get(conflicts)),
        (Method::POST, "/api/v1/actions/preview", post(preview)),
        (Method::POST, "/api/v1/actions", post(act)),
        (Method::GET, "/api/v1/events", get(events)),
        (Method::GET, "/api/v1/latency", get(latency)),
        (Method::GET, "/api/v1/costs", get(costs)),
        (Method::GET, "/api/v1/placement", get(placement)),
        (
            Method::POST,
            "/api/v1/manifests/validate",
            post(validate_manifest),
        ),
        (Method::GET, "/api/v1/apm/services", get(apm_services)),
        (Method::GET, "/api/v1/apm/map", get(apm_map)),
        (Method::GET, "/api/v1/apm/traces/{trace}", get(apm_trace)),
        (Method::GET, "/api/v1/apm/slow", get(apm_slow)),
        (Method::GET, "/api/v1/apm/errors", get(apm_errors)),
        (Method::GET, "/api/v1/logs", get(logs)),
        (Method::GET, "/api/v1/metrics/node", get(node_metrics)),
    ];
    out.extend(crate::api_net::routes());
    out.extend(crate::api_secrets::routes());
    out.extend(crate::api_services::routes());
    out.extend(crate::api_ops::routes());
    out.extend(crate::api_sdk::routes());
    out.extend(crate::api_access::routes());
    out
}

pub fn router(panel: Panel) -> Router {
    let ui = panel.ui_dir.clone();
    let mut r: Router<Panel> = Router::new();
    for (_, path, handler) in routes() {
        r = r.route(path, handler);
    }
    let r = match ui {
        Some(dir) => {
            let index = dir.join("index.html");
            r.fallback_service(
                ServeDir::new(dir)
                    .precompressed_gzip()
                    .fallback(ServeFile::new(index)),
            )
        }
        None => r,
    };
    r.with_state(panel)
}
