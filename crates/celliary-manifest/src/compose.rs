use crate::error::Error;
use crate::import::{
    FoundPort, Imported, Mount, add_mount, assumed_http, mount, name_ports, port_spec,
};
use crate::model::*;
use crate::text::{env_name, sanitize, shell, split_words};
use crate::units::{ByteSize, parse_duration, split_number};
use celliary_core::AppId;
use serde_yaml_ng::{Mapping, Value};
use std::collections::{BTreeMap, BTreeSet};

const SILENT: [&str; 5] = ["build", "restart", "container_name", "networks", "hostname"];

type Targets = BTreeMap<String, Option<String>>;

pub fn from_compose(yaml: &str, app_name: &str) -> Result<Imported, Error> {
    let name = AppId::new(app_name).map_err(|e| Error::field("app.name", e.to_string()))?;
    let invalid = |e: serde_yaml_ng::Error| Error::Syntax(format!("invalid compose file: {e}"));
    let mut doc: Value = serde_yaml_ng::from_str(yaml).map_err(invalid)?;
    doc.apply_merge().map_err(invalid)?;
    let services = doc
        .get("services")
        .and_then(Value::as_mapping)
        .ok_or_else(|| Error::Syntax("invalid compose file: no services".to_owned()))?;
    let mut import = Compose {
        manifest: AppManifest::new(name),
        notes: Vec::new(),
    };
    if yaml.contains("${") {
        import.note("the file uses ${...} interpolation; values are imported as written");
    }
    for (key, value) in doc.as_mapping().into_iter().flatten() {
        match key.as_str().unwrap_or_default() {
            "services" | "version" | "name" | "volumes" => {}
            "secrets" => import.declare_secrets(value),
            k if k.starts_with("x-") => {}
            k => import.note(format!("top-level {k} is not imported")),
        }
    }
    let targets = import.classify(services)?;
    let empty = Mapping::new();
    for (key, value) in services {
        let Some(raw) = key.as_str() else { continue };
        if let Some(Some(name)) = targets.get(raw) {
            let service = value.as_mapping().unwrap_or(&empty);
            let component = import.component(raw, name, service, &targets);
            import.manifest.components.insert(name.clone(), component);
        }
    }
    let referenced: BTreeSet<String> = import
        .manifest
        .components
        .values()
        .flat_map(|c| c.secrets.iter().cloned())
        .collect();
    for secret in referenced {
        import.manifest.secrets.entry(secret).or_default();
    }
    Ok(Imported {
        manifest: import.manifest,
        notes: import.notes,
    })
}

struct Compose {
    manifest: AppManifest,
    notes: Vec<String>,
}

impl Compose {
    fn note(&mut self, note: impl Into<String>) {
        self.notes.push(note.into());
    }

    fn declare_secrets(&mut self, value: &Value) {
        for key in value.as_mapping().into_iter().flat_map(Mapping::keys) {
            let Some(raw) = key.as_str() else { continue };
            match sanitize(raw) {
                Some(name) => {
                    self.note(format!(
                        "secret {raw} becomes [secret.{name}]; its value is not imported"
                    ));
                    self.manifest.secrets.entry(name).or_default();
                }
                None => self.note(format!("secret {raw:?} has no usable name and is skipped")),
            }
        }
    }

    fn classify(&mut self, services: &Mapping) -> Result<Targets, Error> {
        let mut targets = Targets::new();
        let mut taken = BTreeSet::new();
        for (key, value) in services {
            let raw = key.as_str().ok_or_else(|| {
                Error::Syntax("invalid compose file: a service name is not a string".to_owned())
            })?;
            let name = sanitize(raw).ok_or_else(|| {
                Error::Syntax(format!("service {raw:?}: no usable name can be derived"))
            })?;
            if !taken.insert(name.clone()) {
                return Err(Error::Syntax(format!(
                    "service {raw:?}: the name {name} is taken by another service"
                )));
            }
            if name != raw {
                self.note(format!("service {raw} is named {name}"));
            }
            let image = value
                .get("image")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let kind = well_known(image);
            let became = match kind {
                Some(ServiceKind::Postgres) => {
                    self.manifest
                        .databases
                        .insert(name.clone(), Database::default());
                    Some(format!("[database.{name}] with kind postgresql"))
                }
                Some(ServiceKind::Cache) => {
                    self.manifest.caches.insert(name.clone(), Cache::default());
                    Some(format!("[cache.{name}] with kind rivet"))
                }
                Some(ServiceKind::S3) => {
                    self.manifest
                        .buckets
                        .insert(name.clone(), Bucket::default());
                    Some(format!("[bucket.{name}] with kind s3"))
                }
                _ => None,
            };
            if let Some(became) = &became {
                self.note(format!(
                    "service {raw} ({image}) becomes {became}; its own settings are not imported"
                ));
            }
            targets.insert(raw.to_owned(), became.is_none().then_some(name));
        }
        Ok(targets)
    }

    fn component(
        &mut self,
        raw: &str,
        name: &str,
        service: &Mapping,
        targets: &Targets,
    ) -> Component {
        let at = format!("service {raw}");
        let mut c = Component::default();
        let mut found = Vec::new();
        let mut skipped = Vec::new();
        for (key, value) in service {
            let key = key.as_str().unwrap_or_default();
            match key {
                "image" => c.image = scalar(value).unwrap_or_default(),
                "command" => c.command = words(value),
                "entrypoint" => c.entrypoint = words(value),
                "environment" => self.environment(&at, value, &mut c.env),
                "ports" | "expose" => self.ports(&at, name, value, &mut found),
                "healthcheck" => c.health = self.healthcheck(&at, value),
                "deploy" => self.deploy(&at, value, &mut c),
                "cpus" => c.resources.cpu = number(value),
                "mem_limit" => c.resources.memory = docker_size(value),
                "depends_on" => c.depends_on = dependencies(value, targets),
                "volumes" => {
                    for item in seq(value) {
                        if let Err(e) = volume(item).and_then(|m| add_mount(m, &mut c.volumes)) {
                            self.note(format!("{at}: {e}"));
                        }
                    }
                }
                "secrets" => c.secrets = secrets(value),
                "stop_grace_period" => {
                    c.drain = scalar(value).as_deref().and_then(parse_duration);
                }
                k if SILENT.contains(&k) || k.starts_with("x-") => {}
                k => skipped.push(k),
            }
        }
        if c.image.is_empty() {
            c.image = format!("{}-{name}", self.manifest.app.name);
            self.note(format!(
                "{at}: has no image and build is not imported; push an image and set component.{name}.image"
            ));
        }
        if !skipped.is_empty() {
            self.note(format!("{at}: not imported: {}", skipped.join(", ")));
        }
        if let Some(note) = assumed_http(&found) {
            self.note(format!("{at}: {note}"));
        }
        c.ports = name_ports(found);
        c
    }

    fn environment(&mut self, at: &str, value: &Value, env: &mut BTreeMap<String, String>) {
        let pairs: Vec<(String, Option<String>)> = match value {
            Value::Sequence(items) => items
                .iter()
                .filter_map(scalar)
                .map(|item| match item.split_once('=') {
                    Some((k, v)) => (k.to_owned(), Some(v.to_owned())),
                    None => (item, None),
                })
                .collect(),
            Value::Mapping(map) => map
                .iter()
                .filter_map(|(k, v)| Some((scalar(k)?, scalar(v))))
                .collect(),
            _ => Vec::new(),
        };
        for (key, value) in pairs {
            match value {
                _ if !env_name(&key) => self.note(format!(
                    "{at}: environment variable {key:?} has a name Celliary does not accept"
                )),
                None => self.note(format!(
                    "{at}: environment variable {key} takes its value from the host and is not imported"
                )),
                Some(value) => {
                    env.insert(key, value);
                }
            }
        }
    }

    fn ports(&mut self, at: &str, name: &str, value: &Value, found: &mut Vec<FoundPort>) {
        let mut published = false;
        for item in seq(value) {
            let parsed = match item {
                Value::Mapping(map) => long_port(map),
                other => scalar(other)
                    .ok_or_else(|| "a port entry is not understood".to_owned())
                    .and_then(|s| port_spec(&s))
                    .map(|spec| (FoundPort::from_spec(&spec), spec.published)),
            };
            match parsed {
                Ok((port, on_host)) => {
                    published |= on_host;
                    found.push(port);
                }
                Err(e) => self.note(format!("{at}: {e}")),
            }
        }
        if published {
            self.note(format!(
                "{at}: host ports are not imported; Celliary publishes through entry servers, so add component.{name}.public with a domain"
            ));
        }
    }

    fn healthcheck(&mut self, at: &str, value: &Value) -> Option<Health> {
        let map = value.as_mapping()?;
        if map.get("disable").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let command = match map.get("test") {
            Some(Value::String(s)) => shell(s),
            Some(Value::Sequence(items)) => {
                let words: Vec<String> = items.iter().filter_map(scalar).collect();
                match words.first().map(String::as_str) {
                    Some("NONE") => return None,
                    Some("CMD-SHELL") => shell(&words[1..].join(" ")),
                    Some("CMD") => words[1..].to_vec(),
                    _ => words,
                }
            }
            _ => {
                self.note(format!("{at}: healthcheck has no test and is not imported"));
                return None;
            }
        };
        if command.is_empty() {
            return None;
        }
        let mut health = Health::new(HealthCheck::Command(command));
        for (key, value) in map {
            let key = key.as_str().unwrap_or_default();
            let slot = match key {
                "interval" => &mut health.interval,
                "timeout" => &mut health.timeout,
                "start_period" => &mut health.start_period,
                "test" | "disable" => continue,
                other => {
                    self.note(format!("{at}: healthcheck.{other} is not imported"));
                    continue;
                }
            };
            *slot = scalar(value).as_deref().and_then(parse_duration);
            if slot.is_none() {
                self.note(format!(
                    "{at}: healthcheck.{key} is not a duration and is not imported"
                ));
            }
        }
        Some(health)
    }

    fn deploy(&mut self, at: &str, value: &Value, c: &mut Component) {
        let mut skipped = Vec::new();
        for (key, value) in value.as_mapping().into_iter().flatten() {
            match key.as_str().unwrap_or_default() {
                "replicas" => {
                    if let Some(n) = value.as_u64().and_then(|n| u32::try_from(n).ok()) {
                        c.scale = Some(Scale {
                            min: n,
                            max: n.max(1),
                            ..Scale::default()
                        });
                    }
                }
                "resources" => {
                    for (key, value) in value.as_mapping().into_iter().flatten() {
                        match key.as_str().unwrap_or_default() {
                            "limits" => {
                                c.resources.cpu =
                                    value.get("cpus").and_then(number).or(c.resources.cpu);
                                c.resources.memory = value
                                    .get("memory")
                                    .and_then(docker_size)
                                    .or(c.resources.memory);
                            }
                            other => skipped.push(format!("deploy.resources.{other}")),
                        }
                    }
                }
                other => skipped.push(format!("deploy.{other}")),
            }
        }
        if !skipped.is_empty() {
            self.note(format!("{at}: not imported: {}", skipped.join(", ")));
        }
    }
}

fn well_known(image: &str) -> Option<ServiceKind> {
    let path = image.split('@').next().unwrap_or(image);
    let last = path.rsplit('/').next().unwrap_or(path);
    match last.split(':').next().unwrap_or(last) {
        "postgres" | "postgis" => Some(ServiceKind::Postgres),
        "redis" | "valkey" | "keydb" => Some(ServiceKind::Cache),
        "minio" | "seaweedfs" => Some(ServiceKind::S3),
        _ => None,
    }
}

fn long_port(map: &Mapping) -> Result<(FoundPort, bool), String> {
    let port = map
        .get("target")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
        .ok_or_else(|| "a long-form port has no valid target".to_owned())?;
    let udp = map.get("protocol").and_then(Value::as_str) == Some("udp");
    let app_protocol = map.get("app_protocol").and_then(Value::as_str);
    let protocol = match (udp, app_protocol) {
        (true, _) => Protocol::Udp,
        (false, None | Some("http" | "https" | "http2" | "h2c" | "grpc")) => Protocol::Http,
        (false, Some(_)) => Protocol::Tcp,
    };
    let found = FoundPort {
        name: map.get("name").and_then(Value::as_str).map(str::to_owned),
        port,
        protocol,
        assumed: !udp && app_protocol.is_none(),
    };
    Ok((found, map.get("published").is_some()))
}

fn volume(item: &Value) -> Result<Mount, String> {
    match item {
        Value::String(spec) => Ok(mount(spec)),
        Value::Mapping(map) => {
            let field = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_owned);
            match (
                field("type").as_deref().unwrap_or("volume"),
                field("source"),
                field("target"),
            ) {
                ("volume", Some(source), Some(target)) => Ok(Mount::Named(source, target)),
                ("volume", None, Some(target)) => Ok(Mount::Anonymous(target)),
                ("bind", Some(source), Some(target)) => Ok(Mount::Bind(source, target)),
                (kind, _, target) => Err(format!(
                    "{kind} mount at {} is not imported",
                    target.unwrap_or_default()
                )),
            }
        }
        _ => Err("a volume entry is not understood".to_owned()),
    }
}

fn secrets(value: &Value) -> Vec<String> {
    seq(value)
        .iter()
        .filter_map(|item| match item {
            Value::Mapping(map) => map.get("source").and_then(Value::as_str),
            other => other.as_str(),
        })
        .filter_map(sanitize)
        .collect()
}

fn dependencies(value: &Value, targets: &Targets) -> Vec<String> {
    let names: Vec<String> = match value {
        Value::Mapping(map) => map.keys().filter_map(scalar).collect(),
        other => seq(other).iter().filter_map(scalar).collect(),
    };
    names
        .iter()
        .filter_map(|raw| targets.get(raw).cloned().flatten())
        .collect()
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn seq(value: &Value) -> &[Value] {
    value.as_sequence().map_or(&[], Vec::as_slice)
}

fn words(value: &Value) -> Vec<String> {
    match value {
        Value::String(s) => split_words(s),
        other => seq(other).iter().filter_map(scalar).collect(),
    }
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
}

fn docker_size(value: &Value) -> Option<ByteSize> {
    if let Some(bytes) = value.as_u64() {
        return Some(ByteSize(bytes));
    }
    let text = value.as_str()?.trim().to_ascii_lowercase();
    let (number, unit) = split_number(&text)?;
    let unit = unit.trim();
    let unit = unit
        .strip_suffix("ib")
        .or_else(|| unit.strip_suffix('b'))
        .unwrap_or(unit);
    let factor: u64 = match unit {
        "" => 1,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        "t" => 1 << 40,
        _ => return None,
    };
    number.checked_mul(factor).map(ByteSize)
}
