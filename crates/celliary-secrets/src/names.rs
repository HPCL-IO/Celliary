use celliary_cell::{Placement, demands_from_state, place, plan::app_cells};
use celliary_core::*;
use celliary_manifest::AppManifest;
use std::collections::{BTreeMap, BTreeSet};

pub const APP_PREFIX: &str = "app/";
pub const SHARED_PREFIX: &str = "shared/";
pub const CERT_PREFIX: &str = "shared/cert/";
pub const ACME_ACCOUNT: &str = "shared/acme/account";
pub const DNS_PREFIX: &str = "shared/dns/";
pub const S3_KEYS_PREFIX: &str = "shared/s3/";

pub fn s3_keys_path(name: &str) -> String {
    format!("{S3_KEYS_PREFIX}{name}")
}

pub fn s3_keys_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

pub fn app_path(level: &LevelId, app: Option<&AppId>, name: &str) -> String {
    format!("{APP_PREFIX}{}", secret_key(level, app, name))
}

pub fn cert_path(domain: &str) -> String {
    format!("{CERT_PREFIX}{}", domain.replace('*', "_"))
}

pub fn dns_token_path(provider: &str) -> String {
    format!("{DNS_PREFIX}{provider}")
}

pub fn podman_secret(level: &LevelId, app: &AppId, name: &str) -> String {
    format!("celliary-{level}-{app}-{name}")
}

pub fn env_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

pub fn valid_secret_name(name: &str) -> bool {
    celliary_core::id::valid(name)
}

pub fn parse_app_path(path: &str) -> Option<(LevelId, Option<AppId>, String)> {
    let rest = path.strip_prefix(APP_PREFIX)?;
    let mut parts = rest.splitn(3, '/');
    let level = LevelId::new(parts.next()?).ok()?;
    let app = match parts.next()? {
        "-" => None,
        a => Some(AppId::new(a).ok()?),
    };
    let name = parts.next()?.to_string();
    (!name.is_empty() && !name.contains('/')).then_some((level, app, name))
}

pub fn manifest_of(state: &CombState, level: &LevelId, app: &AppId) -> Option<AppManifest> {
    let info = state.apps.get(level)?.get(app)?;
    celliary_manifest::parse(&info.manifest).ok()
}

pub fn manifest_for_version(
    state: &CombState,
    level: &LevelId,
    app: &AppId,
    version: &str,
) -> Option<AppManifest> {
    let info = state.apps.get(level)?.get(app)?;
    let text = if info.version == version {
        &info.manifest
    } else if info.previous_version.as_deref() == Some(version) {
        info.previous_manifest.as_ref()?
    } else {
        &info.manifest
    };
    celliary_manifest::parse(text).ok()
}

pub fn component_secrets(manifest: &AppManifest, component: &str) -> Vec<String> {
    match manifest.components.get(component) {
        Some(c) if !c.secrets.is_empty() => c
            .secrets
            .iter()
            .filter(|s| manifest.secrets.contains_key(*s))
            .cloned()
            .collect(),
        Some(_) => manifest.secrets.keys().cloned().collect(),
        None => Vec::new(),
    }
}

pub fn active_cells(state: &CombState) -> Vec<CellId> {
    state.cells.keys().cloned().collect()
}

pub fn app_home_cells(
    state: &CombState,
    placement: &Placement,
    level: &LevelId,
    app: &AppId,
) -> BTreeSet<CellId> {
    let demands = demands_from_state(state);
    let mut cells: BTreeSet<CellId> = app_cells(&demands, level, app).into_iter().collect();
    for a in &placement.assignments {
        if &a.level == level && &a.app == app {
            cells.insert(a.cell.clone());
        }
    }
    let homes: Vec<CellId> = cells.iter().map(|c| state.home_of(c)).collect();
    cells.extend(homes);
    cells.retain(|c| state.cells.contains_key(c));
    cells
}

pub fn app_cells_with_guardians(
    state: &CombState,
    placement: &Placement,
    level: &LevelId,
    app: &AppId,
) -> BTreeSet<CellId> {
    let mut cells = app_home_cells(state, placement, level, app);
    let guardians: Vec<CellId> = cells
        .iter()
        .filter_map(|c| state.cells.get(c))
        .flat_map(|c| c.guardians.iter().map(|g| g.cell.clone()))
        .collect();
    cells.extend(guardians);
    cells.retain(|c| state.cells.contains_key(c));
    cells
}

pub fn secret_targets(
    state: &CombState,
    placement: &Placement,
    level: &LevelId,
    app: Option<&AppId>,
    name: &str,
) -> BTreeSet<CellId> {
    let shared = match app {
        Some(a) => manifest_of(state, level, a)
            .and_then(|m| m.secrets.get(name).map(|s| s.shared))
            .unwrap_or(false),
        None => true,
    };
    if shared {
        return active_cells(state).into_iter().collect();
    }
    match app {
        Some(a) => app_cells_with_guardians(state, placement, level, a),
        None => BTreeSet::new(),
    }
}

pub fn placement_of(state: &CombState) -> Placement {
    place(state, &demands_from_state(state))
}

pub fn voters(state: &CombState, cell: &CellId) -> Vec<ServerInfo> {
    let mut list: Vec<ServerInfo> = state
        .cell_servers(cell)
        .filter(|s| s.has(Role::Voter) && s.state == ServerState::Active)
        .cloned()
        .collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    list
}

pub fn entry_servers(state: &CombState, cell: &CellId) -> Vec<ServerInfo> {
    let mut list: Vec<ServerInfo> = state
        .cell_servers(cell)
        .filter(|s| s.has(Role::Entry) && s.state == ServerState::Active)
        .cloned()
        .collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    list
}

pub fn first_reachable(
    cells: impl IntoIterator<Item = CellId>,
    unreachable: &[(CellId, Option<u64>)],
) -> Option<CellId> {
    cells
        .into_iter()
        .filter(|c| !unreachable.iter().any(|(u, _)| u == c))
        .min()
}

pub fn host_port(address: &str, port: u16) -> String {
    match address.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => format!("[{v6}]:{port}"),
        _ => format!("{address}:{port}"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PublicDomain {
    pub domain: String,
    pub level: LevelId,
    pub app: AppId,
    pub component: String,
    pub port: String,
}

pub fn public_domains(state: &CombState) -> Vec<PublicDomain> {
    let mut out = Vec::new();
    for (level, apps) in &state.apps {
        for app in apps.keys() {
            let Some(m) = manifest_of(state, level, app) else {
                continue;
            };
            for (name, c) in &m.components {
                if let Some(p) = &c.public {
                    out.push(PublicDomain {
                        domain: p.domain.to_ascii_lowercase(),
                        level: level.clone(),
                        app: app.clone(),
                        component: name.clone(),
                        port: p.port.clone(),
                    });
                }
            }
        }
    }
    out.sort();
    out.dedup_by(|a, b| a.domain == b.domain);
    out
}

pub fn domain_cells(
    state: &CombState,
    placement: &Placement,
    domains: &[PublicDomain],
) -> BTreeMap<String, BTreeSet<CellId>> {
    let mut out: BTreeMap<String, BTreeSet<CellId>> = BTreeMap::new();
    for d in domains {
        out.entry(d.domain.clone())
            .or_default()
            .extend(app_home_cells(state, placement, &d.level, &d.app));
    }
    for domain in state.certs.keys() {
        out.entry(domain.to_ascii_lowercase())
            .or_insert_with(|| active_cells(state).into_iter().collect());
    }
    out
}

pub fn random_secret() -> String {
    let mut b = [0u8; 32];
    rand::fill(&mut b);
    celliary_core::crypto::encode(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_conventions() {
        let l = LevelId::new("prod").unwrap();
        let a = AppId::new("shop").unwrap();
        assert_eq!(app_path(&l, Some(&a), "smtp"), "app/prod/shop/smtp");
        assert_eq!(app_path(&l, None, "smtp"), "app/prod/-/smtp");
        assert_eq!(
            podman_secret(&l, &a, "smtp-pass"),
            "celliary-prod-shop-smtp-pass"
        );
        assert_eq!(env_name("smtp-pass"), "SMTP_PASS");
        assert_eq!(cert_path("*.example.org"), "shared/cert/_.example.org");
        assert_eq!(
            parse_app_path("app/prod/shop/smtp"),
            Some((l.clone(), Some(a.clone()), "smtp".into()))
        );
        assert_eq!(
            parse_app_path("app/prod/-/smtp"),
            Some((l, None, "smtp".into()))
        );
        assert_eq!(parse_app_path("app/prod/shop/a/b"), None);
        assert_eq!(parse_app_path("shared/x"), None);
        assert_eq!(host_port("10.0.0.1", 8200), "10.0.0.1:8200");
        assert_eq!(host_port("2001:db8::1", 8200), "[2001:db8::1]:8200");
        assert_eq!(host_port("bao-1", 8200), "bao-1:8200");
        assert_eq!(random_secret().len(), 43);
    }

    #[test]
    fn component_secrets_default_to_all_declared() {
        let m = celliary_manifest::parse(
            "[app]\nname = \"shop\"\ncells = [\"mad\"]\n\n[component.web]\nimage = \"r/x@sha256:01\"\n\n[component.worker]\nimage = \"r/y@sha256:01\"\nsecrets = [\"smtp\"]\n\n[secret.smtp]\n\n[secret.session]\nshared = true\n",
        )
        .unwrap();
        assert_eq!(component_secrets(&m, "web"), ["session", "smtp"]);
        assert_eq!(component_secrets(&m, "worker"), ["smtp"]);
        assert!(component_secrets(&m, "none").is_empty());
    }

    #[test]
    fn first_reachable_skips_cut_cells() {
        let a = CellId::new("a").unwrap();
        let b = CellId::new("b").unwrap();
        assert_eq!(
            first_reachable([b.clone(), a.clone()], &[]),
            Some(a.clone())
        );
        assert_eq!(
            first_reachable([b.clone(), a.clone()], &[(a, None)]),
            Some(b)
        );
    }
}
