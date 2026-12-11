pub mod alerts;
pub mod ansible;
pub mod config;
pub mod message;
pub mod plan;
pub mod seal;
pub mod secrets;
pub mod sink;
pub mod upgrade;
pub mod waves;

pub use config::{AlertsConfig, AnsibleConfig, Config, UpgradeConfig};

use celliary_duty::Duty;
use std::collections::BTreeMap;
use std::sync::Arc;

pub fn ansible_vars(cfg: &Config) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "celliary_binary".to_string(),
            cfg.upgrade.binary.to_string_lossy().into_owned(),
        ),
        ("celliary_unit".to_string(), cfg.upgrade.unit.clone()),
    ])
}

pub fn duties(cfg: &Config) -> Vec<Arc<dyn Duty>> {
    vec![
        Arc::new(alerts::AlertsDuty::new(cfg.alerts.clone())),
        Arc::new(upgrade::UpgradeDuty::new(cfg.upgrade.clone())),
        Arc::new(ansible::AnsibleDuty::new(
            cfg.ansible.clone(),
            ansible_vars(cfg),
        )),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_config_round_trips_through_toml_and_json() {
        let cfg = Config::default();
        let json = serde_json::to_string(&cfg).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&json).unwrap(), cfg);
        let text = toml::to_string(&cfg).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), cfg);
        let mut custom = cfg.clone();
        custom.upgrade.target = Some("aarch64-unknown-linux-gnu".into());
        custom
            .ansible
            .vars
            .insert("celliary_journald_max_use".into(), "4G".into());
        let text = toml::to_string(&custom).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), custom);
        let empty: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, cfg);
        assert_eq!(
            serde_json::from_str::<Config>(r#"{"alert":{}}"#).unwrap(),
            cfg
        );
        let names: Vec<&str> = duties(&cfg).iter().map(|d| d.name()).collect();
        assert_eq!(names, ["ops-alerts", "ops-upgrade", "ops-ansible"]);
    }

    #[test]
    fn every_file_of_the_ansible_folder_is_shipped() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ansible");
        let mut found = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    found.push(
                        p.strip_prefix(&root)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }
        found.sort();
        let mut shipped: Vec<String> = ansible::BUNDLE.iter().map(|(p, _)| p.to_string()).collect();
        shipped.sort();
        assert_eq!(found, shipped);
    }
}
