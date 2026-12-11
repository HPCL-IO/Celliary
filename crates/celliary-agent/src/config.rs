use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_AGENT_PORT: u16 = 7401;
pub const DEFAULT_PANEL_PORT: u16 = 7400;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerKind {
    Podman,
    Memory,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentConfig {
    pub server: String,
    pub cell: String,
    pub anchor: String,
    pub key_file: PathBuf,
    pub data_dir: PathBuf,
    #[serde(default = "default_agent_listen")]
    pub listen: String,
    #[serde(default)]
    pub panel_listen: Option<String>,
    #[serde(default)]
    pub ui_dir: Option<PathBuf>,
    #[serde(default)]
    pub bootstrap: Vec<String>,
    #[serde(default)]
    pub etcd: Vec<String>,
    #[serde(default)]
    pub greptime: Option<String>,
    #[serde(default = "default_runner")]
    pub runner: RunnerKind,
    #[serde(default = "default_unit_dir")]
    pub unit_dir: PathBuf,
    #[serde(default)]
    pub apply_firewall: bool,
    #[serde(default)]
    pub repair_clock: bool,
    #[serde(default)]
    pub no_resource_limits: bool,
    #[serde(default)]
    pub passkeys: celliary_panel::auth::PasskeySettings,
    #[serde(default)]
    pub timing: Timing,
    #[serde(default)]
    pub net: celliary_net::duty::Config,
    #[serde(default)]
    pub secrets: celliary_secrets::Config,
    #[serde(default)]
    pub services: celliary_services::Config,
    #[serde(default)]
    pub ops: celliary_ops::Config,
    #[serde(default)]
    pub sdk: celliary_sdk::duty::Config,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Timing {
    pub gossip_ms: u64,
    pub probe_ms: u64,
    pub control_ms: u64,
    pub apply_ms: u64,
    pub request_timeout_ms: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            gossip_ms: 2_000,
            probe_ms: 10_000,
            control_ms: 5_000,
            apply_ms: 5_000,
            request_timeout_ms: 5_000,
        }
    }
}

fn default_agent_listen() -> String {
    format!("0.0.0.0:{DEFAULT_AGENT_PORT}")
}

fn default_runner() -> RunnerKind {
    RunnerKind::Podman
}

fn default_unit_dir() -> PathBuf {
    PathBuf::from("/etc/containers/systemd")
}

impl AgentConfig {
    pub fn defaults() -> Self {
        Self {
            server: String::new(),
            cell: String::new(),
            anchor: String::new(),
            key_file: PathBuf::new(),
            data_dir: PathBuf::new(),
            listen: default_agent_listen(),
            panel_listen: None,
            ui_dir: None,
            bootstrap: Vec::new(),
            etcd: Vec::new(),
            greptime: None,
            runner: default_runner(),
            unit_dir: default_unit_dir(),
            apply_firewall: false,
            repair_clock: false,
            no_resource_limits: false,
            passkeys: Default::default(),
            timing: Timing::default(),
            net: Default::default(),
            secrets: Default::default(),
            services: Default::default(),
            ops: Default::default(),
            sdk: Default::default(),
        }
    }

    pub fn from_toml(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn from_toml_checked(text: &str) -> Result<(Self, Vec<String>), String> {
        let cfg: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        let given: toml::Value = toml::from_str(text).map_err(|e| e.to_string())?;
        let known = toml::Value::try_from(&cfg).map_err(|e| e.to_string())?;
        let mut unknown = Vec::new();
        unknown_keys(&given, &known, "", &mut unknown);
        Ok((cfg, unknown))
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config serializes")
    }
}

fn unknown_keys(given: &toml::Value, known: &toml::Value, prefix: &str, out: &mut Vec<String>) {
    match (given, known) {
        (toml::Value::Table(g), toml::Value::Table(k)) => {
            for (key, value) in g {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                match k.get(key) {
                    Some(inner) => unknown_keys(value, inner, &path, out),
                    None => out.push(path),
                }
            }
        }
        (toml::Value::Array(g), toml::Value::Array(k)) => {
            for (i, (a, b)) in g.iter().zip(k.iter()).enumerate() {
                unknown_keys(a, b, &format!("{prefix}[{i}]"), out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_config_gets_defaults_and_round_trips() {
        let text = r#"
server = "madrid-a-1"
cell = "madrid"
anchor = "AAAA"
key_file = "/var/lib/celliary/node.key"
data_dir = "/var/lib/celliary"
bootstrap = ["10.0.0.2"]
"#;
        let c = AgentConfig::from_toml(text).unwrap();
        assert_eq!(c.listen, "0.0.0.0:7401");
        assert_eq!(c.runner, RunnerKind::Podman);
        assert_eq!(c.timing.probe_ms, 10_000);
        assert_eq!(AgentConfig::from_toml(&c.to_toml()).unwrap(), c);
        let (newer, unknown) = AgentConfig::from_toml_checked(&format!(
            "listen_on = \"x\"\n{text}\n[services]\nfuture_switch = true\n\n[timing]\nprobe_ms = 5000\n"
        ))
        .unwrap();
        assert_eq!(newer.timing.probe_ms, 5000);
        assert_eq!(unknown, ["listen_on", "services.future_switch"]);
        assert!(AgentConfig::from_toml_checked(text).unwrap().1.is_empty());
        assert!(
            AgentConfig::from_toml_checked(&c.to_toml())
                .unwrap()
                .1
                .is_empty()
        );
    }
}
