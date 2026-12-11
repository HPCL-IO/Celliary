use crate::names::*;
use crate::rotate::{self, Kind};
use crate::store::{self, remote_read, remote_write};
use celliary_cell::Placement;
use celliary_core::*;
use celliary_duty::{AppSlot, NodeHandle, SecretStore};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SOURCE_ADMIN: &str = "admin";
pub const SOURCE_GENERATED: &str = "generated";

#[derive(Clone, PartialEq, Eq)]
pub struct Value {
    pub value: String,
    pub version: u64,
    pub source: String,
    pub rotated_ms: u64,
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Value(v{} {} {})",
            self.version, self.source, self.rotated_ms
        )
    }
}

impl Value {
    pub fn to_map(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("value".to_string(), self.value.clone()),
            ("version".to_string(), self.version.to_string()),
            ("source".to_string(), self.source.clone()),
            ("rotated_ms".to_string(), self.rotated_ms.to_string()),
        ])
    }

    pub fn from_map(m: &BTreeMap<String, String>) -> Option<Self> {
        Some(Self {
            value: m.get("value")?.clone(),
            version: m.get("version").and_then(|v| v.parse().ok()).unwrap_or(0),
            source: m.get("source").cloned().unwrap_or_default(),
            rotated_ms: m
                .get("rotated_ms")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        })
    }

    pub fn identity(&self) -> String {
        format!("{}:{}:{}", self.source, self.version, self.rotated_ms)
    }
}

pub fn container_lines(state: &CombState, slot: &AppSlot) -> Vec<String> {
    let Some(manifest) = manifest_for_version(state, &slot.level, &slot.app, &slot.version) else {
        return Vec::new();
    };
    component_secrets(&manifest, &slot.component)
        .into_iter()
        .map(|name| {
            format!(
                "Secret={},type=env,target={}",
                podman_secret(&slot.level, &slot.app, &name),
                env_name(&name)
            )
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SecretRef {
    pub level: LevelId,
    pub app: Option<AppId>,
    pub name: String,
}

impl SecretRef {
    pub fn path(&self) -> String {
        app_path(&self.level, self.app.as_ref(), &self.name)
    }

    pub fn key(&self) -> String {
        secret_key(&self.level, self.app.as_ref(), &self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wanted {
    pub secret: SecretRef,
    pub admin_version: Option<u64>,
    pub targets: BTreeSet<CellId>,
    pub cells_of_app: BTreeSet<CellId>,
}

pub fn wanted(state: &CombState, placement: &Placement) -> Vec<Wanted> {
    let mut out: BTreeMap<SecretRef, Wanted> = BTreeMap::new();
    for info in state.secrets.values() {
        let r = SecretRef {
            level: info.level.clone(),
            app: info.app.clone(),
            name: info.name.clone(),
        };
        let targets = secret_targets(state, placement, &r.level, r.app.as_ref(), &r.name);
        let cells_of_app = match &r.app {
            Some(a) => app_cells_with_guardians(state, placement, &r.level, a),
            None => targets.clone(),
        };
        out.insert(
            r.clone(),
            Wanted {
                secret: r,
                admin_version: Some(info.version),
                targets,
                cells_of_app,
            },
        );
    }
    for (level, apps) in &state.apps {
        for app in apps.keys() {
            let Some(m) = manifest_of(state, level, app) else {
                continue;
            };
            for name in m.secrets.keys() {
                let r = SecretRef {
                    level: level.clone(),
                    app: Some(app.clone()),
                    name: name.clone(),
                };
                if out.contains_key(&r)
                    || state.secrets.contains_key(&secret_key(level, None, name))
                {
                    continue;
                }
                let targets = secret_targets(state, placement, level, Some(app), name);
                out.insert(
                    r.clone(),
                    Wanted {
                        secret: r,
                        admin_version: None,
                        cells_of_app: app_cells_with_guardians(state, placement, level, app),
                        targets,
                    },
                );
            }
        }
    }
    out.into_values().collect()
}

pub fn rotation_due(state: &CombState, w: &Wanted) -> u64 {
    rotate::latest(state, Kind::Passwords, |scope| {
        rotate::scope_covers(state, scope, Some(&w.secret.level), &w.cells_of_app)
    })
    .unwrap_or(0)
}

pub fn acceptable(w: &Wanted, v: &Value, due_ms: u64) -> bool {
    match w.admin_version {
        Some(version) => v.source == SOURCE_ADMIN && v.version == version,
        None => v.source == SOURCE_GENERATED && v.rotated_ms >= due_ms,
    }
}

pub fn matches_kind(w: &Wanted, v: &Value) -> bool {
    match w.admin_version {
        Some(version) => v.source == SOURCE_ADMIN && v.version == version,
        None => v.source == SOURCE_GENERATED,
    }
}

pub async fn write_to_cell(
    node: &dyn NodeHandle,
    state: &CombState,
    cell: &CellId,
    path: &str,
    data: &BTreeMap<String, String>,
) -> Result<u64, String> {
    if cell == &node.cell() && voters(state, cell).iter().any(|v| v.id == node.server()) {
        let store = node.secrets().ok_or("this server has no secret store")?;
        return store.write(path, data).await;
    }
    let mut last = format!("cell {cell} has no voters");
    for v in voters(state, cell) {
        match remote_write(node, &v, path, data).await {
            Ok(version) => return Ok(version),
            Err(e) => last = format!("{}: {e}", v.id),
        }
    }
    Err(last)
}

pub async fn read_from_cell(
    node: &dyn NodeHandle,
    state: &CombState,
    cell: &CellId,
    path: &str,
) -> Result<Option<BTreeMap<String, String>>, String> {
    if cell == &node.cell() {
        let store = node.secrets().ok_or("this server has no secret store")?;
        return store.read(path).await;
    }
    let mut last = format!("cell {cell} has no voters");
    for v in voters(state, cell) {
        match remote_read(node, &v, path).await {
            Ok(found) => return Ok(found),
            Err(e) => last = format!("{}: {e}", v.id),
        }
    }
    Err(last)
}

pub async fn delete_in_cell(
    node: &dyn NodeHandle,
    state: &CombState,
    cell: &CellId,
    path: &str,
) -> Result<(), String> {
    if cell == &node.cell() {
        let store = node.secrets().ok_or("this server has no secret store")?;
        return store.delete(path).await;
    }
    let mut last = format!("cell {cell} has no voters");
    for v in voters(state, cell) {
        match store::remote_store(
            node,
            &v,
            store::StoreRequest::Delete {
                path: path.to_string(),
            },
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(e) => last = format!("{}: {e}", v.id),
        }
    }
    Err(last)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spread {
    pub written: Vec<CellId>,
    pub failed: BTreeMap<CellId, String>,
}

pub async fn spread(
    node: &dyn NodeHandle,
    state: &CombState,
    cells: &BTreeSet<CellId>,
    unreachable: &[(CellId, Option<u64>)],
    path: &str,
    data: &BTreeMap<String, String>,
) -> Spread {
    let mut out = Spread::default();
    for cell in cells {
        if unreachable.iter().any(|(u, _)| u == cell) {
            out.failed.insert(cell.clone(), "unreachable".into());
            continue;
        }
        match write_to_cell(node, state, cell, path, data).await {
            Ok(_) => out.written.push(cell.clone()),
            Err(e) => {
                out.failed.insert(cell.clone(), e);
            }
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetResult {
    pub version: u64,
    pub cells: Spread,
}

pub async fn set_value(
    node: &dyn NodeHandle,
    state: &CombState,
    unreachable: &[(CellId, Option<u64>)],
    secret: &SecretRef,
    value: String,
    now_ms: u64,
) -> Result<SetResult, String> {
    if !valid_secret_name(&secret.name) {
        return Err(format!("{:?} is not a valid secret name", secret.name));
    }
    if !state.levels.contains_key(&secret.level) {
        return Err(format!("level {} does not exist", secret.level));
    }
    if value.is_empty() || value.len() > 64 * 1024 {
        return Err("the value must have 1 to 65536 bytes".into());
    }
    let placement = placement_of(state);
    let targets = secret_targets(
        state,
        &placement,
        &secret.level,
        secret.app.as_ref(),
        &secret.name,
    );
    if targets.is_empty() {
        return Err(format!(
            "{} lives in no cell yet; deploy the application first",
            secret
                .app
                .as_ref()
                .map(AppId::as_str)
                .unwrap_or("the level")
        ));
    }
    let local_version = match node.secrets() {
        Some(s) => s
            .read(&secret.path())
            .await
            .ok()
            .flatten()
            .and_then(|m| Value::from_map(&m))
            .map(|v| v.version)
            .unwrap_or(0),
        None => 0,
    };
    let journal_version = state
        .secrets
        .get(&secret.key())
        .map(|s| s.version)
        .unwrap_or(0);
    let version = journal_version.max(local_version) + 1;
    let data = Value {
        value,
        version,
        source: SOURCE_ADMIN.into(),
        rotated_ms: now_ms,
    }
    .to_map();
    let cells = spread(node, state, &targets, unreachable, &secret.path(), &data).await;
    if cells.written.is_empty() {
        return Err(format!(
            "no cell took the value: {}",
            cells
                .failed
                .iter()
                .map(|(c, e)| format!("{c}: {e}"))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    Ok(SetResult { version, cells })
}

pub async fn delete_value(
    node: &dyn NodeHandle,
    state: &CombState,
    unreachable: &[(CellId, Option<u64>)],
    secret: &SecretRef,
) -> Spread {
    let mut out = Spread::default();
    for cell in state.cells.keys() {
        if unreachable.iter().any(|(u, _)| u == cell) {
            out.failed.insert(cell.clone(), "unreachable".into());
            continue;
        }
        match delete_in_cell(node, state, cell, &secret.path()).await {
            Ok(()) => out.written.push(cell.clone()),
            Err(e) => {
                out.failed.insert(cell.clone(), e);
            }
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HealReport {
    pub generated: Vec<String>,
    pub copied: Vec<String>,
    pub waiting: Vec<String>,
    pub errors: Vec<String>,
}

pub async fn heal(
    node: &dyn NodeHandle,
    state: &CombState,
    placement: &Placement,
    unreachable: &[(CellId, Option<u64>)],
    now_ms: u64,
    full: bool,
) -> HealReport {
    let mut report = HealReport::default();
    let me = node.cell();
    let Some(store) = node.secrets() else {
        report.errors.push("no secret store".into());
        return report;
    };
    for w in wanted(state, placement) {
        if !w.targets.contains(&me) {
            continue;
        }
        let path = w.secret.path();
        let due = rotation_due(state, &w);
        let local = match store.read(&path).await {
            Ok(v) => v.and_then(|m| Value::from_map(&m)),
            Err(e) => {
                report.errors.push(format!("{path}: {e}"));
                continue;
            }
        };
        let ok = local.as_ref().is_some_and(|v| acceptable(&w, v, due));
        if ok && !full {
            continue;
        }
        let mut best: Option<Value> = local.clone().filter(|v| matches_kind(&w, v));
        for cell in w.targets.iter().filter(|c| **c != me) {
            if unreachable.iter().any(|(u, _)| u == cell) {
                continue;
            }
            match read_from_cell(node, state, cell, &path).await {
                Ok(Some(m)) => {
                    if let Some(v) = Value::from_map(&m).filter(|v| matches_kind(&w, v))
                        && best.as_ref().is_none_or(|b| v.rotated_ms > b.rotated_ms)
                    {
                        best = Some(v);
                    }
                }
                Ok(None) => {}
                Err(e) => report.errors.push(format!("{path} in {cell}: {e}")),
            }
        }
        let best_ok = best.as_ref().is_some_and(|v| acceptable(&w, v, due));
        if best_ok {
            let v = best.expect("checked");
            if local.as_ref() != Some(&v) {
                match store.write(&path, &v.to_map()).await {
                    Ok(_) => report.copied.push(path.clone()),
                    Err(e) => report.errors.push(format!("{path}: {e}")),
                }
            }
            continue;
        }
        if w.admin_version.is_some() {
            report.waiting.push(path.clone());
            continue;
        }
        let generator = first_reachable(w.targets.iter().cloned(), unreachable);
        if generator.as_ref() != Some(&me) {
            report.waiting.push(path.clone());
            continue;
        }
        let version = best
            .as_ref()
            .map(|v| v.version)
            .max(local.as_ref().map(|v| v.version))
            .unwrap_or(0)
            + 1;
        let fresh = Value {
            value: random_secret(),
            version,
            source: SOURCE_GENERATED.into(),
            rotated_ms: now_ms.max(due + 1),
        };
        match store.write(&path, &fresh.to_map()).await {
            Ok(_) => {
                report.generated.push(path.clone());
                let others: BTreeSet<CellId> =
                    w.targets.iter().filter(|c| **c != me).cloned().collect();
                let s = spread(node, state, &others, unreachable, &path, &fresh.to_map()).await;
                for (c, e) in s.failed {
                    report.errors.push(format!("{path} to {c}: {e}"));
                }
            }
            Err(e) => report.errors.push(format!("{path}: {e}")),
        }
    }
    report
}

pub fn placed_secrets(
    state: &CombState,
    placement: &Placement,
    server: &ServerId,
) -> BTreeMap<String, (SecretRef, SecretRef)> {
    let mut out = BTreeMap::new();
    for a in placement.on_server(server) {
        let Some(m) = manifest_of(state, &a.level, &a.app) else {
            continue;
        };
        for name in component_secrets(&m, &a.component) {
            out.insert(
                podman_secret(&a.level, &a.app, &name),
                (
                    SecretRef {
                        level: a.level.clone(),
                        app: Some(a.app.clone()),
                        name: name.clone(),
                    },
                    SecretRef {
                        level: a.level.clone(),
                        app: None,
                        name,
                    },
                ),
            );
        }
    }
    out
}

pub async fn resolve(
    store: &dyn SecretStore,
    state: &CombState,
    app: &SecretRef,
    level: &SecretRef,
) -> Result<Option<Value>, String> {
    let level_set = state.secrets.contains_key(&level.key());
    let app_set = state.secrets.contains_key(&app.key());
    let order: [&SecretRef; 2] = if level_set && !app_set {
        [level, app]
    } else {
        [app, level]
    };
    for r in order {
        if let Some(v) = store
            .read(&r.path())
            .await?
            .and_then(|m| Value::from_map(&m))
        {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;

    pub fn shop(cells: &str, extra: &str) -> String {
        format!(
            "[app]\nname = \"shop\"\ncells = [{cells}]\n\n[component.web]\nimage = \"r.example/shop@sha256:01\"\nports = {{ http = 8080 }}\npublic = {{ domain = \"shop.example.org\", port = \"http\" }}\n\n[component.worker]\nimage = \"r.example/w@sha256:01\"\nsecrets = [\"smtp\"]\n\n[secret.smtp]\n\n[secret.session]\nshared = true\n{extra}"
        )
    }

    pub fn comb() -> (Fixture, Vec<ServerId>, Vec<ServerId>) {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.0, -3.0);
        let fra = f.standard_cell("frankfurt", "eu", "Frankfurt", 50.0, 8.0);
        let owner = Author::Admin(AdminId::new("owner").unwrap());
        f.write(
            &mad[0],
            owner.clone(),
            Action::LevelCreate {
                level: LevelId::new("prod").unwrap(),
                name: "Production".into(),
                kind: LevelKind::Production,
                priority: 10,
                servers: None,
                domain_prefix: None,
                resource_share: 100,
            },
        );
        f.write(
            &mad[0],
            owner,
            Action::AppDeploy {
                level: LevelId::new("prod").unwrap(),
                app: AppId::new("shop").unwrap(),
                manifest: shop("\"madrid\"", ""),
                version: "1".into(),
            },
        );
        (f, mad, fra)
    }

    #[test]
    fn containers_get_their_declared_secrets_as_podman_secrets() {
        let (f, _, _) = comb();
        let state = f.state();
        let slot = |component: &str| AppSlot {
            level: LevelId::new("prod").unwrap(),
            app: AppId::new("shop").unwrap(),
            component: component.into(),
            version: "1".into(),
        };
        assert_eq!(
            container_lines(&state, &slot("web")),
            [
                "Secret=celliary-prod-shop-session,type=env,target=SESSION",
                "Secret=celliary-prod-shop-smtp,type=env,target=SMTP"
            ]
        );
        assert_eq!(
            container_lines(&state, &slot("worker")),
            ["Secret=celliary-prod-shop-smtp,type=env,target=SMTP"]
        );
        assert!(
            container_lines(
                &state,
                &AppSlot {
                    app: AppId::new("none").unwrap(),
                    ..slot("web")
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn wanted_secrets_cover_declared_and_admin_set_ones() {
        let (mut f, mad, _) = comb();
        let placement = placement_of(&f.state());
        let w = wanted(&f.state(), &placement);
        assert_eq!(w.len(), 2);
        let session = w.iter().find(|w| w.secret.name == "session").unwrap();
        assert_eq!(session.targets.len(), 2);
        let smtp = w.iter().find(|w| w.secret.name == "smtp").unwrap();
        assert_eq!(
            smtp.targets.iter().map(CellId::as_str).collect::<Vec<_>>(),
            ["madrid"]
        );
        assert_eq!(smtp.admin_version, None);
        f.write(
            &mad[0],
            Author::Admin(AdminId::new("owner").unwrap()),
            Action::SecretSet {
                level: LevelId::new("prod").unwrap(),
                app: None,
                name: "smtp".into(),
                version: 2,
            },
        );
        let w = wanted(&f.state(), &placement);
        assert_eq!(w.len(), 2);
        let level = w.iter().find(|w| w.secret.app.is_none()).unwrap();
        assert_eq!(level.admin_version, Some(2));
        assert_eq!(level.targets.len(), 2);
    }

    #[test]
    fn values_keep_their_metadata_but_hide_the_value_in_debug() {
        let v = Value {
            value: "hunter2".into(),
            version: 3,
            source: SOURCE_ADMIN.into(),
            rotated_ms: 9,
        };
        assert_eq!(Value::from_map(&v.to_map()), Some(v.clone()));
        assert!(!format!("{v:?}").contains("hunter2"));
        let w = Wanted {
            secret: SecretRef {
                level: LevelId::new("prod").unwrap(),
                app: None,
                name: "x".into(),
            },
            admin_version: Some(3),
            targets: BTreeSet::new(),
            cells_of_app: BTreeSet::new(),
        };
        assert!(acceptable(&w, &v, 100));
        let generated = Value {
            source: SOURCE_GENERATED.into(),
            ..v
        };
        assert!(!acceptable(&w, &generated, 0));
        let w2 = Wanted {
            admin_version: None,
            ..w
        };
        assert!(acceptable(&w2, &generated, 9));
        assert!(!acceptable(&w2, &generated, 10));
    }
}
