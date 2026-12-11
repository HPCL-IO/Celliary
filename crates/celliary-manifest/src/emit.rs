use crate::model::*;
use crate::units::format_duration;
use std::time::Duration;
use toml::{Table, Value};

pub fn to_toml(manifest: &AppManifest) -> String {
    let mut doc = Doc::default();
    let app = &manifest.app;
    doc.header(&["app"]);
    doc.put("name", string(app.name.as_str()));
    if let Some(level) = &app.level {
        doc.put("level", string(level.as_str()));
    }
    if !app.cells.is_empty() {
        doc.put("cells", strings(&app.cells));
    }
    for (name, component) in &manifest.components {
        write_component(&mut doc, name, component);
    }
    for (name, database) in &manifest.databases {
        doc.header(&["database", name]);
        doc.put("kind", string(database.kind.as_str()));
        if let Some(size) = database.size {
            doc.put("size", string(&size.to_string()));
        }
    }
    for (name, bucket) in &manifest.buckets {
        doc.header(&["bucket", name]);
        doc.put("kind", string(bucket.kind.as_str()));
    }
    for (name, cache) in &manifest.caches {
        doc.header(&["cache", name]);
        doc.put("kind", string(cache.kind.as_str()));
    }
    for (name, queue) in &manifest.queues {
        doc.header(&["queue", name]);
        doc.put("kind", string(queue.kind.as_str()));
        doc.put("replicas", Value::Integer(queue.replicas.into()));
    }
    for (name, secret) in &manifest.secrets {
        doc.header(&["secret", name]);
        doc.put("shared", Value::Boolean(secret.shared));
    }
    doc.0
}

fn write_component(doc: &mut Doc, name: &str, c: &Component) {
    doc.header(&["component", name]);
    doc.put("image", string(&c.image));
    if !c.entrypoint.is_empty() {
        doc.put("entrypoint", strings(&c.entrypoint));
    }
    if !c.command.is_empty() {
        doc.put("command", strings(&c.command));
    }
    if !c.secrets.is_empty() {
        doc.put("secrets", strings(&c.secrets));
    }
    if !c.ports.is_empty() {
        let ports = c.ports.iter().map(|(name, p)| {
            let value = match p.protocol {
                Protocol::Http => Value::Integer(p.port.into()),
                other => table([
                    ("port", Some(Value::Integer(p.port.into()))),
                    ("protocol", Some(string(other.as_str()))),
                ]),
            };
            (name.clone(), value)
        });
        doc.put("ports", Value::Table(ports.collect()));
    }
    if let Some(health) = &c.health {
        doc.put("health", write_health(health));
    }
    if c.resources != Resources::default() {
        doc.put(
            "resources",
            table([
                ("cpu", c.resources.cpu.map(Value::Float)),
                ("memory", c.resources.memory.map(|m| string(&m.to_string()))),
            ]),
        );
    }
    if let Some(public) = &c.public {
        doc.put(
            "public",
            table([
                ("domain", Some(string(&public.domain))),
                ("port", Some(string(&public.port))),
            ]),
        );
    }
    if let Some(drain) = c.drain {
        doc.put("drain", duration(drain));
    }
    if let Some(m) = &c.migrations {
        doc.put(
            "migrations",
            table([
                ("command", Some(strings(&m.command))),
                ("compatible", Some(Value::Boolean(m.compatible))),
            ]),
        );
    }
    if !c.volumes.is_empty() {
        let volumes = c.volumes.iter().map(|v| {
            table([
                ("name", Some(string(&v.name))),
                ("path", Some(string(&v.path))),
                (
                    "kind",
                    (v.kind != VolumeKind::Local).then(|| string(v.kind.as_str())),
                ),
            ])
        });
        doc.put("volumes", Value::Array(volumes.collect()));
    }
    if !c.depends_on.is_empty() {
        doc.put("depends_on", strings(&c.depends_on));
    }
    if let Some(unit) = &c.unit {
        doc.put(
            "unit",
            table([
                ("kind", Some(string(&unit.kind))),
                ("key", Some(string(&unit.key))),
            ]),
        );
    }
    if !c.env.is_empty() {
        doc.header(&["component", name, "env"]);
        for (key, value) in &c.env {
            doc.put(key, string(value));
        }
    }
    if let Some(scale) = &c.scale {
        doc.header(&["component", name, "scale"]);
        doc.put("min", Value::Integer(scale.min.into()));
        doc.put("max", Value::Integer(scale.max.into()));
        if let Some(v) = scale.cpu_above {
            doc.put("cpu_above", Value::Float(v));
        }
        if let Some(v) = scale.memory_above {
            doc.put("memory_above", Value::Float(v));
        }
        if let Some(v) = scale.latency_above_ms {
            doc.put("latency_above_ms", Value::Integer(v.into()));
        }
        if !scale.cells.is_empty() {
            doc.put("cells", strings(&scale.cells));
        }
        if let Some(access) = scale.database {
            doc.put("database", string(access.as_str()));
        }
    }
}

fn write_health(health: &Health) -> Value {
    let (key, value, port) = match &health.check {
        HealthCheck::Http { path, port } => ("http", string(path), port.as_deref().map(string)),
        HealthCheck::Tcp { port } => ("tcp", string(port), None),
        HealthCheck::Command(command) => ("command", strings(command), None),
    };
    table([
        (key, Some(value)),
        ("port", port),
        ("interval", health.interval.map(duration)),
        ("timeout", health.timeout.map(duration)),
        ("start_period", health.start_period.map(duration)),
    ])
}

fn string(text: &str) -> Value {
    Value::String(text.to_owned())
}

fn strings<T: AsRef<str>>(items: &[T]) -> Value {
    Value::Array(items.iter().map(|s| string(s.as_ref())).collect())
}

fn duration(d: Duration) -> Value {
    string(&format_duration(d))
}

fn table<const N: usize>(pairs: [(&str, Option<Value>); N]) -> Value {
    Value::Table(
        pairs
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_owned(), v?)))
            .collect::<Table>(),
    )
}

fn key(name: &str) -> String {
    if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        name.to_owned()
    } else {
        string(name).to_string()
    }
}

fn render(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(render).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Table(map) => {
            let pairs: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{} = {}", key(k), render(v)))
                .collect();
            format!("{{ {} }}", pairs.join(", "))
        }
        other => other.to_string(),
    }
}

#[derive(Default)]
struct Doc(String);

impl Doc {
    fn header(&mut self, path: &[&str]) {
        if !self.0.is_empty() {
            self.0.push('\n');
        }
        let path: Vec<String> = path.iter().map(|p| key(p)).collect();
        self.0.push('[');
        self.0.push_str(&path.join("."));
        self.0.push_str("]\n");
    }

    fn put(&mut self, name: &str, value: Value) {
        self.0.push_str(&key(name));
        self.0.push_str(" = ");
        self.0.push_str(&render(&value));
        self.0.push('\n');
    }
}
