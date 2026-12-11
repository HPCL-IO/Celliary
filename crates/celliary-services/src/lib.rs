pub mod backup;
pub mod config;
pub mod connect;
pub mod creds;
pub mod duty;
pub mod etcd;
pub mod greptime;
pub mod http;
pub mod iggy;
pub mod image;
pub mod naming;
pub mod offsite;
pub mod plan;
pub mod postgres;
pub mod quadlet;
pub mod reconcile;
pub mod rivet;
pub mod s3;
#[cfg(test)]
mod tests_duty;

use celliary_duty::Duty;
use std::sync::Arc;

pub use config::Config;
pub use duty::ServicesDuty;

pub fn duties(cfg: &Config) -> Vec<Arc<dyn Duty>> {
    if !cfg.enabled {
        return Vec::new();
    }
    vec![Arc::new(ServicesDuty::new(cfg.clone()))]
}
