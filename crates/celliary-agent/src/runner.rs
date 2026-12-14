use async_trait::async_trait;
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use celliary_duty::{RunError, Runner, Running, UnitSpec};

pub struct PodmanRunner {
    pub unit_dir: PathBuf,
}

impl PodmanRunner {
    pub fn new(unit_dir: impl Into<PathBuf>) -> Self {
        Self {
            unit_dir: unit_dir.into(),
        }
    }
}

#[derive(Deserialize)]
struct PsRow {
    #[serde(rename = "Names", default)]
    names: Vec<String>,
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Status", default)]
    status: String,
}

pub fn parse_ps(json: &str) -> Vec<Running> {
    let rows: Vec<PsRow> = serde_json::from_str(json).unwrap_or_default();
    rows.into_iter()
        .filter_map(|r| {
            let name = r.names.into_iter().next()?;
            let healthy = if r.status.contains("(healthy)") {
                Some(true)
            } else if r.status.contains("(unhealthy)") {
                Some(false)
            } else {
                None
            };
            Some(Running {
                name,
                labels: r.labels.unwrap_or_default(),
                up: r.state == "running",
                healthy,
            })
        })
        .collect()
}

pub fn host_paths(unit: &str) -> Vec<PathBuf> {
    unit.lines()
        .filter_map(|l| l.trim().strip_prefix("Volume="))
        .filter_map(|v| v.split(':').next())
        .filter(|src| src.starts_with('/'))
        .map(PathBuf::from)
        .collect()
}

fn compatible_unit(unit: &str) -> String {
    let mut result = String::with_capacity(unit.len());
    for line in unit.split_inclusive('\n') {
        if let Some(value) = line.strip_prefix("Entrypoint=") {
            let argument = format!("--entrypoint={}", value.trim_end());
            result.push_str("PodmanArgs=");
            result.push_str(&serde_json::to_string(&argument).expect("string serializes"));
            result.push('\n');
        } else {
            result.push_str(line);
        }
    }
    result
}

async fn run(program: &str, args: &[&str]) -> Result<String, RunError> {
    let out = tokio::process::Command::new(program)
        .args(args)
        .output()
        .await?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(RunError::Command {
            program: program.to_string(),
            message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }
}

#[async_trait]
impl Runner for PodmanRunner {
    async fn running(&self) -> Result<Vec<Running>, RunError> {
        let out = run("podman", &["ps", "--all", "--format", "json"]).await?;
        Ok(parse_ps(&out)
            .into_iter()
            .filter(|r| r.labels.keys().any(|k| k.starts_with("celliary.")))
            .collect())
    }

    async fn start(&self, spec: &UnitSpec) -> Result<(), RunError> {
        for dir in host_paths(&spec.unit) {
            if !dir.exists() {
                tokio::fs::create_dir_all(&dir).await?;
            }
        }
        let path = self.unit_dir.join(format!("{}.container", spec.name));
        self.write(&path, &compatible_unit(&spec.unit)).await?;
        run("systemctl", &["daemon-reload"]).await?;
        run("systemctl", &["start", &format!("{}.service", spec.name)]).await?;
        Ok(())
    }

    async fn stop(&self, name: &str) -> Result<(), RunError> {
        let _ = run("systemctl", &["stop", &format!("{name}.service")]).await;
        let path = self.unit_dir.join(format!("{name}.container"));
        if path.exists() {
            tokio::fs::remove_file(&path).await?;
        }
        run("systemctl", &["daemon-reload"]).await?;
        Ok(())
    }

    async fn exec(&self, program: &str, args: &[&str]) -> Result<String, RunError> {
        run(program, args).await
    }

    async fn write(&self, path: &Path, content: &str) -> Result<(), RunError> {
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let tmp = path.with_extension("celliary-tmp");
        tokio::fs::write(&tmp, content).await?;
        tokio::fs::rename(&tmp, path).await?;
        Ok(())
    }
}

pub type ExecHook = Arc<dyn Fn(&str, &[&str]) -> Result<String, String> + Send + Sync>;

#[derive(Default)]
pub struct MemoryRunner {
    pub units: Mutex<BTreeMap<String, (UnitSpec, bool)>>,
    pub files: Mutex<BTreeMap<PathBuf, String>>,
    pub commands: Mutex<Vec<String>>,
    pub failing_versions: Mutex<BTreeSet<String>>,
    pub hook: Mutex<Option<ExecHook>>,
}

impl MemoryRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail_version(&self, version: &str) {
        self.failing_versions.lock().insert(version.to_string());
    }

    pub fn set_hook(&self, hook: ExecHook) {
        *self.hook.lock() = Some(hook);
    }

    pub fn names(&self) -> Vec<String> {
        self.units.lock().keys().cloned().collect()
    }
}

#[async_trait]
impl Runner for MemoryRunner {
    async fn running(&self) -> Result<Vec<Running>, RunError> {
        let failing = self.failing_versions.lock().clone();
        Ok(self
            .units
            .lock()
            .values()
            .map(|(spec, up)| {
                let bad = spec
                    .labels
                    .get("celliary.version")
                    .is_some_and(|v| failing.contains(v));
                Running {
                    name: spec.name.clone(),
                    labels: spec.labels.clone(),
                    up: *up,
                    healthy: Some(*up && !bad),
                }
            })
            .collect())
    }

    async fn start(&self, spec: &UnitSpec) -> Result<(), RunError> {
        self.units
            .lock()
            .insert(spec.name.clone(), (spec.clone(), true));
        Ok(())
    }

    async fn stop(&self, name: &str) -> Result<(), RunError> {
        self.units.lock().remove(name);
        Ok(())
    }

    async fn exec(&self, program: &str, args: &[&str]) -> Result<String, RunError> {
        self.commands.lock().push(
            std::iter::once(program)
                .chain(args.iter().copied())
                .collect::<Vec<_>>()
                .join(" "),
        );
        let hook = self.hook.lock().clone();
        match hook {
            Some(h) => h(program, args).map_err(|message| RunError::Command {
                program: program.to_string(),
                message,
            }),
            None => Ok(String::new()),
        }
    }

    async fn write(&self, path: &Path, content: &str) -> Result<(), RunError> {
        self.files
            .lock()
            .insert(path.to_path_buf(), content.to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn quadlet_supports_entrypoints_on_podman_four_and_five() {
        let original = "[Container]\nEntrypoint=/usr/local/bin/etcd\nExec=--name=a\n";
        assert_eq!(
            super::compatible_unit(original),
            "[Container]\nPodmanArgs=\"--entrypoint=/usr/local/bin/etcd\"\nExec=--name=a\n"
        );
        let app = "[Container]\nEntrypoint=[\"/bin/echo\",\"hello world\"]\nPodmanArgs=--cpus=1\n";
        let result = super::compatible_unit(app);
        assert!(result.contains(r#"PodmanArgs="--entrypoint=[\"/bin/echo\",\"hello world\"]""#));
        assert!(result.contains("PodmanArgs=--cpus=1"));
        assert_eq!(super::compatible_unit(&result), result);
    }

    use super::*;

    #[test]
    fn podman_ps_rows_become_instances() {
        let json = r#"[
          {"Names":["celliary-prod-shop-web-s0-a"],"Labels":{"celliary.app":"shop","celliary.version":"2"},"State":"running","Status":"Up 3 minutes (healthy)"},
          {"Names":["celliary-prod-shop-web-s0-b"],"Labels":{"celliary.app":"shop"},"State":"exited","Status":"Exited (1) 2 seconds ago"},
          {"Names":[],"State":"running"}
        ]"#;
        let rows = parse_ps(json);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].healthy, Some(true));
        assert_eq!(rows[0].label("version"), Some("2"));
        assert!(!rows[1].up);
        assert_eq!(rows[1].healthy, None);
        assert!(parse_ps("not json").is_empty());
    }

    #[test]
    fn host_folders_of_bind_mounts_are_found() {
        let unit = "[Container]
Volume=/var/lib/celliary/services/etcd/data:/var/lib/etcd:Z
Volume=celliary-greptime-meta:/data
Volume=/d/net/ziti/router:/ziti-router:Z,U
";
        assert_eq!(
            host_paths(unit),
            [
                PathBuf::from("/var/lib/celliary/services/etcd/data"),
                PathBuf::from("/d/net/ziti/router")
            ]
        );
    }
}
