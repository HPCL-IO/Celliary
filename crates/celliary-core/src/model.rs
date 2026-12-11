use crate::hlc::Hlc;
use crate::id::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Voter,
    Worker,
    Entry,
    Spare,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Voter => "voter",
            Role::Worker => "worker",
            Role::Entry => "entry",
            Role::Spare => "spare",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct GeoPoint {
    pub lat: f64,
    pub lon: f64,
}

impl GeoPoint {
    pub fn new(lat: f64, lon: f64) -> Self {
        Self { lat, lon }
    }

    pub fn distance_km(&self, other: &GeoPoint) -> f64 {
        let r = 6371.0_f64;
        let (la1, la2) = (self.lat.to_radians(), other.lat.to_radians());
        let dla = (other.lat - self.lat).to_radians();
        let dlo = (other.lon - self.lon).to_radians();
        let a = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
        2.0 * r * a.sqrt().asin()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardianMode {
    Hot,
    Cold,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guardian {
    pub cell: CellId,
    pub mode: GuardianMode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum S3Choice {
    #[default]
    Bundled,
    External {
        endpoint: String,
        region: String,
        bucket_prefix: String,
        secret_ref: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CombInfo {
    pub id: CombId,
    pub name: String,
    pub root_public: String,
    pub root_threshold: Option<RootThreshold>,
    pub created: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootThreshold {
    pub k: u8,
    pub keys: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellInfo {
    pub id: CellId,
    pub name: String,
    pub zone: ZoneId,
    pub city: String,
    pub geo: GeoPoint,
    pub guardians: Vec<Guardian>,
    pub s3: S3Choice,
    pub spare_rule: u32,
    pub quarantined: Option<String>,
    pub created: Hlc,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SiteInfo {
    pub id: SiteId,
    pub cell: CellId,
    pub name: String,
    pub city: String,
    pub geo: GeoPoint,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Money {
    pub cents: i64,
    pub currency: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ServerState {
    Active,
    Quarantined { reason: String, since: Hlc },
    Dead { since: Hlc },
    Removed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub id: ServerId,
    pub cell: CellId,
    pub site: SiteId,
    pub address: String,
    pub roles: BTreeSet<Role>,
    pub public_key: String,
    pub os: String,
    pub cpu: u32,
    pub memory_mb: u64,
    pub disk_gb: u64,
    pub price: Option<Money>,
    pub state: ServerState,
    pub joined: Hlc,
    #[serde(default)]
    pub ziti: Option<String>,
    #[serde(default)]
    pub wg_public: Option<String>,
    #[serde(default)]
    pub overlay: bool,
}

impl ServerInfo {
    pub fn is_live_member(&self) -> bool {
        matches!(self.state, ServerState::Active)
    }

    pub fn has(&self, role: Role) -> bool {
        self.roles.contains(&role)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LevelKind {
    Production,
    Staging { from: LevelId },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelInfo {
    pub id: LevelId,
    pub name: String,
    pub kind: LevelKind,
    pub priority: i32,
    pub servers: Option<BTreeSet<ServerId>>,
    pub domain_prefix: Option<String>,
    pub resource_share: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminRole {
    Viewer,
    Operator,
    Admin,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Scope {
    Comb,
    Zone(ZoneId),
    Level(LevelId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterKind {
    HardwareKey,
    KeyFile,
    Password,
    Otp,
    Passkey,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminInfo {
    pub id: AdminId,
    pub name: String,
    pub role: AdminRole,
    pub scope: Scope,
    pub public_key: Option<String>,
    pub adapters: BTreeSet<AdapterKind>,
    pub granted: Hlc,
    pub revoked: Option<Hlc>,
    #[serde(default)]
    pub password_phc: Option<String>,
    #[serde(default)]
    pub totp_sealed: Option<String>,
    #[serde(default)]
    pub credentials_at: Option<Hlc>,
    #[serde(default)]
    pub passkeys: BTreeMap<String, PasskeyInfo>,
}

impl AdminInfo {
    pub fn public_view(&self) -> AdminInfo {
        AdminInfo {
            password_phc: self.password_phc.as_ref().map(|_| "set".into()),
            totp_sealed: self.totp_sealed.as_ref().map(|_| "set".into()),
            passkeys: self
                .passkeys
                .iter()
                .map(|(k, p)| {
                    (
                        k.clone(),
                        PasskeyInfo {
                            passkey: serde_json::Value::Null,
                            ..p.clone()
                        },
                    )
                })
                .collect(),
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub level: LevelId,
    pub app: AppId,
    pub manifest: String,
    pub version: String,
    pub deployed: Hlc,
    pub previous_version: Option<String>,
    pub previous_manifest: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proto {
    Tcp,
    Udp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PortTarget {
    Server { server: ServerId },
    Cell { cell: CellId },
    Role { cell: CellId, role: Role },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortRule {
    pub id: ObjectId,
    pub target: PortTarget,
    pub port: u16,
    pub proto: Proto,
    pub until_ms: Option<u64>,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "cell", rename_all = "snake_case")]
pub enum CostScope {
    Comb,
    Cell(CellId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostItem {
    pub id: ObjectId,
    pub scope: CostScope,
    pub name: String,
    pub monthly: Money,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alert {
    pub id: ObjectId,
    pub cell: Option<CellId>,
    pub severity: Severity,
    pub key: String,
    pub text: String,
    pub raised: Hlc,
    pub resolved: Option<Hlc>,
    #[serde(default)]
    pub server: Option<ServerId>,
    #[serde(default)]
    pub acked: Option<Ack>,
    #[serde(default)]
    pub deliveries: Vec<Delivery>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DrillKind {
    KillServer { server: ServerId },
    CutSite { cell: CellId, site: SiteId },
    CellFailover { cell: CellId, guardian: CellId },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DrillState {
    Scheduled,
    Running,
    Done { report: String },
    Skipped { reason: String },
    Stopped { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drill {
    pub id: ObjectId,
    pub kind: DrillKind,
    pub at_ms: u64,
    pub state: DrillState,
    #[serde(default)]
    pub notices: Vec<DrillNotice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrillNotice {
    pub at: Hlc,
    pub event: String,
    pub channel: ObjectId,
    pub ok: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelTest {
    pub at: Hlc,
    pub channel: ObjectId,
    pub server: Option<ServerId>,
    pub ok: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReleaseState {
    Planned,
    Canary { server: ServerId },
    Cell { cell: CellId, done: u32, total: u32 },
    Wave { wave: u32, of: u32 },
    Done,
    RolledBack { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub id: ObjectId,
    pub level: LevelId,
    pub app: AppId,
    pub version: String,
    pub from_version: Option<String>,
    pub state: ReleaseState,
    pub started: Hlc,
    pub updated: Hlc,
    #[serde(default)]
    pub history: Vec<ReleaseStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitHome {
    pub kind: String,
    pub unit: String,
    pub cell: CellId,
    pub epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameClaim {
    pub name: String,
    pub unit: String,
    pub cell: CellId,
    pub at: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DnsMode {
    Provider {
        provider: String,
        secret_ref: String,
    },
    Manual,
    Own,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CertMode {
    AcmeHttp,
    AcmeDns,
    Uploaded { secret_ref: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Takeover {
    pub cell: CellId,
    pub guardian: CellId,
    pub at: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseStep {
    pub at: Hlc,
    pub state: ReleaseState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub admin: AdminId,
    pub at: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub channel: ObjectId,
    pub ok: bool,
    pub detail: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasskeyInfo {
    pub credential: String,
    pub label: String,
    pub passkey: serde_json::Value,
    pub added: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelInfo {
    pub a: ServerId,
    pub b: ServerId,
    pub classes: BTreeSet<String>,
    pub set: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultInfo {
    pub cell: CellId,
    pub sealed: BTreeMap<ServerId, String>,
    pub by: ServerId,
    pub at: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretInfo {
    pub level: LevelId,
    pub app: Option<AppId>,
    pub name: String,
    pub version: u64,
    pub set: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertStatus {
    pub domain: String,
    pub not_after_ms: u64,
    pub fingerprint: String,
    pub issuer: String,
    pub server: ServerId,
    pub at: Hlc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupKind {
    Full,
    Diff,
    Incr,
    Sync,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRecord {
    pub cell: CellId,
    pub service: String,
    pub repo: String,
    pub kind: BackupKind,
    pub ok: bool,
    pub size_bytes: u64,
    pub duration_ms: u64,
    pub detail: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreRecord {
    pub cell: CellId,
    pub service: String,
    pub repo: String,
    pub ok: bool,
    pub duration_ms: u64,
    pub detail: String,
    pub at: Hlc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Messenger,
    Telegram,
    Email,
    Sms,
    Call,
    Webhook,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertChannel {
    pub id: ObjectId,
    pub kind: ChannelKind,
    pub name: String,
    pub target: String,
    pub secret_ref: Option<String>,
    pub min_severity: Severity,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DutyShift {
    pub admin: AdminId,
    pub phone: Option<String>,
    pub from_ms: u64,
    pub to_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub target: String,
    pub url: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upgrade {
    pub id: ObjectId,
    pub version: String,
    pub artifacts: Vec<Artifact>,
    pub signature: String,
    pub state: ReleaseState,
    pub started: Hlc,
    pub updated: Hlc,
    pub history: Vec<ReleaseStep>,
}

pub fn upgrade_message(version: &str, artifacts: &[Artifact]) -> Vec<u8> {
    let mut sorted: Vec<&Artifact> = artifacts.iter().collect();
    sorted.sort_by(|a, b| a.target.cmp(&b.target));
    let mut out = format!("celliary-upgrade-v1\n{version}\n");
    for a in sorted {
        out.push_str(&format!("{} {} {}\n", a.target, a.sha256, a.url));
    }
    out.into_bytes()
}

pub fn tunnel_key(a: &ServerId, b: &ServerId) -> String {
    if a <= b {
        format!("{a}|{b}")
    } else {
        format!("{b}|{a}")
    }
}

pub fn secret_key(level: &LevelId, app: Option<&AppId>, name: &str) -> String {
    match app {
        Some(app) => format!("{level}/{app}/{name}"),
        None => format!("{level}/-/{name}"),
    }
}

pub fn backup_key(cell: &CellId, service: &str, repo: &str) -> String {
    format!("{cell}/{service}/{repo}")
}
