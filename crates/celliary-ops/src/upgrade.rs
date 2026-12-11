use crate::config::{UpgradeConfig, under_systemd};
use crate::waves::{self, CellMemory, Input, Step, same_version};
use async_trait::async_trait;
use celliary_core::action::Draft;
use celliary_core::*;
use celliary_duty::{Drain, Duty, DutyCtx, DutyError, DutyOutcome, NodeHandle, Runner};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const NAME: &str = "ops-upgrade";
pub const BUILT: &str = env!("CARGO_PKG_VERSION");

pub fn this_target() -> String {
    let arch = std::env::consts::ARCH;
    if cfg!(target_os = "linux") {
        if cfg!(target_env = "musl") {
            format!("{arch}-unknown-linux-musl")
        } else {
            format!("{arch}-unknown-linux-gnu")
        }
    } else if cfg!(target_os = "macos") {
        format!("{arch}-apple-darwin")
    } else if cfg!(target_os = "windows") {
        if cfg!(target_env = "gnu") {
            format!("{arch}-pc-windows-gnu")
        } else {
            format!("{arch}-pc-windows-msvc")
        }
    } else {
        format!("{arch}-unknown-{}", std::env::consts::OS)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Downloading,
    Verifying,
    Installing,
    Draining,
    Restarting,
    Failed(String),
}

impl Phase {
    fn label(&self) -> &str {
        match self {
            Phase::Downloading => "downloading",
            Phase::Verifying => "verifying",
            Phase::Installing => "installing",
            Phase::Draining => "draining",
            Phase::Restarting => "restarting",
            Phase::Failed(_) => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub upgrade: ObjectId,
    pub version: String,
    pub phase: Phase,
    pub started_ms: u64,
}

#[derive(Clone, Debug, Default)]
struct Local {
    sim_version: Option<String>,
    job: Option<Job>,
    note: Option<String>,
    last_call_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub upgrade: ObjectId,
    pub version: String,
    pub from: String,
    pub installed_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CallBody {
    upgrade: ObjectId,
    #[serde(default)]
    reason: Option<String>,
}

pub struct UpgradeDuty {
    cfg: UpgradeConfig,
    local: Arc<Mutex<Local>>,
    mem: Mutex<CellMemory>,
    drain: Mutex<Option<Arc<dyn Drain>>>,
}

pub fn previous_path(binary: &Path) -> PathBuf {
    let name = binary
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "celliary".into());
    binary.with_file_name(format!("{name}.previous"))
}

fn marker_path(data_dir: &Path) -> PathBuf {
    data_dir.join("upgrade").join("pending.json")
}

pub fn read_marker(data_dir: &Path) -> Option<Marker> {
    let text = std::fs::read_to_string(marker_path(data_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_marker(data_dir: &Path, m: &Marker) -> Result<(), String> {
    let path = marker_path(data_dir);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(m).expect("marker serializes"),
    )
    .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn remove_marker(data_dir: &Path) {
    let _ = std::fs::remove_file(marker_path(data_dir));
}

pub async fn download(
    url: &str,
    to: &Path,
    max_bytes: u64,
    timeout_ms: u64,
) -> Result<String, String> {
    let u = reqwest::Url::parse(url).map_err(|e| format!("bad artifact URL: {e}"))?;
    if !matches!(u.scheme(), "https" | "http") {
        return Err("artifacts are fetched over https or http".into());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms.max(1_000)))
        .user_agent(concat!("celliary/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let mut resp = client
        .get(u)
        .send()
        .await
        .map_err(|e| format!("download: {}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("download: HTTP {}", resp.status().as_u16()));
    }
    if let Some(dir) = to.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| e.to_string())?;
    }
    let mut file = tokio::fs::File::create(to)
        .await
        .map_err(|e| format!("cannot write {}: {e}", to.display()))?;
    let mut hasher = Sha256::new();
    let mut size: u64 = 0;
    loop {
        let chunk = resp
            .chunk()
            .await
            .map_err(|e| format!("download: {}", e.without_url()))?;
        let Some(chunk) = chunk else { break };
        size += chunk.len() as u64;
        if size > max_bytes {
            drop(file);
            let _ = tokio::fs::remove_file(to).await;
            return Err(format!("the artifact is larger than {max_bytes} bytes"));
        }
        hasher.update(&chunk);
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk)
            .await
            .map_err(|e| e.to_string())?;
    }
    tokio::io::AsyncWriteExt::flush(&mut file)
        .await
        .map_err(|e| e.to_string())?;
    file.sync_all().await.map_err(|e| e.to_string())?;
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

pub async fn reported_version(binary: &Path) -> Result<String, String> {
    let out = tokio::time::timeout(
        Duration::from_secs(20),
        tokio::process::Command::new(binary)
            .arg("--version")
            .output(),
    )
    .await
    .map_err(|_| "the new binary did not answer --version".to_string())?
    .map_err(|e| format!("the new binary does not run here: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "the new binary failed --version: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub async fn swap(binary: &Path, part: &Path, version: &str) -> Result<(), String> {
    let dir = binary
        .parent()
        .ok_or("the binary path has no folder")?
        .to_path_buf();
    let new = dir.join(".celliary.new");
    tokio::fs::copy(part, &new)
        .await
        .map_err(|e| format!("cannot copy the new binary to {}: {e}", new.display()))?;
    make_executable(&new)?;
    let said = match reported_version(&new).await {
        Ok(s) => s,
        Err(e) => {
            let _ = tokio::fs::remove_file(&new).await;
            return Err(e);
        }
    };
    if !said.split_whitespace().any(|w| same_version(w, version)) {
        let _ = tokio::fs::remove_file(&new).await;
        return Err(format!("the new binary says {said:?}, not {version}"));
    }
    if tokio::fs::try_exists(binary).await.unwrap_or(false) {
        let tmp = dir.join(".celliary.previous.tmp");
        tokio::fs::copy(binary, &tmp)
            .await
            .map_err(|e| format!("cannot keep the previous binary: {e}"))?;
        make_executable(&tmp)?;
        tokio::fs::rename(&tmp, previous_path(binary))
            .await
            .map_err(|e| format!("cannot keep the previous binary: {e}"))?;
    }
    tokio::fs::rename(&new, binary)
        .await
        .map_err(|e| format!("cannot replace {}: {e}", binary.display()))?;
    let _ = tokio::fs::remove_file(part).await;
    Ok(())
}

pub async fn restore(binary: &Path) -> Result<(), String> {
    let prev = previous_path(binary);
    if !tokio::fs::try_exists(&prev).await.unwrap_or(false) {
        return Err(format!("there is no previous binary at {}", prev.display()));
    }
    let tmp = binary.with_file_name(".celliary.rollback");
    tokio::fs::copy(&prev, &tmp)
        .await
        .map_err(|e| format!("cannot copy the previous binary: {e}"))?;
    make_executable(&tmp)?;
    tokio::fs::rename(&tmp, binary)
        .await
        .map_err(|e| format!("cannot restore {}: {e}", binary.display()))
}

async fn restart(runner: &dyn Runner, unit: &str) -> Result<(), String> {
    runner
        .exec("systemctl", &["restart", "--no-block", unit])
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

struct RealInstall {
    cfg: UpgradeConfig,
    data_dir: PathBuf,
    runner: Arc<dyn Runner>,
    local: Arc<Mutex<Local>>,
    upgrade: ObjectId,
    version: String,
    artifact: Artifact,
    started_ms: u64,
    started: std::time::Instant,
    drain: Option<Arc<dyn Drain>>,
}

impl RealInstall {
    fn phase(&self, p: Phase) {
        if let Some(j) = self.local.lock().job.as_mut()
            && j.upgrade == self.upgrade
        {
            j.phase = p;
        }
    }

    async fn run(self) {
        let r = self.fetch_and_swap().await;
        match r {
            Err(e) => self.phase(Phase::Failed(e)),
            Ok(()) => {
                self.phase(Phase::Draining);
                if let Some(d) = &self.drain {
                    d.start();
                    let until =
                        std::time::Instant::now() + Duration::from_millis(self.cfg.drain_ms);
                    while !d.done() && std::time::Instant::now() < until {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
                self.phase(Phase::Restarting);
                tokio::time::sleep(Duration::from_millis(1_500)).await;
                if let Err(e) = restart(self.runner.as_ref(), &self.cfg.unit).await {
                    if let Some(d) = &self.drain {
                        d.stop();
                    }
                    let _ = restore(&self.cfg.binary).await;
                    remove_marker(&self.data_dir);
                    self.phase(Phase::Failed(format!(
                        "cannot restart {}: {e}; the previous binary is back",
                        self.cfg.unit
                    )));
                }
            }
        }
    }

    async fn fetch_and_swap(&self) -> Result<(), String> {
        self.phase(Phase::Downloading);
        let part = self
            .data_dir
            .join("upgrade")
            .join(format!("celliary-{}.download", self.version));
        let sha = download(
            &self.artifact.url,
            &part,
            self.cfg.max_artifact_bytes,
            self.cfg.download_timeout_ms,
        )
        .await?;
        self.phase(Phase::Verifying);
        if !sha.eq_ignore_ascii_case(self.artifact.sha256.trim()) {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(format!(
                "SHA-256 mismatch: the upgrade says {}, the download is {sha}",
                self.artifact.sha256
            ));
        }
        self.phase(Phase::Installing);
        swap(&self.cfg.binary, &part, &self.version).await?;
        write_marker(
            &self.data_dir,
            &Marker {
                upgrade: self.upgrade.clone(),
                version: self.version.clone(),
                from: BUILT.to_string(),
                installed_ms: self.started_ms + self.started.elapsed().as_millis() as u64,
            },
        )
    }
}

impl UpgradeDuty {
    pub fn new(cfg: UpgradeConfig) -> Self {
        Self {
            cfg,
            local: Arc::new(Mutex::new(Local::default())),
            mem: Mutex::new(CellMemory::default()),
            drain: Mutex::new(None),
        }
    }

    pub fn running(&self, simulated: bool) -> String {
        let l = self.local.lock();
        match (&l.sim_version, simulated) {
            (Some(v), true) => v.clone(),
            _ => BUILT.to_string(),
        }
    }

    pub fn job(&self) -> Option<Job> {
        self.local.lock().job.clone()
    }

    fn target(&self) -> String {
        self.cfg.target.clone().unwrap_or_else(this_target)
    }

    fn fail(&self, upgrade: &Upgrade, now: u64, e: String) -> Value {
        self.local.lock().job = Some(Job {
            upgrade: upgrade.id.clone(),
            version: upgrade.version.clone(),
            phase: Phase::Failed(e.clone()),
            started_ms: now,
        });
        json!({ "state": "failed", "detail": e })
    }

    pub async fn install(&self, node: &dyn NodeHandle, id: &ObjectId) -> Result<Value, DutyError> {
        let state = node.state();
        let u = state.upgrades.get(id).ok_or_else(|| {
            DutyError::NotFound(format!("upgrade {id} is not in this server's journal yet"))
        })?;
        if u.history
            .iter()
            .any(|s| matches!(s.state, ReleaseState::RolledBack { .. }))
        {
            return Err(DutyError::BadRequest(format!("upgrade {id} was stopped")));
        }
        let now = node.now_ms();
        let simulated = node.simulated();
        if same_version(&self.running(simulated), &u.version) {
            return Ok(json!({ "state": "running", "version": u.version }));
        }
        if let Some(j) = self.job()
            && j.upgrade == u.id
        {
            return Ok(match &j.phase {
                Phase::Failed(e) => json!({ "state": "failed", "detail": e }),
                p => json!({ "state": p.label() }),
            });
        }
        if let Err(e) = waves::check_signature(&state, u) {
            return Ok(self.fail(u, now, e));
        }
        let target = self.target();
        let Some(artifact) = u.artifacts.iter().find(|a| a.target == target).cloned() else {
            return Ok(self.fail(u, now, format!("the upgrade has no artifact for {target}")));
        };
        if !simulated {
            if self.cfg.require_systemd && !under_systemd() {
                return Ok(self.fail(
                    u,
                    now,
                    "the agent does not run under systemd, so it cannot restart itself".into(),
                ));
            }
            let Some(data_dir) = node.data_dir() else {
                return Ok(self.fail(u, now, "the agent has no data folder".into()));
            };
            self.local.lock().job = Some(Job {
                upgrade: u.id.clone(),
                version: u.version.clone(),
                phase: Phase::Downloading,
                started_ms: now,
            });
            let task = RealInstall {
                cfg: self.cfg.clone(),
                data_dir,
                runner: node.runner(),
                local: self.local.clone(),
                upgrade: u.id.clone(),
                version: u.version.clone(),
                artifact,
                started_ms: now,
                started: std::time::Instant::now(),
                drain: node.drain(),
            };
            tokio::spawn(task.run());
        } else {
            *self.drain.lock() = node.drain();
            self.local.lock().job = Some(Job {
                upgrade: u.id.clone(),
                version: u.version.clone(),
                phase: Phase::Downloading,
                started_ms: now,
            });
        }
        Ok(json!({ "state": "started", "version": u.version, "target": target }))
    }

    pub async fn rollback(&self, node: &dyn NodeHandle, reason: &str) -> Result<Value, DutyError> {
        if let Some(d) = self.drain.lock().take() {
            d.stop();
        }
        if node.simulated() {
            let mut l = self.local.lock();
            let from = l.sim_version.take();
            l.job = None;
            l.note = Some(match from {
                Some(v) => format!("rolled back from {v}: {reason}"),
                None => format!("nothing to roll back: {reason}"),
            });
            return Ok(json!({ "state": "rolled_back" }));
        }
        restore(&self.cfg.binary).await.map_err(DutyError::Failed)?;
        if let Some(d) = node.data_dir() {
            remove_marker(&d);
        }
        {
            let mut l = self.local.lock();
            l.job = None;
            l.note = Some(format!("rolled back: {reason}"));
        }
        let runner = node.runner();
        let unit = self.cfg.unit.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            let _ = restart(runner.as_ref(), &unit).await;
        });
        Ok(json!({ "state": "rolled_back" }))
    }

    fn advance_simulated(&self) {
        let drain = self.drain.lock().clone();
        let mut l = self.local.lock();
        let Some(job) = l.job.as_mut() else { return };
        let next = match &job.phase {
            Phase::Downloading => Some(Phase::Verifying),
            Phase::Verifying => Some(Phase::Installing),
            Phase::Installing => {
                if let Some(d) = &drain {
                    d.start();
                }
                Some(Phase::Draining)
            }
            Phase::Draining if drain.as_ref().is_some_and(|d| !d.done()) => return,
            Phase::Draining => Some(Phase::Restarting),
            Phase::Restarting => None,
            Phase::Failed(_) => return,
        };
        match next {
            Some(p) => job.phase = p,
            None => {
                let v = job.version.clone();
                l.sim_version = Some(v.clone());
                l.job = None;
                l.note = Some(format!("running {v} (simulated install)"));
                if let Some(d) = self.drain.lock().take() {
                    d.stop();
                }
            }
        }
    }

    async fn check_simulated(&self, ctx: &DutyCtx<'_>) {
        let Some(v) = self.local.lock().sim_version.clone() else {
            return;
        };
        let me = format!("{}:", ctx.server);
        let Some(u) = waves::latest(ctx.state).filter(|u| same_version(&u.version, &v)) else {
            return;
        };
        let named = u.history.iter().find_map(|s| match &s.state {
            ReleaseState::RolledBack { reason } if reason.starts_with(&me) => Some(reason.clone()),
            _ => None,
        });
        if let Some(reason) = named {
            let _ = self.rollback(ctx.node, &reason).await;
        }
    }

    async fn check_marker(&self, ctx: &DutyCtx<'_>, out: &mut DutyOutcome) {
        let Some(data_dir) = ctx.node.data_dir() else {
            return;
        };
        let Some(m) = read_marker(&data_dir) else {
            return;
        };
        if !same_version(&m.version, BUILT) {
            if self.job().is_some() {
                return;
            }
            remove_marker(&data_dir);
            self.local.lock().job = Some(Job {
                upgrade: m.upgrade.clone(),
                version: m.version.clone(),
                phase: Phase::Failed(format!(
                    "version {} did not start; systemd restored {BUILT}",
                    m.version
                )),
                started_ms: ctx.now_ms,
            });
            return;
        }
        let me = ctx.server.to_string();
        let mut named = None;
        let mut confirmed = false;
        if let Some(u) = ctx.state.upgrades.get(&m.upgrade) {
            for s in u.history.iter().filter(|s| s.at.wall_ms > m.installed_ms) {
                match &s.state {
                    ReleaseState::RolledBack { reason }
                        if reason.starts_with(&format!("{me}:")) =>
                    {
                        named = Some(reason.clone())
                    }
                    ReleaseState::Cell { cell, .. } if cell == ctx.cell => confirmed = true,
                    ReleaseState::Wave { .. } | ReleaseState::Done => confirmed = true,
                    _ => {}
                }
            }
        }
        let reason = match named {
            Some(r) => Some(r),
            None if confirmed => {
                remove_marker(&data_dir);
                self.local.lock().note = Some(format!("running {BUILT}, confirmed by the cell"));
                None
            }
            None if ctx.now_ms.saturating_sub(m.installed_ms) > self.cfg.confirm_ms => {
                Some(format!(
                    "the cell did not confirm version {} within {} min",
                    m.version,
                    self.cfg.confirm_ms / 60_000
                ))
            }
            None => None,
        };
        if let Some(r) = reason
            && let Err(e) = self.rollback(ctx.node, &r).await
        {
            out.errors.push(format!("cannot roll back: {e}"));
        }
    }

    fn service(&self, simulated: bool) -> ServiceReport {
        let running = self.running(simulated);
        let l = self.local.lock();
        let (healthy, detail) = match &l.job {
            Some(Job {
                version,
                phase: Phase::Failed(e),
                ..
            }) => (false, format!("install of {version} failed: {e}")),
            Some(j) => (
                true,
                format!("installing {}: {}", j.version, j.phase.label()),
            ),
            None => (
                true,
                l.note
                    .clone()
                    .unwrap_or_else(|| format!("running {running}")),
            ),
        };
        let detail = match &l.last_call_error {
            Some(e) => format!("{detail}; last upgrade call: {e}"),
            None => detail,
        };
        ServiceReport {
            name: waves::AGENT_SERVICE.into(),
            kind: waves::AGENT_KIND.into(),
            healthy,
            role: running,
            detail,
        }
    }

    async fn call_server(&self, ctx: &DutyCtx<'_>, server: &ServerId, call: &str, body: &CallBody) {
        let r = if server == ctx.server {
            match call {
                "install" => self.install(ctx.node, &body.upgrade).await.map(|_| ()),
                _ => self
                    .rollback(
                        ctx.node,
                        body.reason.as_deref().unwrap_or("stopped by the cell"),
                    )
                    .await
                    .map(|_| ()),
            }
            .map_err(|e| e.to_string())
        } else {
            ctx.node
                .call(
                    server,
                    NAME,
                    call,
                    serde_json::to_vec(body).expect("call serializes"),
                )
                .await
                .map(|_| ())
        };
        self.local.lock().last_call_error = r.err().map(|e| format!("{call} on {server}: {e}"));
    }
}

fn from_my_cell(state: &CombState, me: &ServerId, from: &ServerInfo) -> Result<(), DutyError> {
    let cell = state.servers.get(me).map(|s| &s.cell);
    let ok = state.servers.get(&from.id).is_some_and(|s| {
        s.state == ServerState::Active && s.has(Role::Voter) && Some(&s.cell) == cell
    });
    if ok {
        Ok(())
    } else {
        Err(DutyError::Forbidden(
            "only a voter of this server's cell manages its upgrades".into(),
        ))
    }
}

#[async_trait]
impl Duty for UpgradeDuty {
    fn name(&self) -> &'static str {
        NAME
    }

    fn every_ms(&self) -> u64 {
        5_000
    }

    async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome {
        let mut out = DutyOutcome::default();
        let simulated = ctx.node.simulated();
        if simulated {
            self.advance_simulated();
            self.check_simulated(ctx).await;
        } else {
            self.check_marker(ctx, &mut out).await;
        }
        if self.cfg.enabled && ctx.controller {
            let input = Input {
                state: ctx.state,
                cell: ctx.cell,
                me: ctx.server,
                reports: ctx.reports,
                now_ms: ctx.now_ms,
                cfg: &self.cfg,
            };
            let (upgrade, steps) = {
                let mut mem = self.mem.lock();
                waves::steps(&input, &mut mem)
            };
            if let Some(upgrade) = upgrade {
                for step in steps {
                    match step {
                        Step::Progress(state) => {
                            out.controller_drafts
                                .push(Draft::new(Action::UpgradeProgress {
                                    upgrade: upgrade.clone(),
                                    state,
                                }))
                        }
                        Step::Install(s) => {
                            let body = CallBody {
                                upgrade: upgrade.clone(),
                                reason: None,
                            };
                            self.call_server(ctx, &s, "install", &body).await;
                        }
                        Step::Rollback(s, reason) => {
                            let body = CallBody {
                                upgrade: upgrade.clone(),
                                reason: Some(reason),
                            };
                            self.call_server(ctx, &s, "rollback", &body).await;
                        }
                    }
                }
            }
        }
        out.services.push(self.service(simulated));
        out
    }

    async fn handle(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        call: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        let state = node.state();
        from_my_cell(&state, &node.server(), from)?;
        let body: CallBody =
            serde_json::from_slice(body).map_err(|e| DutyError::BadRequest(e.to_string()))?;
        let v = match call {
            "install" => self.install(node, &body.upgrade).await?,
            "rollback" => {
                self.rollback(
                    node,
                    body.reason.as_deref().unwrap_or("stopped by the cell"),
                )
                .await?
            }
            other => return Err(DutyError::NotFound(format!("{NAME}/{other}"))),
        };
        Ok(serde_json::to_vec(&v).expect("answers serialize"))
    }

    async fn local(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        _body: Value,
    ) -> Result<Value, DutyError> {
        match call {
            "status" => {
                let s = self.service(node.simulated());
                Ok(json!({
                    "server": node.server(),
                    "target": self.target(),
                    "version": s.role,
                    "healthy": s.healthy,
                    "detail": s.detail,
                }))
            }
            other => Err(DutyError::NotFound(format!("{NAME}/{other}"))),
        }
    }
}
