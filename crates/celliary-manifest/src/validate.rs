use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

pub fn validate(manifest: &AppManifest) -> Report {
    let mut report = Report::default();
    if manifest.components.is_empty() {
        report
            .warnings
            .push("app: no components are declared".to_owned());
    }
    for (name, component) in &manifest.components {
        check_component(manifest, name, component, &mut report);
    }
    if let Some(stuck) = dependency_cycle(manifest) {
        report.errors.push(format!(
            "depends_on: components {} wait on each other in a cycle",
            stuck.join(", ")
        ));
    }
    report.warnings.extend(release_blockers(manifest));
    report
}

pub fn release_check(manifest: &AppManifest) -> Result<(), Vec<String>> {
    let mut problems = validate(manifest).errors;
    problems.extend(release_blockers(manifest));
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

fn release_blockers(manifest: &AppManifest) -> Vec<String> {
    if manifest.databases.is_empty() {
        return Vec::new();
    }
    manifest
        .components
        .iter()
        .filter(|(_, c)| c.migrations.as_ref().is_some_and(|m| !m.compatible))
        .map(|(name, _)| {
            format!(
                "component.{name}.migrations: the app has databases, so a release needs migrations that work with the old and the new version; declare compatible = true"
            )
        })
        .collect()
}

fn check_component(manifest: &AppManifest, name: &str, c: &Component, report: &mut Report) {
    let at = format!("component.{name}");
    let errors = &mut report.errors;
    if c.image.trim().is_empty() {
        errors.push(format!("{at}.image: is empty"));
    } else if !has_digest(&c.image) {
        report.warnings.push(format!(
            "{at}.image: {} has no digest; pin it as name@sha256:<digest> so every server runs the same build",
            c.image
        ));
    }
    if let Some(public) = &c.public {
        if !c.ports.contains_key(&public.port) {
            errors.push(format!("{at}.public.port: no port named {:?}", public.port));
        }
        if !valid_domain(&public.domain) {
            errors.push(format!(
                "{at}.public.domain: {:?} is not a domain name",
                public.domain
            ));
        }
    }
    if let Some(health) = &c.health {
        check_health(&at, c, &health.check, errors);
    }
    let mut bound = BTreeMap::new();
    for (port_name, port) in &c.ports {
        let key = (port.port, port.protocol == Protocol::Udp);
        if let Some(other) = bound.insert(key, port_name) {
            errors.push(format!(
                "{at}.ports: {other} and {port_name} both use port {}",
                port.port
            ));
        }
    }
    for secret in &c.secrets {
        if !manifest.secrets.contains_key(secret) {
            errors.push(format!(
                "{at}.secrets: {secret:?} is not declared as [secret.{secret}]"
            ));
        }
    }
    for dependency in &c.depends_on {
        if dependency == name {
            errors.push(format!(
                "{at}.depends_on: a component cannot depend on itself"
            ));
        } else if !manifest.components.contains_key(dependency) {
            errors.push(format!(
                "{at}.depends_on: no component named {dependency:?}"
            ));
        }
    }
    if let Some(scale) = &c.scale {
        if scale.max == 0 {
            errors.push(format!("{at}.scale.max: must be at least 1"));
        }
        if scale.min > scale.max {
            errors.push(format!(
                "{at}.scale.min: {} is greater than max {}",
                scale.min, scale.max
            ));
        }
        match scale.database {
            Some(DatabaseAccess::LocalRead) if manifest.databases.is_empty() => errors.push(
                format!("{at}.scale.database: local-read needs a [database.<name>] in the app"),
            ),
            Some(DatabaseAccess::Home) if manifest.databases.is_empty() => report
                .warnings
                .push(format!("{at}.scale.database: the app declares no database")),
            _ => {}
        }
    }
    let mut paths = BTreeSet::new();
    for volume in &c.volumes {
        if !volume.path.starts_with('/') {
            errors.push(format!(
                "{at}.volumes: path {:?} of {} is not absolute",
                volume.path, volume.name
            ));
        }
        if !paths.insert(volume.path.as_str()) {
            errors.push(format!("{at}.volumes: {:?} is mounted twice", volume.path));
        }
        if volume.kind == VolumeKind::Bucket && !manifest.buckets.contains_key(&volume.name) {
            errors.push(format!(
                "{at}.volumes: {} is a bucket volume but [bucket.{}] is not declared",
                volume.name, volume.name
            ));
        }
    }
    if c.migrations.as_ref().is_some_and(|m| m.command.is_empty()) {
        errors.push(format!("{at}.migrations.command: is empty"));
    }
    if let Some(unit) = &c.unit {
        let valid = unit
            .key
            .split_once(':')
            .is_some_and(|(source, name)| !source.is_empty() && !name.is_empty());
        if !valid {
            errors.push(format!(
                "{at}.unit.key: expected <source>:<name>, such as \"header:x-chat-id\""
            ));
        }
    }
}

fn check_health(at: &str, c: &Component, check: &HealthCheck, errors: &mut Vec<String>) {
    let port_error = |field: &str, name: &str| match c.ports.get(name) {
        None => Some(format!("{at}.health.{field}: no port named {name:?}")),
        Some(p) if p.protocol == Protocol::Udp => {
            Some(format!("{at}.health.{field}: {name} is a udp port"))
        }
        Some(_) => None,
    };
    let problem = match check {
        HealthCheck::Http { path, .. } if !path.starts_with('/') => {
            Some(format!("{at}.health.http: {path:?} does not start with /"))
        }
        HealthCheck::Http {
            port: Some(port), ..
        } => port_error("port", port),
        HealthCheck::Http { port: None, .. }
            if !c.ports.values().any(|p| p.protocol == Protocol::Http) =>
        {
            Some(format!(
                "{at}.health: an http check needs an http port or health.port"
            ))
        }
        HealthCheck::Tcp { port } => port_error("tcp", port),
        HealthCheck::Command(command) if command.is_empty() => {
            Some(format!("{at}.health.command: is empty"))
        }
        _ => None,
    };
    errors.extend(problem);
}

fn has_digest(image: &str) -> bool {
    image
        .rsplit_once('@')
        .and_then(|(_, digest)| digest.split_once(':'))
        .is_some_and(|(algorithm, hex)| !algorithm.is_empty() && !hex.is_empty())
}

fn valid_domain(domain: &str) -> bool {
    let domain = domain.strip_prefix("*.").unwrap_or(domain);
    domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

fn dependency_cycle(manifest: &AppManifest) -> Option<Vec<String>> {
    let mut waiting: BTreeMap<&str, BTreeSet<&str>> = manifest
        .components
        .iter()
        .map(|(name, c)| {
            let deps = c
                .depends_on
                .iter()
                .map(String::as_str)
                .filter(|d| *d != name && manifest.components.contains_key(*d))
                .collect();
            (name.as_str(), deps)
        })
        .collect();
    loop {
        let ready: Vec<&str> = waiting
            .iter()
            .filter(|(_, deps)| deps.is_empty())
            .map(|(name, _)| *name)
            .collect();
        if ready.is_empty() {
            break;
        }
        for name in &ready {
            waiting.remove(name);
        }
        for deps in waiting.values_mut() {
            for name in &ready {
                deps.remove(name);
            }
        }
    }
    (!waiting.is_empty()).then(|| waiting.keys().map(|k| (*k).to_owned()).collect())
}
