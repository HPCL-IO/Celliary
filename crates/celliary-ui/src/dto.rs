use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default)]
pub struct Hlc {
    pub wall_ms: u64,
    pub counter: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Geo {
    pub lat: f64,
    pub lon: f64,
}

impl Geo {
    pub fn km(&self, o: &Geo) -> f64 {
        let r = 6371.0_f64;
        let (a1, a2) = (self.lat.to_radians(), o.lat.to_radians());
        let dla = (o.lat - self.lat).to_radians();
        let dlo = (o.lon - self.lon).to_radians();
        let h = (dla / 2.0).sin().powi(2) + a1.cos() * a2.cos() * (dlo / 2.0).sin().powi(2);
        2.0 * r * h.sqrt().asin()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reason {
    pub kind: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Guardian {
    pub cell: String,
    pub mode: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Site {
    pub id: String,
    pub cell: String,
    pub name: String,
    pub city: String,
    pub geo: Geo,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CellCard {
    pub id: String,
    pub name: String,
    pub zone: String,
    pub city: String,
    pub geo: Geo,
    pub status: String,
    pub reasons: Vec<Reason>,
    pub capacity_percent: u8,
    pub servers_up: u32,
    pub servers_total: u32,
    pub sites: Vec<Site>,
    pub guardians: Vec<Guardian>,
    pub quarantined: Option<String>,
    pub served_by: Option<String>,
    pub reachable: bool,
    pub live: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unreachable {
    pub cell: String,
    pub since_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplitView {
    pub split: bool,
    pub reachable: Vec<String>,
    pub unreachable: Vec<Unreachable>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Alert {
    pub id: String,
    pub cell: Option<String>,
    pub severity: String,
    pub key: String,
    pub text: String,
    pub raised: Hlc,
    pub resolved: Option<Hlc>,
    pub server: Option<String>,
    pub acked: Option<Ack>,
    pub deliveries: Vec<Delivery>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ack {
    pub admin: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Delivery {
    pub channel: String,
    pub ok: bool,
    pub detail: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Line {
    pub from: String,
    pub to: String,
    pub rtt_ms: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Money {
    pub cents: i64,
    pub currency: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JournalSummary {
    pub entries: u64,
    pub uncommitted: u64,
    pub parked: u64,
    pub conflicts: u64,
    pub rejected: u64,
    pub version: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Me {
    pub server: String,
    pub cell: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CombInfo {
    pub id: String,
    pub name: String,
    pub root_public: String,
    pub root_threshold: Option<Value>,
    pub created: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overview {
    pub now_ms: u64,
    pub comb: Option<CombInfo>,
    pub me: Option<Me>,
    pub cells: Vec<CellCard>,
    pub split: SplitView,
    pub alerts: Vec<Alert>,
    pub journal: JournalSummary,
    pub faces: Vec<Line>,
    pub servers: u64,
    pub levels: u64,
    pub apps: u64,
    pub monthly_cost: Vec<Money>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerState {
    pub state: String,
    pub reason: Option<String>,
    pub since: Option<Hlc>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerInfo {
    pub id: String,
    pub cell: String,
    pub site: String,
    pub address: String,
    pub roles: Vec<String>,
    pub public_key: String,
    pub os: String,
    pub cpu: u32,
    pub memory_mb: u64,
    pub disk_gb: u64,
    pub price: Option<Money>,
    pub state: ServerState,
    pub joined: Hlc,
    pub ziti: Option<String>,
    pub wg_public: Option<String>,
    #[serde(default)]
    pub overlay: bool,
}

impl ServerInfo {
    pub fn has(&self, role: &str) -> bool {
        self.roles.iter().any(|r| r == role)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Observation {
    pub up: bool,
    pub clock_offset_ms: i64,
    pub cpu_percent: u8,
    pub memory_percent: u8,
    pub disk_percent: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockState {
    pub state: String,
    pub step: Option<String>,
    pub since_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockReport {
    pub offset_ms: i64,
    pub source: String,
    pub state: ClockState,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Instance {
    pub level: String,
    pub app: String,
    pub component: String,
    pub instance: String,
    pub version: String,
    pub port: u16,
    pub healthy: bool,
    pub active: bool,
    pub cpu_percent: f32,
    pub memory_mb: u64,
    pub requests_per_s: f32,
    pub errors_per_s: f32,
    pub p95_ms: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    pub cpu_percent: f32,
    pub memory_mb: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerReport {
    pub server: String,
    pub cell: String,
    pub at_ms: u64,
    pub version: String,
    pub observation: Observation,
    pub net_in_bps: u64,
    pub net_out_bps: u64,
    pub seen: BTreeMap<String, u64>,
    pub rtt_ms: BTreeMap<String, f64>,
    pub cell_rtt_ms: BTreeMap<String, f64>,
    pub cell_clock_offsets_ms: BTreeMap<String, i64>,
    pub clock: ClockReport,
    pub instances: Vec<Instance>,
    pub top: Vec<Process>,
    pub errors: Vec<String>,
    pub services: Vec<ServiceReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceReport {
    pub name: String,
    pub kind: String,
    pub healthy: bool,
    pub role: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Assignment {
    pub level: String,
    pub app: String,
    pub component: String,
    pub cell: String,
    pub server: String,
    pub slot: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unplaced {
    pub level: String,
    pub app: String,
    pub component: String,
    pub cell: String,
    pub missing: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerRow {
    pub info: ServerInfo,
    pub report: Option<ServerReport>,
    pub assignments: Vec<Assignment>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HealthView {
    pub cell: String,
    pub status: String,
    pub reasons: Vec<Value>,
    pub capacity_percent: u8,
    pub servers_up: u32,
    pub servers_total: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CostScope {
    pub kind: String,
    pub cell: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CostItem {
    pub id: String,
    pub scope: CostScope,
    pub name: String,
    pub monthly: Money,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortTarget {
    pub kind: String,
    pub server: Option<String>,
    pub cell: Option<String>,
    pub role: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortRule {
    pub id: String,
    pub target: PortTarget,
    pub port: u16,
    pub proto: String,
    pub until_ms: Option<u64>,
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CellDetail {
    pub card: CellCard,
    pub servers: Vec<ServerRow>,
    pub unplaced: Vec<Unplaced>,
    pub health: Option<HealthView>,
    pub costs: Vec<CostItem>,
    pub guardian_of: Vec<String>,
    pub ports: Vec<PortRule>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerDetail {
    pub row: ServerRow,
    pub site: Option<Site>,
    pub ports: Vec<PortRule>,
    pub alerts: Vec<Alert>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CellInfo {
    pub id: String,
    pub name: String,
    pub zone: String,
    pub city: String,
    pub geo: Geo,
    pub guardians: Vec<Guardian>,
    pub s3: Value,
    pub spare_rule: u32,
    pub quarantined: Option<String>,
    pub created: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LevelKind {
    pub kind: String,
    pub from: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LevelInfo {
    pub id: String,
    pub name: String,
    pub kind: LevelKind,
    pub priority: i32,
    pub servers: Option<Vec<String>>,
    pub domain_prefix: Option<String>,
    pub resource_share: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppInfo {
    pub level: String,
    pub app: String,
    pub manifest: String,
    pub version: String,
    pub deployed: Hlc,
    pub previous_version: Option<String>,
    pub previous_manifest: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseState {
    pub state: String,
    pub server: Option<String>,
    pub cell: Option<String>,
    pub done: Option<u32>,
    pub total: Option<u32>,
    pub wave: Option<u32>,
    pub of: Option<u32>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Release {
    pub id: String,
    pub level: String,
    pub app: String,
    pub version: String,
    pub from_version: Option<String>,
    pub state: ReleaseState,
    pub started: Hlc,
    pub updated: Hlc,
    pub history: Vec<ReleaseStep>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseStep {
    pub at: Hlc,
    pub state: ReleaseState,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scope {
    pub kind: String,
    pub id: Option<String>,
}

impl Scope {
    pub fn label(&self) -> String {
        match (self.kind.as_str(), &self.id) {
            ("comb", _) => "whole comb".into(),
            (k, Some(id)) => format!("{k} {id}"),
            (k, None) => k.to_string(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdminInfo {
    pub id: String,
    pub name: String,
    pub role: String,
    pub scope: Scope,
    pub public_key: Option<String>,
    pub adapters: Vec<String>,
    pub granted: Hlc,
    pub revoked: Option<Hlc>,
    pub password_phc: Option<String>,
    pub totp_sealed: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrillKind {
    pub kind: String,
    pub server: Option<String>,
    pub cell: Option<String>,
    pub site: Option<String>,
    pub guardian: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrillState {
    pub state: String,
    pub report: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Drill {
    pub id: String,
    pub kind: DrillKind,
    pub at_ms: u64,
    pub state: DrillState,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Takeover {
    pub cell: String,
    pub guardian: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct EntryId {
    pub origin: String,
    pub seq: u64,
}

impl EntryId {
    pub fn label(&self) -> String {
        format!("{}#{}", self.origin, self.seq)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Conflict {
    pub key: String,
    pub winner: EntryId,
    pub loser: EntryId,
    pub winner_kind: String,
    pub loser_kind: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rejected {
    pub id: EntryId,
    pub kind: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rotation {
    pub scope: Scope,
    pub reason: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CombState {
    pub comb: Option<CombInfo>,
    pub cells: BTreeMap<String, CellInfo>,
    pub sites: BTreeMap<String, Site>,
    pub servers: BTreeMap<String, ServerInfo>,
    pub levels: BTreeMap<String, LevelInfo>,
    pub apps: BTreeMap<String, BTreeMap<String, AppInfo>>,
    pub releases: BTreeMap<String, Release>,
    pub ports: BTreeMap<String, PortRule>,
    pub admins: BTreeMap<String, AdminInfo>,
    pub costs: BTreeMap<String, CostItem>,
    pub dns: Option<Value>,
    pub certs: BTreeMap<String, Value>,
    pub alerts: BTreeMap<String, Alert>,
    pub drills: BTreeMap<String, Drill>,
    pub takeovers: Vec<Takeover>,
    pub units: BTreeMap<String, UnitHome>,
    pub scales: BTreeMap<String, u32>,
    pub names: BTreeMap<String, NameClaim>,
    pub settings: BTreeMap<String, Value>,
    pub tunnels: BTreeMap<String, TunnelInfo>,
    pub vaults: BTreeMap<String, VaultInfo>,
    pub secrets: BTreeMap<String, SecretInfo>,
    pub cert_status: BTreeMap<String, CertStatus>,
    pub backups: BTreeMap<String, BackupRecord>,
    pub backups_ok: BTreeMap<String, BackupRecord>,
    pub restores: BTreeMap<String, RestoreRecord>,
    pub channels: BTreeMap<String, AlertChannel>,
    pub duty: Vec<DutyShift>,
    pub upgrades: BTreeMap<String, Upgrade>,
    pub rotations: Vec<Rotation>,
    pub conflicts: Vec<Conflict>,
    pub rejected: Vec<Rejected>,
    pub last: Hlc,
}

impl CombState {
    pub fn live_servers(&self) -> impl Iterator<Item = &ServerInfo> {
        self.servers.values().filter(|s| s.state.state != "removed")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Author {
    pub kind: String,
    pub id: Option<String>,
}

impl Author {
    pub fn label(&self) -> String {
        match (self.kind.as_str(), &self.id) {
            ("root", _) => "root".into(),
            ("admin", Some(a)) => a.clone(),
            ("controller", Some(c)) => format!("controller of {c}"),
            ("node", Some(s)) => format!("server {s}"),
            (k, Some(i)) => format!("{k} {i}"),
            (k, None) => k.to_string(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub id: EntryId,
    pub hlc: Hlc,
    pub cell: Option<String>,
    pub author: Author,
    pub seen: BTreeMap<String, u64>,
    pub action: Value,
    pub split_confirmed: bool,
    pub root_sigs: Vec<String>,
    pub sig: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JournalRow {
    pub entry: Entry,
    pub committed: bool,
    pub rejected: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JournalPage {
    pub entries: Vec<JournalRow>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preview {
    pub allowed: bool,
    pub error: Option<String>,
    pub needs_root: bool,
    pub needs_split_confirmation: bool,
    pub unreachable: Vec<String>,
    pub consequences: Vec<String>,
    pub undo: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionResult {
    pub entry: EntryId,
    pub hlc: Hlc,
    pub committed: bool,
    pub undo: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CostLine {
    pub name: String,
    pub monthly: Money,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CostSummary {
    pub total: Vec<Money>,
    pub by_cell: BTreeMap<String, Vec<Money>>,
    pub by_level: BTreeMap<String, Vec<Money>>,
    pub comb_items: Vec<CostLine>,
    pub servers_without_price: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoginResponse {
    pub token: String,
    pub expires_ms: u64,
    pub admin: AdminInfo,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Health {
    pub ok: bool,
    pub server: Option<String>,
    pub cell: Option<String>,
    pub version: String,
    pub now_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnitHome {
    pub kind: String,
    pub unit: String,
    pub cell: String,
    pub epoch: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NameClaim {
    pub name: String,
    pub unit: String,
    pub cell: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TunnelInfo {
    pub a: String,
    pub b: String,
    pub classes: Vec<String>,
    pub set: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultInfo {
    pub cell: String,
    pub sealed: BTreeMap<String, String>,
    pub by: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretInfo {
    pub level: String,
    pub app: Option<String>,
    pub name: String,
    pub version: u64,
    pub set: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CertStatus {
    pub domain: String,
    pub not_after_ms: u64,
    pub fingerprint: String,
    pub issuer: String,
    pub server: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupRecord {
    pub cell: String,
    pub service: String,
    pub repo: String,
    pub kind: String,
    pub ok: bool,
    pub size_bytes: u64,
    pub duration_ms: u64,
    pub detail: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestoreRecord {
    pub cell: String,
    pub service: String,
    pub repo: String,
    pub ok: bool,
    pub duration_ms: u64,
    pub detail: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertChannel {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub target: String,
    pub secret_ref: Option<String>,
    pub min_severity: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DutyShift {
    pub admin: String,
    pub phone: Option<String>,
    pub from_ms: u64,
    pub to_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Artifact {
    pub target: String,
    pub url: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Upgrade {
    pub id: String,
    pub version: String,
    pub artifacts: Vec<Artifact>,
    pub signature: String,
    pub state: ReleaseState,
    pub started: Hlc,
    pub updated: Hlc,
    pub history: Vec<ReleaseStep>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Latency {
    pub cells: Vec<Line>,
    pub directed: Vec<Line>,
    pub servers: Vec<Line>,
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseStepView {
    pub at: Hlc,
    pub state: ReleaseState,
    pub text: String,
    pub took_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseView {
    pub id: String,
    pub level: String,
    pub app: String,
    pub version: String,
    pub from_version: Option<String>,
    pub state: ReleaseState,
    pub started: Hlc,
    pub updated: Hlc,
    pub active: bool,
    pub elapsed_ms: u64,
    pub steps: Vec<ReleaseStepView>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Change {
    pub version: u64,
    pub now_ms: u64,
    pub entries: u64,
    pub kinds: Vec<String>,
    pub keys: Vec<String>,
    pub cells: Vec<String>,
    pub servers: Vec<String>,
    pub full: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetSeat {
    pub cell: String,
    pub server: String,
    pub node: String,
    pub host: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetController {
    pub name: String,
    pub address: String,
    pub online: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetMember {
    pub id: String,
    pub address: String,
    pub leader: bool,
    pub connected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetRouter {
    pub name: String,
    pub online: bool,
    pub enrolled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetIdentity {
    pub name: String,
    pub enrolled: bool,
    pub online: bool,
    pub device: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetApply {
    pub at_ms: u64,
    pub changes: u64,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetStatus {
    pub private_network: Option<PrivateNetwork>,
    pub simulated: bool,
    pub applier: Option<String>,
    pub seats: Vec<NetSeat>,
    pub controllers: Vec<NetController>,
    pub cluster: Vec<NetMember>,
    pub routers: Vec<NetRouter>,
    pub identities: Vec<NetIdentity>,
    pub services: Vec<String>,
    pub enrolled_servers: Vec<String>,
    pub last_apply: Option<NetApply>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrivateNetwork {
    pub cell: String,
    pub wireguard: bool,
    pub servers: Vec<MeshServer>,
    pub links: Vec<[MeshEnd; 2]>,
    pub at_ms: u64,
    pub handshake_limit_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeshServer {
    pub server: String,
    pub interface: String,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeshEnd {
    pub server: String,
    pub status: String,
    pub rtt_ms: Option<f64>,
    pub handshake_ms: Option<u64>,
    pub rx: Option<u64>,
    pub tx: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TunnelEnd {
    pub server: String,
    pub reported: bool,
    pub healthy: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetTunnel {
    pub a: String,
    pub b: String,
    pub classes: Vec<String>,
    pub pinned: bool,
    pub set: Hlc,
    pub ends: Vec<TunnelEnd>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceToken {
    pub identity: String,
    pub jwt: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretMeta {
    pub level: String,
    pub app: Option<String>,
    pub name: String,
    pub declared: bool,
    pub journal_version: Option<u64>,
    pub set: Option<Hlc>,
    pub source: Option<String>,
    pub version: Option<u64>,
    pub rotated_ms: Option<u64>,
    pub present: bool,
    pub cells: Vec<String>,
    pub podman: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultSelf {
    pub initialized_by: Option<String>,
    pub initialized_at: Option<Hlc>,
    pub holders: Vec<String>,
    pub healthy: bool,
    pub detail: String,
    pub initialized: Option<bool>,
    pub sealed: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultVoter {
    pub server: String,
    pub cell: String,
    pub healthy: bool,
    pub detail: String,
    pub at_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RotationDays {
    pub certificates: u64,
    pub passwords: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultStatus {
    pub server: String,
    pub cell: String,
    pub store_ready: bool,
    pub vault: Option<VaultSelf>,
    pub cells: Vec<String>,
    pub rotations: Vec<Rotation>,
    pub rotation_days: Option<RotationDays>,
    pub errors: Vec<String>,
    pub voters: Vec<VaultVoter>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CertView {
    pub domain: String,
    pub mode: Option<Value>,
    pub configured: bool,
    pub cells: Vec<String>,
    pub not_after_ms: Option<u64>,
    pub days_left: Option<i64>,
    pub fingerprint: Option<String>,
    pub issuer: Option<String>,
    pub issued_by: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DnsServer {
    pub server: String,
    pub healthy: bool,
    pub role: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DnsView {
    pub mode: Option<Value>,
    pub servers: Vec<DnsServer>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DnsRecord {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub content: String,
    pub ttl: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DnsRecords {
    pub mode: Option<Value>,
    pub records: Vec<DnsRecord>,
    pub missing: Vec<String>,
    pub left_out: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerServices {
    pub server: String,
    pub cell: String,
    pub at_ms: u64,
    pub services: Vec<ServiceReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServicesOverview {
    pub servers: Vec<ServerServices>,
    pub plan: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupView {
    pub cell: String,
    pub service: String,
    pub repo: String,
    pub last: Option<BackupRecord>,
    pub last_ok: Option<BackupRecord>,
    pub restore_check: Option<RestoreRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnEnv {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnSecret {
    pub env: String,
    pub podman_secret: String,
    pub store_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnCopy {
    pub cell: String,
    pub env: Vec<ConnEnv>,
    pub secrets: Vec<ConnSecret>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConnection {
    pub level: String,
    pub app: String,
    pub copies: Vec<ConnCopy>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastDelivery {
    pub alert: String,
    pub event: String,
    pub ok: bool,
    pub detail: String,
    pub at_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpsChannel {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub target: String,
    pub secret_ref: Option<String>,
    pub min_severity: String,
    pub enabled: bool,
    pub secret: String,
    pub secret_error: Option<String>,
    pub last_delivery: Option<LastDelivery>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpsDelivery {
    pub alert: String,
    pub channel: String,
    pub event: String,
    pub ok: bool,
    pub detail: String,
    pub at_ms: u64,
    pub cell: Option<String>,
    pub severity: String,
    pub key: String,
    pub drill: Option<String>,
    pub server: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdkUnit {
    pub level: String,
    pub app: String,
    pub kind: String,
    pub unit: String,
    pub home: String,
    pub epoch: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdkUnits {
    pub units: Vec<SdkUnit>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdkName {
    pub level: String,
    pub app: String,
    pub space: String,
    pub name: String,
    pub kind: String,
    pub unit: String,
    pub cell: String,
    pub at_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdkNames {
    pub names: Vec<SdkName>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdkMissing {
    pub server: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdkQueues {
    pub cell: String,
    pub servers: Vec<Value>,
    pub missing: Vec<SdkMissing>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdkCellMap {
    pub comb: String,
    pub root_public: String,
    pub issued_ms: u64,
    pub cells: Vec<Value>,
}
