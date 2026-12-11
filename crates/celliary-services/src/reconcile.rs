use crate::naming::DUTY;
use celliary_duty::{Runner, Running, UnitSpec};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub started: Vec<String>,
    pub stopped: Vec<String>,
    pub errors: Vec<String>,
    pub running: BTreeMap<String, Running>,
}

pub async fn reconcile(
    runner: &dyn Runner,
    wanted: &[UnitSpec],
    keep: &BTreeSet<String>,
) -> Outcome {
    let mut out = Outcome::default();
    let listed = match runner.running().await {
        Ok(r) => r,
        Err(e) => {
            out.errors.push(format!("cannot list containers: {e}"));
            return out;
        }
    };
    let ours: BTreeMap<String, Running> = listed
        .into_iter()
        .filter(|r| r.label("system") == Some(DUTY))
        .map(|r| (r.name.clone(), r))
        .collect();
    for spec in wanted {
        let current = ours.get(&spec.name);
        let same = current.is_some_and(|r| {
            r.up && r.labels.get("celliary.hash") == spec.labels.get("celliary.hash")
        });
        if same {
            continue;
        }
        if current.is_some()
            && let Err(e) = runner.stop(&spec.name).await
        {
            out.errors.push(format!("cannot stop {}: {e}", spec.name));
            continue;
        }
        match runner.start(spec).await {
            Ok(()) => out.started.push(spec.name.clone()),
            Err(e) => out.errors.push(format!("cannot start {}: {e}", spec.name)),
        }
    }
    for name in ours.keys() {
        if wanted.iter().any(|w| &w.name == name) || keep.contains(name) {
            continue;
        }
        match runner.stop(name).await {
            Ok(()) => out.stopped.push(name.clone()),
            Err(e) => out.errors.push(format!("cannot stop {name}: {e}")),
        }
    }
    if let Ok(after) = runner.running().await {
        out.running = after
            .into_iter()
            .filter(|r| r.label("system") == Some(DUTY))
            .map(|r| (r.name.clone(), r))
            .collect();
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use async_trait::async_trait;
    use celliary_duty::RunError;
    use parking_lot::Mutex;
    use std::path::{Path, PathBuf};

    #[derive(Default)]
    pub struct TestRunner {
        pub units: Mutex<BTreeMap<String, UnitSpec>>,
        pub foreign: Mutex<Vec<Running>>,
        pub files: Mutex<BTreeMap<PathBuf, String>>,
        pub commands: Mutex<Vec<String>>,
        pub starts: Mutex<u32>,
    }

    #[async_trait]
    impl Runner for TestRunner {
        async fn running(&self) -> Result<Vec<Running>, RunError> {
            let mut out: Vec<Running> = self
                .units
                .lock()
                .values()
                .map(|s| Running {
                    name: s.name.clone(),
                    labels: s.labels.clone(),
                    up: true,
                    healthy: Some(true),
                })
                .collect();
            out.extend(self.foreign.lock().iter().cloned());
            Ok(out)
        }

        async fn start(&self, spec: &UnitSpec) -> Result<(), RunError> {
            *self.starts.lock() += 1;
            self.units.lock().insert(spec.name.clone(), spec.clone());
            Ok(())
        }

        async fn stop(&self, name: &str) -> Result<(), RunError> {
            self.units.lock().remove(name);
            Ok(())
        }

        async fn exec(&self, program: &str, args: &[&str]) -> Result<String, RunError> {
            self.commands
                .lock()
                .push(format!("{program} {}", args.join(" ")));
            Ok(String::new())
        }

        async fn write(&self, path: &Path, content: &str) -> Result<(), RunError> {
            self.files
                .lock()
                .insert(path.to_path_buf(), content.to_string());
            Ok(())
        }
    }

    fn spec(name: &str, hash: &str) -> UnitSpec {
        let mut labels = celliary_duty::system_labels(DUTY, name);
        labels.insert("celliary.hash".into(), hash.into());
        UnitSpec {
            name: name.into(),
            unit: format!("unit {hash}"),
            labels,
        }
    }

    #[tokio::test]
    async fn unchanged_units_are_left_alone_and_changed_ones_restart() {
        let r = TestRunner::default();
        r.foreign.lock().push(Running {
            name: "celliary-prod-shop-web-s0-a".into(),
            labels: BTreeMap::from([("celliary.app".into(), "shop".into())]),
            up: true,
            healthy: Some(true),
        });
        let keep = BTreeSet::new();
        let o = reconcile(&r, &[spec("a", "1"), spec("b", "1")], &keep).await;
        assert_eq!(o.started.len(), 2);
        assert_eq!(o.running.len(), 2);
        let o = reconcile(&r, &[spec("a", "1"), spec("b", "2")], &keep).await;
        assert_eq!(o.started, vec!["b".to_string()]);
        let o = reconcile(&r, &[spec("b", "2")], &BTreeSet::from(["x".to_string()])).await;
        assert_eq!(o.stopped, vec!["a".to_string()]);
        assert_eq!(*r.starts.lock(), 3);
        let o = reconcile(&r, &[], &BTreeSet::from(["b".to_string()])).await;
        assert!(o.stopped.is_empty());
        assert_eq!(r.foreign.lock().len(), 1);
    }
}
