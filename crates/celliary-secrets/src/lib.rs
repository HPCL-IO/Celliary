pub mod acme;
pub mod apps;
pub mod bao;
pub mod certs;
pub mod dns;
pub mod duty;
pub mod edge;
pub mod issue;
pub mod names;
pub mod rotate;
pub mod seal;
pub mod store;
pub mod vault;

use celliary_duty::Duty;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

pub use duty::SecretsDuty;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub openbao_image: String,
    pub openbao: vault::OpenBaoPorts,
    pub acme_directory: String,
    pub acme_root: Option<PathBuf>,
    pub acme_contact: Option<String>,
    pub cloudflare_api: String,
    pub edge: edge::EdgeSettings,
    pub dns_image: String,
    pub dns_port: u16,
    pub agent_port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            openbao_image: "docker.io/openbao/openbao:2.4.4".into(),
            openbao: vault::OpenBaoPorts::default(),
            acme_directory: acme::AcmeSettings::default().directory,
            acme_root: None,
            acme_contact: None,
            cloudflare_api: "https://api.cloudflare.com/client/v4".into(),
            edge: edge::EdgeSettings::default(),
            dns_image: "docker.io/hickorydns/hickory-dns:0.26.4".into(),
            dns_port: 53,
            agent_port: 7401,
        }
    }
}

pub fn duties(cfg: &Config) -> Vec<Arc<dyn Duty>> {
    vec![Arc::new(SecretsDuty::new(cfg.clone()))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_has_defaults_and_ignores_unknown_fields() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c, Config::default());
        let c: Config =
            serde_json::from_str(r#"{"openbao":{"api":18200},"edge":{"https_port":8443}}"#)
                .unwrap();
        assert_eq!(c.openbao.api, 18200);
        assert_eq!(c.openbao.local, 8210);
        assert_eq!(c.edge.https_port, 8443);
        assert_eq!(
            serde_json::from_str::<Config>(r#"{"nope":1}"#).unwrap(),
            Config::default()
        );
        assert_eq!(duties(&c).len(), 1);
    }
}
