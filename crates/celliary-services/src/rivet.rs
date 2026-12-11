use crate::config::Config;
use crate::naming;
use crate::quadlet::Unit;

pub fn unit_name(key: &str) -> String {
    format!("rivet-{key}")
}

pub fn container(key: &str) -> String {
    naming::container(&[&unit_name(key)])
}

pub fn port(cfg: &Config, slot: u16) -> u16 {
    cfg.ports.rivet + slot
}

pub fn unit(cfg: &Config, key: &str, image: &str, slot: u16) -> Unit {
    Unit {
        name: container(key),
        unit: unit_name(key),
        description: format!("Celliary RIVET cache {key}"),
        image: image.to_string(),
        host_network: false,
        publish: vec![format!("{}:{}", port(cfg, slot), cfg.rivet_container_port)],
        stop_timeout_s: 30,
        ..Unit::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cache_publishes_its_slot_port() {
        let cfg = Config::default();
        let u = unit(&cfg, "madrid-prod", "localhost/rivet:0.2.0", 3).render();
        assert!(u.unit.contains("PublishPort=17503:6379"));
        assert!(u.unit.contains("Image=localhost/rivet:0.2.0"));
        assert!(!u.unit.contains("Network=host"));
    }
}
