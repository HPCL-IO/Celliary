use crate::error::Error;
use crate::model::*;
use crate::text::env_name;
use crate::units::{ByteSize, parse_duration};
use celliary_core::id;
use std::collections::BTreeMap;
use std::fmt::Display;
use std::time::Duration;
use toml::{Table, Value};

type Result<T> = std::result::Result<T, Error>;
type Rule = (fn(&str) -> bool, &'static str);

const NAME: Rule = (
    id::valid,
    "invalid name: use 1 to 63 characters of a-z, 0-9 and '-', starting with a letter and not ending with '-'",
);
const ENV: Rule = (
    env_name,
    "invalid environment variable name: use A-Z, a-z, 0-9 and '_', not starting with a digit",
);
const DURATION: &str = "expected a duration such as \"500ms\", \"5s\", \"2m\" or \"1h\"";
const SIZE: &str = "expected a size such as \"512MiB\", \"1GiB\" or \"1GB\"";

pub fn parse(text: &str) -> Result<AppManifest> {
    let map: Table = toml::from_str(text).map_err(|e| Error::Syntax(e.to_string()))?;
    let mut root = Obj {
        path: String::new(),
        map,
    };
    let manifest = AppManifest {
        app: root.req("app", app)?,
        components: root.named("component", component)?,
        databases: root.named("database", database)?,
        buckets: root.named("bucket", bucket)?,
        caches: root.named("cache", cache)?,
        queues: root.named("queue", queue)?,
        secrets: root.named("secret", secret)?,
    };
    root.done(manifest)
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

struct Node {
    path: String,
    value: Value,
}

impl Node {
    fn fail<T>(&self, message: impl Into<String>) -> Result<T> {
        Err(Error::field(&self.path, message))
    }

    fn obj(self) -> Result<Obj> {
        match self.value {
            Value::Table(map) => Ok(Obj {
                path: self.path,
                map,
            }),
            _ => self.fail("expected a table"),
        }
    }

    fn string(self) -> Result<String> {
        match self.value {
            Value::String(s) => Ok(s),
            _ => self.fail("expected a string"),
        }
    }

    fn text(self) -> Result<String> {
        match self.value {
            Value::String(s) => Ok(s),
            value @ (Value::Integer(_) | Value::Float(_) | Value::Boolean(_)) => {
                Ok(value.to_string())
            }
            _ => self.fail("expected a string, a number or a boolean"),
        }
    }

    fn boolean(self) -> Result<bool> {
        match self.value {
            Value::Boolean(b) => Ok(b),
            _ => self.fail("expected true or false"),
        }
    }

    fn int<T: TryFrom<i64>>(self, accept: impl Fn(&T) -> bool, expected: &str) -> Result<T> {
        match self.value.as_integer().map(T::try_from) {
            Some(Ok(v)) if accept(&v) => Ok(v),
            _ => self.fail(expected),
        }
    }

    fn count(self) -> Result<u32> {
        self.int(|_| true, "expected a whole number of at least 0")
    }

    fn positive(self) -> Result<u32> {
        self.int(|v| *v > 0, "expected a whole number of at least 1")
    }

    fn port(self) -> Result<u16> {
        self.int(|v| *v > 0, "expected a port number from 1 to 65535")
    }

    fn float(self, accept: impl Fn(f64) -> bool, expected: &str) -> Result<f64> {
        let number = match self.value {
            Value::Float(f) => Some(f),
            Value::Integer(i) => Some(i as f64),
            _ => None,
        };
        match number {
            Some(v) if v.is_finite() && accept(v) => Ok(v),
            _ => self.fail(expected),
        }
    }

    fn fraction(self) -> Result<f64> {
        self.float(
            |v| v > 0.0 && v <= 1.0,
            "expected a fraction above 0 and at most 1",
        )
    }

    fn duration(self) -> Result<Duration> {
        self.value
            .as_str()
            .and_then(parse_duration)
            .map_or_else(|| self.fail(DURATION), Ok)
    }

    fn size(self) -> Result<ByteSize> {
        self.value
            .as_str()
            .and_then(ByteSize::parse)
            .map_or_else(|| self.fail(SIZE), Ok)
    }

    fn keyword<K: Keyword>(self) -> Result<K> {
        self.value
            .as_str()
            .and_then(K::from_keyword)
            .map_or_else(|| self.fail(format!("expected {}", choices::<K>())), Ok)
    }

    fn name(self) -> Result<String> {
        match self.value.as_str() {
            Some(s) if (NAME.0)(s) => Ok(s.to_owned()),
            Some(_) => self.fail(NAME.1),
            None => self.fail("expected a string"),
        }
    }

    fn id<T: TryFrom<String, Error: Display>>(self) -> Result<T> {
        let path = self.path.clone();
        T::try_from(self.string()?).map_err(|e| Error::field(path, e.to_string()))
    }

    fn list<T>(self, f: impl Fn(Node) -> Result<T>) -> Result<Vec<T>> {
        match self.value {
            Value::Array(items) => items
                .into_iter()
                .enumerate()
                .map(|(i, value)| {
                    f(Node {
                        path: format!("{}[{i}]", self.path),
                        value,
                    })
                })
                .collect(),
            _ => self.fail("expected an array"),
        }
    }

    fn strings(self) -> Result<Vec<String>> {
        self.list(Node::string)
    }

    fn keyed<T>(self, rule: Rule, f: impl Fn(Node) -> Result<T>) -> Result<BTreeMap<String, T>> {
        let obj = self.obj()?;
        obj.map
            .into_iter()
            .map(|(key, value)| {
                let path = join(&obj.path, &key);
                if !(rule.0)(&key) {
                    return Err(Error::field(path, rule.1));
                }
                Ok((key, f(Node { path, value })?))
            })
            .collect()
    }
}

fn choices<K: Keyword>() -> String {
    let quoted: Vec<String> = K::ALL.iter().map(|k| format!("{:?}", k.as_str())).collect();
    match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => quoted.concat(),
    }
}

struct Obj {
    path: String,
    map: Table,
}

impl Obj {
    fn take(&mut self, key: &str) -> Option<Node> {
        self.map.remove(key).map(|value| Node {
            path: join(&self.path, key),
            value,
        })
    }

    fn opt<T>(&mut self, key: &str, f: impl FnOnce(Node) -> Result<T>) -> Result<Option<T>> {
        self.take(key).map(f).transpose()
    }

    fn req<T>(&mut self, key: &str, f: impl FnOnce(Node) -> Result<T>) -> Result<T> {
        match self.take(key) {
            Some(node) => f(node),
            None => Err(Error::field(join(&self.path, key), "missing")),
        }
    }

    fn list<T>(&mut self, key: &str, f: impl Fn(Node) -> Result<T>) -> Result<Vec<T>> {
        Ok(self.opt(key, |n| n.list(f))?.unwrap_or_default())
    }

    fn named<T>(
        &mut self,
        key: &str,
        f: impl Fn(Node) -> Result<T>,
    ) -> Result<BTreeMap<String, T>> {
        Ok(self.opt(key, |n| n.keyed(NAME, f))?.unwrap_or_default())
    }

    fn done<T>(self, value: T) -> Result<T> {
        match self.map.keys().next() {
            Some(key) => Err(Error::field(join(&self.path, key), "unknown key")),
            None => Ok(value),
        }
    }
}

fn app(node: Node) -> Result<App> {
    let mut o = node.obj()?;
    let app = App {
        name: o.req("name", Node::id)?,
        level: o.opt("level", Node::id)?,
        cells: o.list("cells", Node::id)?,
    };
    o.done(app)
}

fn component(node: Node) -> Result<Component> {
    let mut o = node.obj()?;
    let component = Component {
        image: o.req("image", Node::string)?,
        entrypoint: o.list("entrypoint", Node::string)?,
        command: o.list("command", Node::string)?,
        env: o
            .opt("env", |n| n.keyed(ENV, Node::text))?
            .unwrap_or_default(),
        secrets: o.list("secrets", Node::name)?,
        ports: o.named("ports", port)?,
        health: o.opt("health", health)?,
        resources: o.opt("resources", resources)?.unwrap_or_default(),
        public: o.opt("public", public)?,
        drain: o.opt("drain", Node::duration)?,
        scale: o.opt("scale", scale)?,
        migrations: o.opt("migrations", migrations)?,
        volumes: o.list("volumes", volume)?,
        depends_on: o.list("depends_on", Node::name)?,
        unit: o.opt("unit", unit)?,
    };
    o.done(component)
}

fn port(node: Node) -> Result<Port> {
    match node.value {
        Value::Integer(_) => Ok(Port::http(node.port()?)),
        Value::Table(_) => {
            let mut o = node.obj()?;
            let port = Port {
                port: o.req("port", Node::port)?,
                protocol: o.opt("protocol", Node::keyword)?.unwrap_or_default(),
            };
            o.done(port)
        }
        _ => node.fail("expected a port number or a table with port and protocol"),
    }
}

fn health(node: Node) -> Result<Health> {
    let path = node.path.clone();
    let mut o = node.obj()?;
    let http = o.opt("http", Node::string)?;
    let tcp = o.opt("tcp", Node::name)?;
    let command = o.opt("command", Node::strings)?;
    let port = o.opt("port", Node::name)?;
    let interval = o.opt("interval", Node::duration)?;
    let timeout = o.opt("timeout", Node::duration)?;
    let start_period = o.opt("start_period", Node::duration)?;
    let check = match (http, tcp, command) {
        (Some(path), None, None) => HealthCheck::Http { path, port },
        _ if port.is_some() => {
            return Err(Error::field(
                join(&path, "port"),
                "only valid with an http check",
            ));
        }
        (None, Some(name), None) => HealthCheck::Tcp { port: name },
        (None, None, Some(command)) => HealthCheck::Command(command),
        _ => {
            return Err(Error::field(
                path,
                "set exactly one of http, tcp or command",
            ));
        }
    };
    o.done(Health {
        check,
        interval,
        timeout,
        start_period,
    })
}

fn resources(node: Node) -> Result<Resources> {
    let mut o = node.obj()?;
    let resources = Resources {
        cpu: o.opt("cpu", |n| {
            n.float(|v| v > 0.0, "expected a positive number of CPUs")
        })?,
        memory: o.opt("memory", Node::size)?,
    };
    o.done(resources)
}

fn public(node: Node) -> Result<Public> {
    let mut o = node.obj()?;
    let public = Public {
        domain: o.req("domain", Node::string)?,
        port: o.req("port", Node::name)?,
    };
    o.done(public)
}

fn scale(node: Node) -> Result<Scale> {
    let mut o = node.obj()?;
    let min = o.opt("min", Node::count)?.unwrap_or(1);
    let scale = Scale {
        min,
        max: o.opt("max", Node::count)?.unwrap_or(min.max(1)),
        cpu_above: o.opt("cpu_above", Node::fraction)?,
        memory_above: o.opt("memory_above", Node::fraction)?,
        latency_above_ms: o.opt("latency_above_ms", Node::positive)?,
        cells: o.list("cells", Node::id)?,
        database: o.opt("database", Node::keyword)?,
    };
    o.done(scale)
}

fn migrations(node: Node) -> Result<Migrations> {
    let mut o = node.obj()?;
    let migrations = Migrations {
        command: o.req("command", Node::strings)?,
        compatible: o.opt("compatible", Node::boolean)?.unwrap_or(false),
    };
    o.done(migrations)
}

fn volume(node: Node) -> Result<Volume> {
    let mut o = node.obj()?;
    let volume = Volume {
        name: o.req("name", Node::name)?,
        path: o.req("path", Node::string)?,
        kind: o.opt("kind", Node::keyword)?.unwrap_or_default(),
    };
    o.done(volume)
}

fn unit(node: Node) -> Result<Unit> {
    let mut o = node.obj()?;
    let unit = Unit {
        kind: o.req("kind", Node::name)?,
        key: o.req("key", Node::string)?,
    };
    o.done(unit)
}

fn database(node: Node) -> Result<Database> {
    let mut o = node.obj()?;
    let database = Database {
        kind: o.opt("kind", Node::keyword)?.unwrap_or_default(),
        size: o.opt("size", Node::size)?,
    };
    o.done(database)
}

fn bucket(node: Node) -> Result<Bucket> {
    let mut o = node.obj()?;
    let bucket = Bucket {
        kind: o.opt("kind", Node::keyword)?.unwrap_or_default(),
    };
    o.done(bucket)
}

fn cache(node: Node) -> Result<Cache> {
    let mut o = node.obj()?;
    let cache = Cache {
        kind: o.opt("kind", Node::keyword)?.unwrap_or_default(),
    };
    o.done(cache)
}

fn queue(node: Node) -> Result<Queue> {
    let mut o = node.obj()?;
    let queue = Queue {
        kind: o.opt("kind", Node::keyword)?.unwrap_or_default(),
        replicas: o.opt("replicas", Node::positive)?.unwrap_or(3),
    };
    o.done(queue)
}

fn secret(node: Node) -> Result<Secret> {
    let mut o = node.obj()?;
    let secret = Secret {
        shared: o.opt("shared", Node::boolean)?.unwrap_or(false),
    };
    o.done(secret)
}
