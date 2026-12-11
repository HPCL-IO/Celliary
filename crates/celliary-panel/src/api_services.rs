use crate::api::duty;
use crate::auth::Authed;
use crate::ctx::Panel;
use crate::error::{ApiError, ApiResult};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode};
use axum::routing::{MethodRouter, get, post};
use celliary_core::action::Action;
use celliary_core::rbac::in_scope;
use celliary_core::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const DUTY: &str = "services";

pub fn routes() -> Vec<(Method, &'static str, MethodRouter<Panel>)> {
    vec![
        (Method::GET, "/api/v1/services", get(overview)),
        (Method::GET, "/api/v1/services/backups", get(backups)),
        (
            Method::GET,
            "/api/v1/services/apps/{level}/{app}/connection",
            get(connection),
        ),
        (
            Method::POST,
            "/api/v1/services/backups/run",
            post(run_backup),
        ),
        (
            Method::POST,
            "/api/v1/services/restore-checks/run",
            post(run_restore_check),
        ),
    ]
}

#[derive(Deserialize, Default)]
pub struct CellQuery {
    pub cell: Option<CellId>,
}

#[derive(Serialize)]
pub struct ServerServices {
    pub server: ServerId,
    pub cell: CellId,
    pub at_ms: u64,
    pub services: Vec<ServiceReport>,
}

pub async fn overview(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<CellQuery>,
) -> ApiResult<Json<Value>> {
    if let Some(c) = &q.cell
        && !p.journal.state().cells.contains_key(c)
    {
        return Err(ApiError::not_found(format!("no cell {c}")));
    }
    let (by_cell, missing) = crate::views::reports_by_cell(&p, q.cell.as_ref()).await;
    let servers: Vec<ServerServices> = by_cell
        .into_values()
        .flatten()
        .map(|r| ServerServices {
            server: r.server,
            cell: r.cell,
            at_ms: r.at_ms,
            services: r.services,
        })
        .collect();
    let plan = match duty(&p, DUTY, "overview", json!({ "cell": q.cell })).await {
        Ok(v) => v,
        Err(e) if e.status == StatusCode::SERVICE_UNAVAILABLE => Value::Null,
        Err(e) => return Err(e),
    };
    Ok(Json(
        json!({ "servers": servers, "plan": plan, "unreachable": missing }),
    ))
}

#[derive(Serialize)]
pub struct BackupView {
    pub cell: CellId,
    pub service: String,
    pub repo: String,
    pub last: Option<BackupRecord>,
    pub last_ok: Option<BackupRecord>,
    pub restore_check: Option<RestoreRecord>,
}

pub fn backup_views(state: &CombState, cell: Option<&CellId>) -> Vec<BackupView> {
    let mut keys: BTreeMap<String, (CellId, String, String)> = BTreeMap::new();
    for r in state.backups.values().chain(state.backups_ok.values()) {
        keys.insert(
            backup_key(&r.cell, &r.service, &r.repo),
            (r.cell.clone(), r.service.clone(), r.repo.clone()),
        );
    }
    for r in state.restores.values() {
        keys.insert(
            backup_key(&r.cell, &r.service, &r.repo),
            (r.cell.clone(), r.service.clone(), r.repo.clone()),
        );
    }
    keys.into_iter()
        .filter(|(_, (c, _, _))| cell.is_none_or(|x| x == c))
        .map(|(k, (c, service, repo))| BackupView {
            cell: c,
            service,
            repo,
            last: state.backups.get(&k).cloned(),
            last_ok: state.backups_ok.get(&k).cloned(),
            restore_check: state.restores.get(&k).cloned(),
        })
        .collect()
}

pub async fn backups(
    State(p): State<Panel>,
    _a: Authed,
    Query(q): Query<CellQuery>,
) -> ApiResult<Json<Vec<BackupView>>> {
    let state = p.journal.state();
    if let Some(c) = &q.cell
        && !state.cells.contains_key(c)
    {
        return Err(ApiError::not_found(format!("no cell {c}")));
    }
    Ok(Json(backup_views(&state, q.cell.as_ref())))
}

pub async fn connection(
    State(p): State<Panel>,
    _a: Authed,
    Path((level, app)): Path<(String, String)>,
    Query(q): Query<CellQuery>,
) -> ApiResult<Json<Value>> {
    let level = LevelId::new(&level).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let app = AppId::new(&app).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let state = p.journal.state();
    if !state.apps.get(&level).is_some_and(|a| a.contains_key(&app)) {
        return Err(ApiError::not_found(format!(
            "{level}/{app} is not deployed"
        )));
    }
    duty(
        &p,
        DUTY,
        "connection",
        json!({ "level": level, "app": app, "cell": q.cell }),
    )
    .await
    .map(Json)
}

#[derive(Deserialize, Serialize)]
pub struct RunBody {
    pub cell: CellId,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub kind: Option<BackupKind>,
}

fn may_run(admin: &AdminInfo, state: &CombState, cell: &CellId) -> ApiResult<()> {
    if admin.revoked.is_some() || admin.role == AdminRole::Viewer {
        return Err(ApiError::forbidden(
            "running backups and restore checks needs the operator or admin role",
        ));
    }
    if !state.cells.contains_key(cell) {
        return Err(ApiError::not_found(format!("no cell {cell}")));
    }
    let probe = Action::BackupDone {
        cell: cell.clone(),
        service: String::new(),
        repo: String::new(),
        kind: BackupKind::Full,
        ok: true,
        size_bytes: 0,
        duration_ms: 0,
        detail: String::new(),
    };
    if !in_scope(&admin.scope, &probe, state) {
        return Err(ApiError::forbidden(format!(
            "cell {cell} is outside your scope"
        )));
    }
    Ok(())
}

async fn run(p: &Panel, admin: &AdminInfo, what: &str, body: RunBody) -> ApiResult<Value> {
    may_run(admin, &p.journal.state(), &body.cell)?;
    if what != "backup" && body.kind.is_some() {
        return Err(ApiError::bad_request("kind applies to backups only"));
    }
    duty(
        p,
        DUTY,
        "run",
        json!({
            "cell": body.cell,
            "what": what,
            "scope": body.scope,
            "repo": body.repo,
            "kind": body.kind,
        }),
    )
    .await
}

pub async fn run_backup(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(body): Json<RunBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    run(&p, &admin, "backup", body)
        .await
        .map(|v| (StatusCode::ACCEPTED, Json(v)))
}

pub async fn run_restore_check(
    State(p): State<Panel>,
    Authed(admin, _): Authed,
    Json(body): Json<RunBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    run(&p, &admin, "restore-check", body)
        .await
        .map(|v| (StatusCode::ACCEPTED, Json(v)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;
    use std::collections::BTreeSet;

    fn admin(role: AdminRole, scope: Scope) -> AdminInfo {
        AdminInfo {
            id: AdminId::new("someone").unwrap(),
            name: "Someone".into(),
            role,
            scope,
            public_key: None,
            adapters: BTreeSet::new(),
            granted: Hlc::new(0, 0),
            revoked: None,
            password_phc: None,
            totp_sealed: None,
            credentials_at: None,
            passkeys: BTreeMap::new(),
        }
    }

    fn comb() -> Fixture {
        let mut f = Fixture::new("acme");
        f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        f.standard_cell("boston", "us", "Boston", 42.3, -71.0);
        f
    }

    #[test]
    fn running_backups_needs_an_operator_with_the_cell_in_scope() {
        let state = comb().state();
        let madrid = CellId::new("madrid").unwrap();
        let eu = Scope::Zone(ZoneId::new("eu").unwrap());
        let us = Scope::Zone(ZoneId::new("us").unwrap());
        assert!(may_run(&admin(AdminRole::Operator, eu.clone()), &state, &madrid).is_ok());
        assert!(may_run(&admin(AdminRole::Admin, Scope::Comb), &state, &madrid).is_ok());
        let e = may_run(&admin(AdminRole::Viewer, Scope::Comb), &state, &madrid).unwrap_err();
        assert_eq!(e.status, StatusCode::FORBIDDEN);
        let e = may_run(&admin(AdminRole::Admin, us), &state, &madrid).unwrap_err();
        assert_eq!(e.status, StatusCode::FORBIDDEN);
        let e = may_run(
            &admin(AdminRole::Admin, eu),
            &state,
            &CellId::new("nowhere").unwrap(),
        )
        .unwrap_err();
        assert_eq!(e.status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn backup_views_join_the_last_backup_the_last_good_one_and_the_restore_check() {
        let mut f = comb();
        let server = f
            .keys
            .keys()
            .find(|s| s.as_str().starts_with("madrid"))
            .unwrap()
            .clone();
        let madrid = CellId::new("madrid").unwrap();
        let ctl = Author::Controller(madrid.clone());
        let done = |ok: bool, kind: BackupKind| Action::BackupDone {
            cell: madrid.clone(),
            service: "postgresql/prod".into(),
            repo: "boston".into(),
            kind,
            ok,
            size_bytes: 10,
            duration_ms: 5,
            detail: String::new(),
        };
        f.write(&server, ctl.clone(), done(true, BackupKind::Full));
        f.write(&server, ctl.clone(), done(false, BackupKind::Incr));
        f.write(
            &server,
            ctl,
            Action::RestoreChecked {
                cell: madrid.clone(),
                service: "postgresql/prod".into(),
                repo: "boston".into(),
                ok: true,
                duration_ms: 9,
                detail: "restored".into(),
            },
        );
        let state = f.state();
        let views = backup_views(&state, None);
        assert_eq!(views.len(), 1);
        let v = &views[0];
        assert_eq!(v.last.as_ref().map(|r| r.ok), Some(false));
        assert_eq!(v.last_ok.as_ref().map(|r| r.kind), Some(BackupKind::Full));
        assert!(v.restore_check.as_ref().is_some_and(|r| r.ok));
        assert!(backup_views(&state, Some(&CellId::new("boston").unwrap())).is_empty());
    }
}
