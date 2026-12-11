use crate::units::ByteSize;
use celliary_core::{AppId, CellId, LevelId};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

pub trait Keyword: Copy + 'static {
    const ALL: &'static [Self];

    fn as_str(self) -> &'static str;

    fn from_keyword(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|k| k.as_str() == text)
    }
}

macro_rules! keyword {
    ($name:ident { $first:ident = $first_text:literal $(, $variant:ident = $text:literal)* $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        pub enum $name {
            #[default]
            $first,
            $($variant,)*
        }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self {
                    Self::$first => $first_text,
                    $(Self::$variant => $text,)*
                }
            }
        }

        impl Keyword for $name {
            const ALL: &'static [Self] = &[Self::$first $(, Self::$variant)*];

            fn as_str(self) -> &'static str {
                $name::as_str(self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

keyword!(Protocol { Http = "http", Tcp = "tcp", Udp = "udp" });
keyword!(VolumeKind { Local = "local", Bucket = "bucket" });
keyword!(DatabaseAccess { Home = "home", LocalRead = "local-read" });
keyword!(DatabaseKind { Postgresql = "postgresql" });
keyword!(BucketKind { S3 = "s3" });
keyword!(CacheKind { Rivet = "rivet" });
keyword!(QueueKind { Iggy = "iggy" });

#[derive(Debug, Clone, PartialEq)]
pub struct AppManifest {
    pub app: App,
    pub components: BTreeMap<String, Component>,
    pub databases: BTreeMap<String, Database>,
    pub buckets: BTreeMap<String, Bucket>,
    pub caches: BTreeMap<String, Cache>,
    pub queues: BTreeMap<String, Queue>,
    pub secrets: BTreeMap<String, Secret>,
}

impl AppManifest {
    pub fn new(name: AppId) -> Self {
        Self {
            app: App {
                name,
                level: None,
                cells: Vec::new(),
            },
            components: BTreeMap::new(),
            databases: BTreeMap::new(),
            buckets: BTreeMap::new(),
            caches: BTreeMap::new(),
            queues: BTreeMap::new(),
            secrets: BTreeMap::new(),
        }
    }
}

impl std::str::FromStr for AppManifest {
    type Err = crate::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        crate::parse(text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub name: AppId,
    pub level: Option<LevelId>,
    pub cells: Vec<CellId>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Component {
    pub image: String,
    pub entrypoint: Vec<String>,
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub secrets: Vec<String>,
    pub ports: BTreeMap<String, Port>,
    pub health: Option<Health>,
    pub resources: Resources,
    pub public: Option<Public>,
    pub drain: Option<Duration>,
    pub scale: Option<Scale>,
    pub migrations: Option<Migrations>,
    pub volumes: Vec<Volume>,
    pub depends_on: Vec<String>,
    pub unit: Option<Unit>,
}

impl Component {
    pub fn health_port(&self) -> Option<(&str, &Port)> {
        let named = |name: &str| self.ports.get_key_value(name).map(|(k, p)| (k.as_str(), p));
        match &self.health.as_ref()?.check {
            HealthCheck::Http {
                port: Some(port), ..
            }
            | HealthCheck::Tcp { port } => named(port),
            HealthCheck::Http { port: None, .. } => self
                .ports
                .iter()
                .find(|(_, p)| p.protocol == Protocol::Http)
                .map(|(k, p)| (k.as_str(), p)),
            HealthCheck::Command(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Port {
    pub port: u16,
    pub protocol: Protocol,
}

impl Port {
    pub fn http(port: u16) -> Self {
        Self {
            port,
            protocol: Protocol::Http,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    pub check: HealthCheck,
    pub interval: Option<Duration>,
    pub timeout: Option<Duration>,
    pub start_period: Option<Duration>,
}

impl Health {
    pub fn new(check: HealthCheck) -> Self {
        Self {
            check,
            interval: None,
            timeout: None,
            start_period: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthCheck {
    Http { path: String, port: Option<String> },
    Tcp { port: String },
    Command(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Resources {
    pub cpu: Option<f64>,
    pub memory: Option<ByteSize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Public {
    pub domain: String,
    pub port: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scale {
    pub min: u32,
    pub max: u32,
    pub cpu_above: Option<f64>,
    pub memory_above: Option<f64>,
    pub latency_above_ms: Option<u32>,
    pub cells: Vec<CellId>,
    pub database: Option<DatabaseAccess>,
}

impl Default for Scale {
    fn default() -> Self {
        Self {
            min: 1,
            max: 1,
            cpu_above: None,
            memory_above: None,
            latency_above_ms: None,
            cells: Vec::new(),
            database: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migrations {
    pub command: Vec<String>,
    pub compatible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub name: String,
    pub path: String,
    pub kind: VolumeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub kind: String,
    pub key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Database {
    pub kind: DatabaseKind,
    pub size: Option<ByteSize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bucket {
    pub kind: BucketKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cache {
    pub kind: CacheKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Queue {
    pub kind: QueueKind,
    pub replicas: u32,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            kind: QueueKind::Iggy,
            replicas: 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Secret {
    pub shared: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ServiceKind {
    Postgres,
    S3,
    Cache,
    Queue,
    OpenBao,
}

pub fn services_requested(manifest: &AppManifest) -> BTreeSet<ServiceKind> {
    [
        (!manifest.databases.is_empty(), ServiceKind::Postgres),
        (!manifest.buckets.is_empty(), ServiceKind::S3),
        (!manifest.caches.is_empty(), ServiceKind::Cache),
        (!manifest.queues.is_empty(), ServiceKind::Queue),
        (true, ServiceKind::OpenBao),
    ]
    .into_iter()
    .filter_map(|(on, kind)| on.then_some(kind))
    .collect()
}
