use crate::config::{AnsibleConfig, under_systemd};
use crate::message::utc;
use async_trait::async_trait;
use celliary_core::*;
use celliary_duty::{Duty, DutyCtx, DutyError, DutyOutcome, NodeHandle};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const NAME: &str = "ops-ansible";

macro_rules! bundle {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../../../ansible/", $path)))),*]
    };
}

pub const BUNDLE: &[(&str, &str)] = bundle!(
    "site.yml",
    "roles/base/tasks/main.yml",
    "roles/chrony/tasks/main.yml",
    "roles/chrony/handlers/main.yml",
    "roles/ssh/tasks/main.yml",
    "roles/ssh/handlers/main.yml",
    "roles/sysctl/tasks/main.yml",
    "roles/journald/tasks/main.yml",
    "roles/journald/handlers/main.yml",
    "roles/updates/tasks/main.yml",
    "roles/celliary/tasks/main.yml",
    "roles/celliary/handlers/main.yml",
    "roles/celliary/templates/rollback.sh.j2",
    "roles/celliary/templates/celliary-rollback.service.j2",
    "roles/celliary/templates/rollback-dropin.conf.j2",
);

pub const VARS_FILE: &str = "celliary-vars.json";

pub fn bundle_hash(vars: &BTreeMap<String, String>) -> String {
    let mut h = Sha256::new();
    for (path, text) in BUNDLE {
        h.update(path.as_bytes());
        h.update([0]);
        h.update(text.as_bytes());
        h.update([0]);
    }
    h.update(serde_json::to_vec(vars).expect("vars serialize"));
    hex::encode(h.finalize())[..16].to_string()
}

pub fn write_bundle(dir: &Path, vars: &BTreeMap<String, String>) -> Result<(), String> {
    for (path, text) in BUNDLE {
        let file = dir.join(path);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        if std::fs::read_to_string(&file).ok().as_deref() != Some(*text) {
            std::fs::write(&file, text)
                .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        }
    }
    std::fs::write(
        dir.join(VARS_FILE),
        serde_json::to_vec_pretty(vars).expect("vars serialize"),
    )
    .map_err(|e| format!("cannot write the Ansible variables: {e}"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recap {
    pub ok: u32,
    pub changed: u32,
    pub unreachable: u32,
    pub failed: u32,
    pub skipped: u32,
    pub rescued: u32,
    pub ignored: u32,
}

impl Recap {
    pub fn line(&self) -> String {
        format!(
            "ok={} changed={} unreachable={} failed={} skipped={} rescued={} ignored={}",
            self.ok,
            self.changed,
            self.unreachable,
            self.failed,
            self.skipped,
            self.rescued,
            self.ignored
        )
    }
}

pub fn parse_recap(out: &str) -> Option<Recap> {
    let start = out.rfind("PLAY RECAP")?;
    let mut recap = Recap::default();
    let mut hosts = 0;
    for line in out[start..].lines().skip(1) {
        let Some((_, counts)) = line.split_once(" : ") else {
            if line.trim().is_empty() {
                continue;
            }
            break;
        };
        hosts += 1;
        for pair in counts.split_whitespace() {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let v: u32 = v.parse().unwrap_or(0);
            match k {
                "ok" => recap.ok += v,
                "changed" => recap.changed += v,
                "unreachable" => recap.unreachable += v,
                "failed" => recap.failed += v,
                "skipped" => recap.skipped += v,
                "rescued" => recap.rescued += v,
                "ignored" => recap.ignored += v,
                _ => {}
            }
        }
    }
    (hosts > 0).then_some(recap)
}

pub fn failures(out: &str) -> Vec<String> {
    let mut task = String::new();
    let mut list = Vec::new();
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("TASK [") {
            task = rest.split(']').next().unwrap_or("").to_string();
        } else if line.starts_with("fatal:") || line.contains("FAILED!") {
            let msg = line
                .split_once("\"msg\": \"")
                .map(|(_, m)| m.split('"').next().unwrap_or(""))
                .unwrap_or("");
            let text = if msg.is_empty() {
                task.clone()
            } else {
                format!("{task}: {msg}")
            };
            list.push(text.chars().take(240).collect());
        }
    }
    list
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRun {
    pub bundle: String,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub ok: bool,
    pub recap: Option<Recap>,
    pub error: Option<String>,
}

pub fn due(
    last: Option<&LastRun>,
    bundle: &str,
    now_ms: u64,
    cfg: &AnsibleConfig,
) -> Option<&'static str> {
    match last {
        None => Some("first start"),
        Some(l) if l.bundle != bundle => Some("the bundle changed"),
        Some(l) if !l.ok && now_ms.saturating_sub(l.finished_ms) >= cfg.retry_ms => {
            Some("retry after a failed run")
        }
        Some(l) if now_ms.saturating_sub(l.finished_ms) >= cfg.interval_ms => Some("daily run"),
        Some(_) => None,
    }
}

pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[async_trait]
pub trait Playbook: Send + Sync {
    async fn ensure(&self, cfg: &AnsibleConfig) -> Result<(), String>;
    async fn run(&self, cfg: &AnsibleConfig, dir: &Path) -> Result<Output, String>;
}

pub struct SystemPlaybook;

async fn command(
    program: &str,
    args: &[&str],
    dir: Option<&Path>,
    timeout_ms: u64,
) -> Result<Output, String> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .env("ANSIBLE_NOCOLOR", "1")
        .env("ANSIBLE_FORCE_COLOR", "0")
        .env("ANSIBLE_RETRY_FILES_ENABLED", "0")
        .env("ANSIBLE_LOCALHOST_WARNING", "0")
        .env("ANSIBLE_INVENTORY_UNPARSED_WARNING", "0")
        .env("ANSIBLE_STDOUT_CALLBACK", "default")
        .env("ANSIBLE_PYTHON_INTERPRETER", "auto_silent")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .kill_on_drop(true);
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    let out = tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output())
        .await
        .map_err(|_| format!("{program} did not finish in {} min", timeout_ms / 60_000))?
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    Ok(Output {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

#[async_trait]
impl Playbook for SystemPlaybook {
    async fn ensure(&self, cfg: &AnsibleConfig) -> Result<(), String> {
        if command(&cfg.playbook, &["--version"], None, 60_000)
            .await
            .is_ok_and(|o| o.code == 0)
        {
            return Ok(());
        }
        if !cfg.install {
            return Err(format!("{} is not installed", cfg.playbook));
        }
        if !Path::new("/etc/debian_version").exists() {
            return Err(format!(
                "{} is not installed and this is not Debian or Ubuntu",
                cfg.playbook
            ));
        }
        let up = command("apt-get", &["update"], None, 600_000).await?;
        if up.code != 0 {
            return Err(format!("apt-get update failed: {}", up.stderr.trim()));
        }
        let inst = command(
            "apt-get",
            &["install", "-y", "--no-install-recommends", "ansible-core"],
            None,
            1_200_000,
        )
        .await?;
        if inst.code != 0 {
            return Err(format!(
                "cannot install ansible-core: {}",
                inst.stderr.trim()
            ));
        }
        Ok(())
    }

    async fn run(&self, cfg: &AnsibleConfig, dir: &Path) -> Result<Output, String> {
        let vars = format!("@{}", dir.join(VARS_FILE).display());
        let site = dir.join("site.yml");
        command(
            &cfg.playbook,
            &[
                "-c",
                "local",
                "-i",
                "localhost,",
                "-e",
                &vars,
                &site.to_string_lossy(),
            ],
            Some(dir),
            cfg.timeout_ms,
        )
        .await
    }
}

#[derive(Default)]
struct State {
    loaded: bool,
    running: Option<(u64, &'static str)>,
    last: Option<LastRun>,
}

pub struct AnsibleDuty {
    cfg: AnsibleConfig,
    vars: BTreeMap<String, String>,
    playbook: Arc<dyn Playbook>,
    state: Arc<Mutex<State>>,
    force_real: bool,
}

fn last_path(data_dir: &Path) -> PathBuf {
    data_dir.join("ops").join("ansible-last.json")
}

impl AnsibleDuty {
    pub fn new(cfg: AnsibleConfig, base_vars: BTreeMap<String, String>) -> Self {
        Self::with_playbook(cfg, base_vars, Arc::new(SystemPlaybook), false)
    }

    pub fn with_playbook(
        cfg: AnsibleConfig,
        base_vars: BTreeMap<String, String>,
        playbook: Arc<dyn Playbook>,
        force_real: bool,
    ) -> Self {
        let mut vars = base_vars;
        vars.extend(cfg.vars.clone());
        Self {
            cfg,
            vars,
            playbook,
            state: Arc::new(Mutex::new(State::default())),
            force_real,
        }
    }

    pub fn vars(&self, data_dir: Option<&Path>) -> BTreeMap<String, String> {
        let mut vars = self.vars.clone();
        if let Some(d) = data_dir {
            vars.entry("celliary_data_dir".into())
                .or_insert_with(|| d.to_string_lossy().into_owned());
        }
        vars
    }

    pub fn bundle(&self, data_dir: Option<&Path>) -> String {
        bundle_hash(&self.vars(data_dir))
    }

    pub fn last(&self) -> Option<LastRun> {
        self.state.lock().last.clone()
    }

    pub fn is_running(&self) -> bool {
        self.state.lock().running.is_some()
    }

    fn load(&self, data_dir: Option<&Path>) {
        let mut s = self.state.lock();
        if s.loaded {
            return;
        }
        s.loaded = true;
        if let Some(d) = data_dir
            && let Ok(text) = std::fs::read_to_string(last_path(d))
        {
            s.last = serde_json::from_str(&text).ok();
        }
    }

    pub fn start(&self, data_dir: Option<PathBuf>, now_ms: u64, reason: &'static str) {
        {
            let mut s = self.state.lock();
            if s.running.is_some() {
                return;
            }
            s.running = Some((now_ms, reason));
        }
        let cfg = self.cfg.clone();
        let vars = self.vars(data_dir.as_deref());
        let bundle = bundle_hash(&vars);
        let playbook = self.playbook.clone();
        let state = self.state.clone();
        tokio::spawn(async move {
            let started = wall_ms().max(now_ms);
            let result = async {
                write_bundle(&cfg.dir, &vars)?;
                playbook.ensure(&cfg).await?;
                playbook.run(&cfg, &cfg.dir).await
            }
            .await;
            let finished = wall_ms().max(started);
            let run = match result {
                Err(e) => LastRun {
                    bundle,
                    started_ms: started,
                    finished_ms: finished,
                    ok: false,
                    recap: None,
                    error: Some(e),
                },
                Ok(out) => {
                    let recap = parse_recap(&out.stdout);
                    let clean = recap.is_some_and(|r| r.failed == 0 && r.unreachable == 0);
                    let ok = out.code == 0 && clean;
                    let error = (!ok).then(|| {
                        let f = failures(&out.stdout);
                        if !f.is_empty() {
                            f.join("; ")
                        } else if !out.stderr.trim().is_empty() {
                            out.stderr.trim().chars().take(400).collect()
                        } else {
                            format!("ansible-playbook exited with {}", out.code)
                        }
                    });
                    LastRun {
                        bundle,
                        started_ms: started,
                        finished_ms: finished,
                        ok,
                        recap,
                        error,
                    }
                }
            };
            if let Some(d) = &data_dir {
                let path = last_path(d);
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(
                    &path,
                    serde_json::to_vec_pretty(&run).expect("run serializes"),
                );
            }
            let mut s = state.lock();
            s.last = Some(run);
            s.running = None;
        });
    }

    fn service(&self, role: &str, healthy: bool, detail: String) -> ServiceReport {
        ServiceReport {
            name: "ansible".into(),
            kind: "config".into(),
            healthy,
            role: role.into(),
            detail,
        }
    }

    fn report(&self) -> (ServiceReport, Option<String>) {
        let s = self.state.lock();
        if let Some((since, reason)) = s.running {
            return (
                self.service(
                    "running",
                    true,
                    format!("running since {} ({reason})", utc(since)),
                ),
                None,
            );
        }
        match &s.last {
            None => (self.service("pending", true, "not run yet".into()), None),
            Some(l) => {
                let recap = l
                    .recap
                    .map(|r| r.line())
                    .unwrap_or_else(|| "no PLAY RECAP".into());
                let detail = format!("{recap}; {}; bundle {}", utc(l.finished_ms), l.bundle);
                if l.ok {
                    (self.service("applied", true, detail), None)
                } else {
                    let e = l.error.clone().unwrap_or_default();
                    (
                        self.service("failed", false, format!("{detail}; {e}")),
                        Some(format!("the base system run failed: {e}")),
                    )
                }
            }
        }
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[async_trait]
impl Duty for AnsibleDuty {
    fn name(&self) -> &'static str {
        NAME
    }

    fn every_ms(&self) -> u64 {
        60_000
    }

    async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome {
        let mut out = DutyOutcome::default();
        if !self.cfg.enabled {
            return out;
        }
        if !self.force_real {
            if ctx.node.simulated() {
                out.services.push(self.service(
                    "skipped",
                    true,
                    "skipped in simulated mode".into(),
                ));
                return out;
            }
            if !cfg!(target_os = "linux") {
                out.services.push(self.service(
                    "skipped",
                    true,
                    "Ansible runs on Linux servers".into(),
                ));
                return out;
            }
            if self.cfg.require_systemd && !under_systemd() {
                out.services.push(self.service(
                    "skipped",
                    true,
                    "the agent was not started by systemd, so the base system is left alone".into(),
                ));
                return out;
            }
        }
        let data_dir = ctx.node.data_dir();
        self.load(data_dir.as_deref());
        let bundle = self.bundle(data_dir.as_deref());
        let last = self.last();
        if !self.is_running()
            && let Some(reason) = due(last.as_ref(), &bundle, ctx.now_ms, &self.cfg)
        {
            self.start(data_dir, ctx.now_ms, reason);
        }
        let (svc, err) = self.report();
        out.services.push(svc);
        out.errors.extend(err);
        out
    }

    async fn local(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        _body: Value,
    ) -> Result<Value, DutyError> {
        match call {
            "status" => {
                let (svc, _) = self.report();
                Ok(json!({
                    "server": node.server(),
                    "bundle": self.bundle(node.data_dir().as_deref()),
                    "running": self.is_running(),
                    "last": self.last(),
                    "detail": svc.detail,
                }))
            }
            other => Err(DutyError::NotFound(format!("{NAME}/{other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "PLAY [Celliary base system] ****\n\nTASK [base : Install the packages Celliary needs] ****\nfatal: [localhost]: FAILED! => {\"changed\": false, \"msg\": \"No package matching 'podmn' is available\"}\n\nPLAY RECAP *********************************************************************\nlocalhost                  : ok=12   changed=3    unreachable=0    failed=1    skipped=2    rescued=0    ignored=0   \n\n";

    #[test]
    fn the_recap_and_failures_are_read() {
        let r = parse_recap(SAMPLE).unwrap();
        assert_eq!(r.ok, 12);
        assert_eq!(r.changed, 3);
        assert_eq!(r.failed, 1);
        assert_eq!(r.skipped, 2);
        assert_eq!(
            r.line(),
            "ok=12 changed=3 unreachable=0 failed=1 skipped=2 rescued=0 ignored=0"
        );
        assert_eq!(
            failures(SAMPLE),
            vec!["base : Install the packages Celliary needs: No package matching 'podmn' is available".to_string()]
        );
        assert!(parse_recap("no recap here").is_none());
    }

    #[test]
    fn runs_are_due_on_first_start_bundle_change_and_daily() {
        let cfg = AnsibleConfig::default();
        let vars = BTreeMap::new();
        let b = bundle_hash(&vars);
        assert_eq!(due(None, &b, 0, &cfg), Some("first start"));
        let last = LastRun {
            bundle: b.clone(),
            started_ms: 1_000,
            finished_ms: 2_000,
            ok: true,
            recap: None,
            error: None,
        };
        assert_eq!(due(Some(&last), &b, 3_000, &cfg), None);
        assert_eq!(
            due(Some(&last), "other", 3_000, &cfg),
            Some("the bundle changed")
        );
        assert_eq!(
            due(Some(&last), &b, 2_000 + cfg.interval_ms, &cfg),
            Some("daily run")
        );
        let failed = LastRun { ok: false, ..last };
        assert_eq!(due(Some(&failed), &b, 3_000, &cfg), None);
        assert_eq!(
            due(Some(&failed), &b, 2_000 + cfg.retry_ms, &cfg),
            Some("retry after a failed run")
        );
        let mut v2 = BTreeMap::new();
        v2.insert("celliary_unit".to_string(), "x.service".to_string());
        assert_ne!(bundle_hash(&v2), b);
    }

    #[test]
    fn the_bundle_is_written_with_its_variables() {
        let dir = tempfile::tempdir().unwrap();
        let mut vars = BTreeMap::new();
        vars.insert(
            "celliary_binary".to_string(),
            "/usr/local/bin/celliary".to_string(),
        );
        write_bundle(dir.path(), &vars).unwrap();
        assert!(dir.path().join("site.yml").exists());
        assert!(
            dir.path()
                .join("roles/celliary/templates/rollback.sh.j2")
                .exists()
        );
        let v: BTreeMap<String, String> =
            serde_json::from_slice(&std::fs::read(dir.path().join(VARS_FILE)).unwrap()).unwrap();
        assert_eq!(v, vars);
        for (path, _) in BUNDLE {
            assert!(dir.path().join(path).exists(), "{path}");
        }
        let site = std::fs::read_to_string(dir.path().join("site.yml")).unwrap();
        for role in [
            "base", "chrony", "ssh", "sysctl", "journald", "updates", "celliary",
        ] {
            assert!(site.contains(&format!("- {role}")), "{role}");
        }
    }
}
