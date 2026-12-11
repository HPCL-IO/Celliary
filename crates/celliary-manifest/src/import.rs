use crate::model::{AppManifest, Port, Protocol, Volume, VolumeKind};
use crate::text::sanitize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Imported {
    pub manifest: AppManifest,
    pub notes: Vec<String>,
}

pub(crate) struct FoundPort {
    pub name: Option<String>,
    pub port: u16,
    pub protocol: Protocol,
    pub assumed: bool,
}

impl FoundPort {
    pub(crate) fn from_spec(spec: &PortSpec) -> Self {
        Self {
            name: None,
            port: spec.port,
            protocol: if spec.udp {
                Protocol::Udp
            } else {
                Protocol::Http
            },
            assumed: !spec.udp,
        }
    }
}

pub(crate) struct PortSpec {
    pub port: u16,
    pub udp: bool,
    pub published: bool,
}

pub(crate) fn port_spec(spec: &str) -> Result<PortSpec, String> {
    let spec = spec.trim();
    let (body, protocol) = spec.rsplit_once('/').unwrap_or((spec, "tcp"));
    let udp = match protocol {
        "tcp" => false,
        "udp" => true,
        other => return Err(format!("port {spec}: protocol {other} is not supported")),
    };
    let (host, container) = match body.rsplit_once(':') {
        Some((host, container)) => (host, container),
        None => ("", body),
    };
    if container.contains('-') {
        return Err(format!("port range {spec} is not supported"));
    }
    let port = container
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| format!("port {spec} is not valid"))?;
    Ok(PortSpec {
        port,
        udp,
        published: !host.is_empty(),
    })
}

pub(crate) fn name_ports(found: Vec<FoundPort>) -> BTreeMap<String, Port> {
    let mut ports: BTreeMap<String, Port> = BTreeMap::new();
    for found in found {
        let udp = found.protocol == Protocol::Udp;
        if ports
            .values()
            .any(|p| p.port == found.port && (p.protocol == Protocol::Udp) == udp)
        {
            continue;
        }
        let base = found.protocol.as_str();
        let name = found
            .name
            .as_deref()
            .and_then(sanitize)
            .filter(|n| !ports.contains_key(n))
            .unwrap_or_else(|| {
                if ports.contains_key(base) {
                    format!("{base}-{}", found.port)
                } else {
                    base.to_owned()
                }
            });
        ports.insert(
            name,
            Port {
                port: found.port,
                protocol: found.protocol,
            },
        );
    }
    ports
}

pub(crate) fn assumed_http(found: &[FoundPort]) -> Option<String> {
    let mut ports: Vec<u16> = found.iter().filter(|f| f.assumed).map(|f| f.port).collect();
    ports.sort_unstable();
    ports.dedup();
    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
    (!ports.is_empty()).then(|| {
        format!(
            "port {} is taken as http; set protocol = \"tcp\" for a port that does not speak HTTP",
            ports.join(", ")
        )
    })
}

pub(crate) enum Mount {
    Named(String, String),
    Anonymous(String),
    Bind(String, String),
}

pub(crate) fn mount(spec: &str) -> Mount {
    let mut parts = spec.splitn(3, ':');
    let source = parts.next().unwrap_or_default().to_owned();
    match parts.next() {
        None => Mount::Anonymous(source),
        Some(path)
            if source.starts_with(['/', '.', '~', '%', '$']) || source.contains(['/', '\\']) =>
        {
            Mount::Bind(source, path.to_owned())
        }
        Some(path) => Mount::Named(
            source.trim_end_matches(".volume").to_owned(),
            path.to_owned(),
        ),
    }
}

pub(crate) fn add_mount(mount: Mount, volumes: &mut Vec<Volume>) -> Result<(), String> {
    let (name, path) = match mount {
        Mount::Named(name, path) => (sanitize(&name), path),
        Mount::Anonymous(path) => (sanitize(&path), path),
        Mount::Bind(source, path) => {
            return Err(format!(
                "bind mount {source} -> {path} is not imported; build the files into the image or use a named volume"
            ));
        }
    };
    match name {
        Some(name) if path.starts_with('/') => {
            if !volumes.iter().any(|v| v.path == path) {
                volumes.push(Volume {
                    name,
                    path,
                    kind: VolumeKind::Local,
                });
            }
            Ok(())
        }
        _ => Err(format!("volume at {path:?} is not imported")),
    }
}
