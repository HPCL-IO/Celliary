use crate::error::Error;
use crate::import::{FoundPort, Imported, add_mount, assumed_http, mount, name_ports, port_spec};
use crate::model::*;
use crate::text::{env_name, sanitize, shell, specifiers, split_words, systemd_word, unspecify};
use crate::units::{format_duration, parse_duration};
use celliary_core::{AppId, id};
use std::collections::BTreeMap;
use std::time::Duration;

const STOP_MARGIN_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstanceSpec {
    pub level: String,
    pub instance: String,
    pub version: String,
    pub host_port_base: u16,
    pub env_file: Option<String>,
    pub network: Option<String>,
}

pub fn instance_ports(
    app: &AppManifest,
    component: &str,
    host_port_base: u16,
) -> Vec<(String, u16, u16, Protocol)> {
    let Some(c) = app.components.get(component) else {
        return Vec::new();
    };
    c.ports
        .iter()
        .enumerate()
        .map_while(|(index, (name, port))| {
            let host = host_port_base.checked_add(u16::try_from(index).ok()?)?;
            Some((name.clone(), host, port.port, port.protocol))
        })
        .collect()
}

pub fn quadlet_unit(
    app: &AppManifest,
    component: &str,
    instance: &InstanceSpec,
) -> Result<String, Error> {
    let c = app
        .components
        .get(component)
        .ok_or_else(|| Error::UnknownComponent(component.to_owned()))?;
    for (what, value) in [("level", &instance.level), ("instance", &instance.instance)] {
        if !id::valid(value) {
            return Err(Error::Export(format!(
                "invalid {what} {value:?}: use 1 to 63 characters of a-z, 0-9 and '-', starting with a letter"
            )));
        }
    }
    let texts = [
        ("version", Some(instance.version.as_str())),
        ("image", Some(c.image.as_str())),
        ("env_file", instance.env_file.as_deref()),
        ("network", instance.network.as_deref()),
    ];
    for (what, value) in texts {
        if value.is_some_and(|v| v.trim().is_empty() || v.contains(char::is_control)) {
            return Err(Error::Export(format!(
                "{what} {value:?} cannot go into a unit file"
            )));
        }
    }
    let ports = instance_ports(app, component, instance.host_port_base);
    if ports.len() != c.ports.len() {
        return Err(Error::Export(format!(
            "{} ports of {component} do not fit above host port {}",
            c.ports.len(),
            instance.host_port_base
        )));
    }
    let level = instance.level.as_str();
    let app_name = app.app.name.as_str();
    let mut unit = UnitWriter::default();
    unit.section("Unit");
    unit.set(
        "Description",
        format!(
            "Celliary {level}/{app_name}/{component} {} {}",
            instance.instance, instance.version
        )
        .replace('%', "%%"),
    );
    unit.section("Container");
    unit.set("Image", &c.image);
    unit.set(
        "ContainerName",
        format!(
            "celliary-{level}-{app_name}-{component}-{}",
            instance.instance
        ),
    );
    let labels = [
        ("level", level),
        ("app", app_name),
        ("component", component),
        ("instance", &instance.instance),
        ("version", &instance.version),
    ];
    for (key, value) in labels {
        unit.set("Label", systemd_word(&format!("celliary.{key}={value}")));
    }
    if !c.entrypoint.is_empty() {
        unit.set("Entrypoint", specifiers(&json(&c.entrypoint)));
    }
    if !c.command.is_empty() {
        let words: Vec<String> = c.command.iter().map(|w| systemd_word(w)).collect();
        unit.set("Exec", words.join(" "));
    }
    for (key, value) in &c.env {
        unit.set("Environment", systemd_word(&format!("{key}={value}")));
    }
    if let Some(file) = &instance.env_file {
        unit.set("EnvironmentFile", specifiers(file));
    }
    for (_, host, container, protocol) in &ports {
        let suffix = if *protocol == Protocol::Udp {
            "/udp"
        } else {
            ""
        };
        unit.set(
            "PublishPort",
            format!("127.0.0.1:{host}:{container}{suffix}"),
        );
    }
    for volume in c.volumes.iter().filter(|v| v.kind == VolumeKind::Local) {
        unit.set(
            "Volume",
            format!(
                "celliary-{level}-{app_name}-{}:{}",
                volume.name,
                specifiers(&volume.path)
            ),
        );
    }
    if let Some(network) = &instance.network {
        unit.set("Network", specifiers(network));
    }
    let mut limits = Vec::new();
    if let Some(cpu) = c.resources.cpu {
        limits.push(format!("--cpus={cpu}"));
    }
    if let Some(memory) = c.resources.memory {
        limits.push(format!("--memory={}", memory.bytes()));
    }
    if !limits.is_empty() {
        unit.set("PodmanArgs", limits.join(" "));
    }
    if let Some(health) = &c.health
        && let HealthCheck::Command(command) = &health.check
    {
        unit.set("HealthCmd", specifiers(&json(command)));
        let timings = [
            ("HealthInterval", health.interval),
            ("HealthTimeout", health.timeout),
            ("HealthStartPeriod", health.start_period),
        ];
        for (key, value) in timings {
            if let Some(value) = value {
                unit.set(key, format_duration(value));
            }
        }
        unit.set("Notify", "healthy");
    }
    let stop = c
        .drain
        .map(|d| (d.as_secs() + u64::from(d.subsec_nanos() > 0)).max(1));
    if let Some(secs) = stop {
        unit.set("StopTimeout", secs.to_string());
    }
    unit.section("Service");
    unit.set("Restart", "always");
    if let Some(secs) = stop {
        unit.set("TimeoutStopSec", (secs + STOP_MARGIN_SECS).to_string());
    }
    unit.section("Install");
    unit.set("WantedBy", "default.target");
    Ok(unit.0)
}

#[derive(Default)]
struct UnitWriter(String);

impl UnitWriter {
    fn section(&mut self, name: &str) {
        if !self.0.is_empty() {
            self.0.push('\n');
        }
        self.0.push('[');
        self.0.push_str(name);
        self.0.push_str("]\n");
    }

    fn set(&mut self, key: &str, value: impl AsRef<str>) {
        self.0.push_str(key);
        self.0.push('=');
        self.0.push_str(value.as_ref());
        self.0.push('\n');
    }
}

fn json(words: &[String]) -> String {
    serde_json::Value::from(words.to_vec()).to_string()
}

pub fn from_quadlet(files: &[(String, String)]) -> Result<Imported, Error> {
    let mut notes = Vec::new();
    let mut containers = Vec::new();
    for (path, text) in files {
        let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
        match file.rsplit_once('.') {
            Some((stem, "container")) => {
                let name = sanitize(stem).ok_or_else(|| {
                    Error::Syntax(format!("{file}: no usable component name can be derived"))
                })?;
                if name != stem {
                    notes.push(format!("{file}: the component is named {name}"));
                }
                containers.push((file, stem, name, parse_unit(file, text)?));
            }
            _ => notes.push(format!("{file}: only .container files are imported")),
        }
    }
    let names: Vec<&str> = containers
        .iter()
        .map(|(_, _, name, _)| name.as_str())
        .collect();
    let app = app_name(&names)?;
    notes.push(format!(
        "the app is named {app}; change [app].name if needed"
    ));
    let units: BTreeMap<String, String> = containers
        .iter()
        .map(|(_, stem, name, _)| (format!("{stem}.service"), name.clone()))
        .collect();
    let mut manifest = AppManifest::new(app);
    for (file, _, name, entries) in &containers {
        let component = container(file, name, entries, &units, &mut manifest, &mut notes);
        if manifest
            .components
            .insert(name.clone(), component)
            .is_some()
        {
            return Err(Error::Syntax(format!(
                "{file}: component {name} is defined twice"
            )));
        }
    }
    Ok(Imported { manifest, notes })
}

fn app_name(names: &[&str]) -> Result<AppId, Error> {
    let Some(first) = names.first() else {
        return Err(Error::Syntax("no .container files to import".to_owned()));
    };
    let segments: Vec<&str> = first.split('-').collect();
    let shared = names
        .iter()
        .map(|n| {
            n.split('-')
                .zip(&segments)
                .take_while(|(a, b)| a == *b)
                .count()
        })
        .min()
        .unwrap_or(0);
    AppId::new(segments[..shared].join("-"))
        .or_else(|_| AppId::new(*first))
        .map_err(|e| Error::Syntax(e.to_string()))
}

struct Entry {
    section: String,
    key: String,
    value: String,
}

fn parse_unit(file: &str, text: &str) -> Result<Vec<Entry>, Error> {
    let mut entries = Vec::new();
    let mut section: Option<String> = None;
    let mut lines = text.lines().enumerate();
    while let Some((index, line)) = lines.next() {
        let mut line = line.trim().to_owned();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        while line.ends_with('\\') {
            line.pop();
            let Some((_, next)) = lines.next() else { break };
            line.push(' ');
            line.push_str(next.trim());
        }
        let fail = |message: &str| Error::Syntax(format!("{file}: line {}: {message}", index + 1));
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = Some(name.to_owned());
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| fail("expected Key=Value"))?;
        let section = section
            .clone()
            .ok_or_else(|| fail("a key outside of any section"))?;
        entries.push(Entry {
            section,
            key: key.trim().to_owned(),
            value: value.trim().to_owned(),
        });
    }
    Ok(entries)
}

fn container(
    file: &str,
    name: &str,
    entries: &[Entry],
    units: &BTreeMap<String, String>,
    manifest: &mut AppManifest,
    notes: &mut Vec<String>,
) -> Component {
    let mut c = Component::default();
    let mut found = Vec::new();
    let mut published = false;
    let mut check = None;
    let mut timings: [Option<Duration>; 3] = [None; 3];
    let (mut stop_timeout, mut timeout_stop_sec) = (None, None);
    let mut skipped = Vec::new();
    let mut note = |text: String| notes.push(format!("{file}: {text}"));
    for entry in entries {
        let value = entry.value.as_str();
        match (entry.section.as_str(), entry.key.as_str()) {
            ("Container", "Image") => {
                if value.ends_with(".image") || value.ends_with(".build") {
                    note(format!(
                        "Image={value} names a Quadlet unit; set component.{name}.image"
                    ));
                }
                c.image = value.to_owned();
            }
            ("Container", "Exec") => c.command = words(value),
            ("Container", "Entrypoint") => c.entrypoint = json_or_words(value),
            ("Container", "Environment") => {
                for word in words(value) {
                    match word.split_once('=') {
                        Some((k, v)) if env_name(k) => {
                            c.env.insert(k.to_owned(), v.to_owned());
                        }
                        _ => note(format!("Environment {word:?} is not imported")),
                    }
                }
            }
            ("Container", "PublishPort") => match port_spec(value) {
                Ok(spec) => {
                    published |= spec.published;
                    found.push(FoundPort::from_spec(&spec));
                }
                Err(e) => note(e),
            },
            ("Container", "HealthCmd") => check = health_command(value),
            ("Container", key @ ("HealthInterval" | "HealthTimeout" | "HealthStartPeriod")) => {
                let slot = match key {
                    "HealthInterval" => 0,
                    "HealthTimeout" => 1,
                    _ => 2,
                };
                timings[slot] = parse_duration(value);
                if timings[slot].is_none() {
                    note(format!(
                        "{key}={value} is not a duration and is not imported"
                    ));
                }
            }
            ("Container", "Volume") => {
                if let Err(e) = add_mount(mount(&unspecify(value)), &mut c.volumes) {
                    note(e);
                }
            }
            ("Container", "Secret") => {
                let source = value.split(',').next().unwrap_or_default();
                match sanitize(source) {
                    Some(secret) => {
                        manifest.secrets.entry(secret.clone()).or_default();
                        c.secrets.push(secret);
                    }
                    None => note(format!("Secret={value} has no usable name")),
                }
            }
            ("Container", "Network") => note(format!("Network={value} is not imported")),
            ("Container", "StopTimeout") => stop_timeout = systemd_duration(value),
            ("Service", "TimeoutStopSec") => timeout_stop_sec = systemd_duration(value),
            ("Container", "ContainerName" | "Notify") | ("Service", "Restart") => {}
            ("Unit", "After" | "Requires" | "Wants" | "BindsTo") => {
                for unit in value.split_whitespace() {
                    if let Some(dependency) = units.get(unit)
                        && dependency != name
                        && !c.depends_on.contains(dependency)
                    {
                        c.depends_on.push(dependency.clone());
                    }
                }
            }
            ("Unit" | "Install", _) => {}
            (section, key) => skipped.push(format!("[{section}] {key}")),
        }
    }
    if c.image.is_empty() {
        note(format!("has no Image; set component.{name}.image"));
    }
    if !skipped.is_empty() {
        note(format!("not imported: {}", skipped.join(", ")));
    }
    if published {
        note(format!(
            "host ports are not imported; Celliary publishes through entry servers, so add component.{name}.public with a domain"
        ));
    }
    if let Some(text) = assumed_http(&found) {
        note(text);
    }
    c.ports = name_ports(found);
    c.health = check.map(|command| Health {
        check: HealthCheck::Command(command),
        interval: timings[0],
        timeout: timings[1],
        start_period: timings[2],
    });
    c.drain = stop_timeout.or(timeout_stop_sec);
    c
}

fn words(value: &str) -> Vec<String> {
    split_words(value).iter().map(|w| unspecify(w)).collect()
}

fn json_or_words(value: &str) -> Vec<String> {
    match serde_json::from_str::<Vec<String>>(value.trim()) {
        Ok(items) => items.iter().map(|w| unspecify(w)).collect(),
        Err(_) => words(value),
    }
}

fn health_command(value: &str) -> Option<Vec<String>> {
    let value = unspecify(value.trim());
    if value.is_empty() || value.eq_ignore_ascii_case("none") {
        return None;
    }
    let Ok(items) = serde_json::from_str::<Vec<String>>(&value) else {
        return Some(shell(&value));
    };
    let command = match items.first().map(String::as_str) {
        Some("CMD") => items[1..].to_vec(),
        Some("CMD-SHELL") => shell(&items[1..].join(" ")),
        Some("NONE") | None => return None,
        _ => items,
    };
    (!command.is_empty()).then_some(command)
}

fn systemd_duration(value: &str) -> Option<Duration> {
    let compact: String = value.split_whitespace().collect();
    match compact.parse::<u64>() {
        Ok(secs) => Some(Duration::from_secs(secs)),
        Err(_) => parse_duration(&compact.replace("min", "m").replace("sec", "s")),
    }
}
