use crate::placement::Demand;
use celliary_core::*;
use celliary_manifest::AppManifest;
use std::collections::BTreeMap;

pub const DEFAULT_CPU: f64 = 0.25;
pub const DEFAULT_MEMORY_MB: u64 = 256;

pub fn demands_of(level: &LevelId, manifest: &AppManifest) -> Vec<Demand> {
    let cells = manifest.app.cells.clone();
    manifest
        .components
        .iter()
        .map(|(name, c)| {
            let scale = c.scale.as_ref();
            Demand {
                level: level.clone(),
                app: manifest.app.name.clone(),
                component: name.clone(),
                cells: cells.clone(),
                extra_cells: scale.map(|s| s.cells.clone()).unwrap_or_default(),
                min: scale.map(|s| s.min).unwrap_or(1),
                max: scale.map(|s| s.max).unwrap_or(1),
                cpu: c.resources.cpu.unwrap_or(DEFAULT_CPU),
                memory_mb: c
                    .resources
                    .memory
                    .map(|m| m.bytes().div_ceil(1024 * 1024))
                    .unwrap_or(DEFAULT_MEMORY_MB),
                public: c.public.is_some(),
                cpu_above: scale.and_then(|s| s.cpu_above),
            }
        })
        .collect()
}

pub fn manifests(state: &CombState) -> BTreeMap<(LevelId, AppId), Result<AppManifest, String>> {
    let mut out = BTreeMap::new();
    for (level, apps) in &state.apps {
        for (app, info) in apps {
            out.insert(
                (level.clone(), app.clone()),
                celliary_manifest::parse(&info.manifest).map_err(|e| e.to_string()),
            );
        }
    }
    out
}

pub fn demands_from_state(state: &CombState) -> Vec<Demand> {
    manifests(state)
        .into_iter()
        .filter_map(|((level, _), m)| m.ok().map(|m| demands_of(&level, &m)))
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_example_becomes_demands() {
        let text = r#"
[app]
name = "crm"
level = "production"
cells = ["madrid"]

[component.web]
image = "registry.example/crm-web@sha256:0123"
ports = { http = 8080 }
resources = { cpu = 1.0, memory = "1GiB" }
public = { domain = "crm.example.org", port = "http" }

[component.web.scale]
min = 2
max = 10
cpu_above = 0.75
cells = ["madrid", "lisbon"]

[component.worker]
image = "registry.example/crm-worker@sha256:0456"
"#;
        let m = celliary_manifest::parse(text).unwrap();
        let d = demands_of(&LevelId::new("production").unwrap(), &m);
        let web = d.iter().find(|d| d.component == "web").unwrap();
        assert_eq!((web.min, web.max, web.memory_mb), (2, 10, 1024));
        assert_eq!(web.extra_cells.len(), 2);
        assert!(web.public);
        let worker = d.iter().find(|d| d.component == "worker").unwrap();
        assert_eq!((worker.min, worker.max, worker.cpu), (1, 1, DEFAULT_CPU));
    }
}
