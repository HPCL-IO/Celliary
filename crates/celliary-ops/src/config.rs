use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub alerts: AlertsConfig,
    pub upgrade: UpgradeConfig,
    pub ansible: AnsibleConfig,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsConfig {
    pub enabled: bool,
    pub telegram_api: String,
    pub twilio_api: String,
    pub timeout_ms: u64,
    pub retry_ms: u64,
    pub max_attempts: u32,
    pub max_age_ms: u64,
    pub escalate_after_ms: u64,
    pub drill_notice_ms: u64,
    pub drill_report_max_age_ms: u64,
    pub allow_plain_http: bool,
    pub secret_sync_ms: u64,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            telegram_api: "https://api.telegram.org".into(),
            twilio_api: "https://api.twilio.com".into(),
            timeout_ms: 10_000,
            retry_ms: 60_000,
            max_attempts: 3,
            max_age_ms: 3_600_000,
            escalate_after_ms: 600_000,
            drill_notice_ms: 86_400_000,
            drill_report_max_age_ms: 7 * 86_400_000,
            allow_plain_http: false,
            secret_sync_ms: 60_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpgradeConfig {
    pub enabled: bool,
    pub binary: PathBuf,
    pub unit: String,
    pub target: Option<String>,
    pub wave_size: usize,
    pub canary_ms: u64,
    pub wave_ms: u64,
    pub step_timeout_ms: u64,
    pub confirm_ms: u64,
    pub max_artifact_bytes: u64,
    pub download_timeout_ms: u64,
    pub require_systemd: bool,
    pub drain_ms: u64,
}

impl Default for UpgradeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            binary: PathBuf::from("/usr/local/bin/celliary"),
            unit: "celliary-agent.service".into(),
            target: None,
            wave_size: 2,
            canary_ms: 600_000,
            wave_ms: 300_000,
            step_timeout_ms: 900_000,
            confirm_ms: 1_200_000,
            max_artifact_bytes: 512 * 1024 * 1024,
            download_timeout_ms: 600_000,
            require_systemd: true,
            drain_ms: 30_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnsibleConfig {
    pub enabled: bool,
    pub dir: PathBuf,
    pub playbook: String,
    pub install: bool,
    pub interval_ms: u64,
    pub retry_ms: u64,
    pub timeout_ms: u64,
    pub require_systemd: bool,
    pub vars: BTreeMap<String, String>,
}

impl Default for AnsibleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: PathBuf::from("/var/lib/celliary/ansible"),
            playbook: "ansible-playbook".into(),
            install: true,
            interval_ms: 86_400_000,
            retry_ms: 3_600_000,
            timeout_ms: 3_600_000,
            require_systemd: true,
            vars: BTreeMap::new(),
        }
    }
}

pub fn under_systemd() -> bool {
    std::env::var_os("INVOCATION_ID").is_some_and(|v| !v.is_empty())
}
