use crate::hlc::Hlc;
use crate::id::*;
use crate::model::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    CombInit {
        comb: CombId,
        name: String,
        root_public: String,
    },
    RootThresholdSet {
        threshold: Option<RootThreshold>,
    },
    CellCreate {
        cell: CellId,
        name: String,
        zone: ZoneId,
        city: String,
        geo: GeoPoint,
        guardians: Vec<Guardian>,
        s3: S3Choice,
    },
    CellSetGuardians {
        cell: CellId,
        guardians: Vec<Guardian>,
    },
    CellSetS3 {
        cell: CellId,
        s3: S3Choice,
    },
    CellSetSpareRule {
        cell: CellId,
        spares_per_site: u32,
    },
    CellQuarantine {
        cell: CellId,
        reason: String,
    },
    CellRelease {
        cell: CellId,
    },
    SiteCreate {
        cell: CellId,
        site: SiteId,
        name: String,
        city: String,
        geo: GeoPoint,
    },
    ServerJoin {
        server: ServerId,
        cell: CellId,
        site: SiteId,
        address: String,
        roles: BTreeSet<Role>,
        public_key: String,
        os: String,
        cpu: u32,
        memory_mb: u64,
        disk_gb: u64,
    },
    ServerSetRoles {
        server: ServerId,
        roles: BTreeSet<Role>,
    },
    ServerSetPrice {
        server: ServerId,
        price: Option<Money>,
    },
    ServerQuarantine {
        server: ServerId,
        reason: String,
    },
    ServerRelease {
        server: ServerId,
    },
    ServerDead {
        server: ServerId,
    },
    ServerRemove {
        server: ServerId,
    },
    LevelCreate {
        level: LevelId,
        name: String,
        kind: LevelKind,
        priority: i32,
        servers: Option<BTreeSet<ServerId>>,
        domain_prefix: Option<String>,
        resource_share: u8,
    },
    LevelRemove {
        level: LevelId,
    },
    AppDeploy {
        level: LevelId,
        app: AppId,
        manifest: String,
        version: String,
    },
    AppRemove {
        level: LevelId,
        app: AppId,
    },
    ReleaseStart {
        release: ObjectId,
        level: LevelId,
        app: AppId,
        version: String,
        from_version: Option<String>,
    },
    ReleaseProgress {
        release: ObjectId,
        state: ReleaseState,
    },
    ScaleSet {
        level: LevelId,
        app: AppId,
        component: String,
        cell: CellId,
        replicas: u32,
    },
    PortOpen {
        rule: PortRule,
    },
    PortClose {
        rule: ObjectId,
    },
    AdminGrant {
        admin: AdminId,
        name: String,
        role: AdminRole,
        scope: Scope,
        public_key: Option<String>,
        adapters: BTreeSet<AdapterKind>,
    },
    AdminRevoke {
        admin: AdminId,
    },
    AdminCredentials {
        admin: AdminId,
        public_key: Option<String>,
        password_phc: Option<String>,
        totp_sealed: Option<String>,
    },
    SecretsRotate {
        scope: Scope,
        reason: String,
    },
    CostSet {
        item: CostItem,
    },
    CostRemove {
        item: ObjectId,
    },
    DnsSet {
        mode: DnsMode,
    },
    S3KeysSet {
        name: String,
        secret_ref: String,
    },
    CertSet {
        domain: String,
        mode: CertMode,
    },
    AlertRaise {
        alert: ObjectId,
        cell: Option<CellId>,
        severity: Severity,
        key: String,
        text: String,
        #[serde(default)]
        server: Option<ServerId>,
    },
    AlertResolve {
        alert: ObjectId,
    },
    DrillSchedule {
        drill: ObjectId,
        kind: DrillKind,
        at_ms: u64,
    },
    DrillUpdate {
        drill: ObjectId,
        state: DrillState,
    },
    DrillNotice {
        drill: ObjectId,
        event: String,
        channel: ObjectId,
        ok: bool,
        detail: String,
    },
    ChannelTested {
        channel: ObjectId,
        ok: bool,
        detail: String,
    },
    GuardianTakeover {
        cell: CellId,
        guardian: CellId,
    },
    BucketHandback {
        cell: CellId,
        guardian: CellId,
        bucket: String,
        objects: u64,
    },
    UnitHomeSet {
        kind: String,
        unit: String,
        cell: CellId,
        epoch: u64,
    },
    NameClaim {
        name: String,
        unit: String,
        cell: CellId,
    },
    SettingSet {
        key: String,
        value: serde_json::Value,
    },
    ZitiEnrolled {
        server: ServerId,
        identity: String,
    },
    WgKeySet {
        server: ServerId,
        public_key: String,
    },
    OverlayReady {
        server: ServerId,
    },
    TunnelSet {
        a: ServerId,
        b: ServerId,
        classes: BTreeSet<String>,
    },
    VaultInit {
        cell: CellId,
        sealed: BTreeMap<ServerId, String>,
    },
    VaultRekey {
        cell: CellId,
        sealed: BTreeMap<ServerId, String>,
    },
    SecretSet {
        level: LevelId,
        app: Option<AppId>,
        name: String,
        version: u64,
    },
    SecretRemove {
        level: LevelId,
        app: Option<AppId>,
        name: String,
    },
    CertIssued {
        domain: String,
        not_after_ms: u64,
        fingerprint: String,
        issuer: String,
        server: ServerId,
    },
    BackupDone {
        cell: CellId,
        service: String,
        repo: String,
        kind: BackupKind,
        ok: bool,
        size_bytes: u64,
        duration_ms: u64,
        detail: String,
    },
    RestoreChecked {
        cell: CellId,
        service: String,
        repo: String,
        ok: bool,
        duration_ms: u64,
        detail: String,
    },
    GuardianReturn {
        cell: CellId,
    },
    AlertAck {
        alert: ObjectId,
    },
    AlertSent {
        alert: ObjectId,
        channel: ObjectId,
        ok: bool,
        detail: String,
    },
    AlertChannelSet {
        channel: AlertChannel,
    },
    AlertChannelRemove {
        channel: ObjectId,
    },
    OnDutySet {
        shifts: Vec<DutyShift>,
    },
    UpgradeStart {
        upgrade: ObjectId,
        version: String,
        artifacts: Vec<Artifact>,
        signature: String,
    },
    UpgradeProgress {
        upgrade: ObjectId,
        state: ReleaseState,
    },
    AdminPasskeyAdd {
        admin: AdminId,
        credential: String,
        label: String,
        passkey: serde_json::Value,
    },
    AdminPasskeyRemove {
        admin: AdminId,
        credential: String,
    },
    NameRelease {
        name: String,
    },
    Note {
        text: String,
    },
    Unknown {
        kind: String,
    },
}

impl Action {
    pub fn public_view(&self) -> Action {
        match self {
            Action::AdminCredentials {
                admin,
                public_key,
                password_phc,
                totp_sealed,
            } => Action::AdminCredentials {
                admin: admin.clone(),
                public_key: public_key.clone(),
                password_phc: password_phc.as_ref().map(|_| "set".into()),
                totp_sealed: totp_sealed.as_ref().map(|_| "set".into()),
            },
            other => other.clone(),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Action::Unknown { .. } => "unknown",
            Action::CombInit { .. } => "comb_init",
            Action::RootThresholdSet { .. } => "root_threshold_set",
            Action::CellCreate { .. } => "cell_create",
            Action::CellSetGuardians { .. } => "cell_set_guardians",
            Action::CellSetS3 { .. } => "cell_set_s3",
            Action::CellSetSpareRule { .. } => "cell_set_spare_rule",
            Action::CellQuarantine { .. } => "cell_quarantine",
            Action::CellRelease { .. } => "cell_release",
            Action::SiteCreate { .. } => "site_create",
            Action::ServerJoin { .. } => "server_join",
            Action::ServerSetRoles { .. } => "server_set_roles",
            Action::ServerSetPrice { .. } => "server_set_price",
            Action::ServerQuarantine { .. } => "server_quarantine",
            Action::ServerRelease { .. } => "server_release",
            Action::ServerDead { .. } => "server_dead",
            Action::ServerRemove { .. } => "server_remove",
            Action::LevelCreate { .. } => "level_create",
            Action::LevelRemove { .. } => "level_remove",
            Action::AppDeploy { .. } => "app_deploy",
            Action::AppRemove { .. } => "app_remove",
            Action::ReleaseStart { .. } => "release_start",
            Action::ReleaseProgress { .. } => "release_progress",
            Action::ScaleSet { .. } => "scale_set",
            Action::PortOpen { .. } => "port_open",
            Action::PortClose { .. } => "port_close",
            Action::AdminGrant { .. } => "admin_grant",
            Action::AdminRevoke { .. } => "admin_revoke",
            Action::AdminCredentials { .. } => "admin_credentials",
            Action::SecretsRotate { .. } => "secrets_rotate",
            Action::CostSet { .. } => "cost_set",
            Action::CostRemove { .. } => "cost_remove",
            Action::DnsSet { .. } => "dns_set",
            Action::S3KeysSet { .. } => "s3_keys_set",
            Action::CertSet { .. } => "cert_set",
            Action::AlertRaise { .. } => "alert_raise",
            Action::AlertResolve { .. } => "alert_resolve",
            Action::DrillSchedule { .. } => "drill_schedule",
            Action::DrillUpdate { .. } => "drill_update",
            Action::DrillNotice { .. } => "drill_notice",
            Action::ChannelTested { .. } => "channel_tested",
            Action::GuardianTakeover { .. } => "guardian_takeover",
            Action::BucketHandback { .. } => "bucket_handback",
            Action::UnitHomeSet { .. } => "unit_home_set",
            Action::NameClaim { .. } => "name_claim",
            Action::SettingSet { .. } => "setting_set",
            Action::ZitiEnrolled { .. } => "ziti_enrolled",
            Action::WgKeySet { .. } => "wg_key_set",
            Action::OverlayReady { .. } => "overlay_ready",
            Action::TunnelSet { .. } => "tunnel_set",
            Action::VaultInit { .. } => "vault_init",
            Action::VaultRekey { .. } => "vault_rekey",
            Action::SecretSet { .. } => "secret_set",
            Action::SecretRemove { .. } => "secret_remove",
            Action::CertIssued { .. } => "cert_issued",
            Action::BackupDone { .. } => "backup_done",
            Action::RestoreChecked { .. } => "restore_checked",
            Action::GuardianReturn { .. } => "guardian_return",
            Action::AlertAck { .. } => "alert_ack",
            Action::AlertSent { .. } => "alert_sent",
            Action::AlertChannelSet { .. } => "alert_channel_set",
            Action::AlertChannelRemove { .. } => "alert_channel_remove",
            Action::OnDutySet { .. } => "on_duty_set",
            Action::UpgradeStart { .. } => "upgrade_start",
            Action::UpgradeProgress { .. } => "upgrade_progress",
            Action::AdminPasskeyAdd { .. } => "admin_passkey_add",
            Action::AdminPasskeyRemove { .. } => "admin_passkey_remove",
            Action::NameRelease { .. } => "name_release",
            Action::Note { .. } => "note",
        }
    }

    pub fn keys(&self) -> Vec<String> {
        match self {
            Action::CombInit { .. } => vec!["comb".into()],
            Action::RootThresholdSet { .. } => vec!["comb/root".into()],
            Action::CellCreate { cell, .. } => vec![format!("cell/{cell}")],
            Action::CellSetGuardians { cell, .. } => vec![format!("cell/{cell}/guardians")],
            Action::CellSetS3 { cell, .. } => vec![format!("cell/{cell}/s3")],
            Action::CellSetSpareRule { cell, .. } => vec![format!("cell/{cell}/spares")],
            Action::CellQuarantine { cell, .. } | Action::CellRelease { cell } => {
                vec![format!("cell/{cell}/quarantine")]
            }
            Action::SiteCreate { cell, site, .. } => vec![format!("site/{cell}/{site}")],
            Action::ServerJoin { server, .. } | Action::ServerRemove { server } => {
                vec![format!("server/{server}")]
            }
            Action::ServerSetRoles { server, .. } => vec![format!("server/{server}/roles")],
            Action::ServerSetPrice { server, .. } => vec![format!("server/{server}/price")],
            Action::ServerQuarantine { server, .. }
            | Action::ServerRelease { server }
            | Action::ServerDead { server } => vec![format!("server/{server}/state")],
            Action::LevelCreate { level, .. } | Action::LevelRemove { level } => {
                vec![format!("level/{level}")]
            }
            Action::AppDeploy { level, app, .. } | Action::AppRemove { level, app } => {
                vec![format!("app/{level}/{app}")]
            }
            Action::ReleaseStart { release, .. } | Action::ReleaseProgress { release, .. } => {
                vec![format!("release/{release}")]
            }
            Action::ScaleSet {
                level,
                app,
                component,
                cell,
                ..
            } => {
                vec![format!("scale/{level}/{app}/{component}/{cell}")]
            }
            Action::PortOpen { rule } => vec![format!("port/{}", rule.id)],
            Action::PortClose { rule } => vec![format!("port/{rule}")],
            Action::AdminGrant { admin, .. } | Action::AdminRevoke { admin } => {
                vec![format!("admin/{admin}")]
            }
            Action::AdminCredentials { admin, .. } => vec![format!("admin/{admin}/credentials")],
            Action::SecretsRotate { .. } => vec![],
            Action::CostSet { item } => vec![format!("cost/{}", item.id)],
            Action::CostRemove { item } => vec![format!("cost/{item}")],
            Action::DnsSet { .. } => vec!["dns".into()],
            Action::S3KeysSet { name, .. } => vec![format!("s3keys/{name}")],
            Action::CertSet { domain, .. } => vec![format!("cert/{domain}")],
            Action::AlertRaise { alert, .. } | Action::AlertResolve { alert } => {
                vec![format!("alert/{alert}")]
            }
            Action::DrillSchedule { drill, .. } | Action::DrillUpdate { drill, .. } => {
                vec![format!("drill/{drill}")]
            }
            Action::GuardianTakeover { cell, .. } => vec![format!("cell/{cell}/home")],
            Action::BucketHandback { bucket, .. } => vec![format!("bucket/{bucket}/handback")],
            Action::UnitHomeSet { kind, unit, .. } => vec![format!("unit/{kind}/{unit}")],
            Action::NameClaim { name, .. } => vec![format!("name/{name}")],
            Action::SettingSet { key, .. } => vec![format!("setting/{key}")],
            Action::ZitiEnrolled { server, .. } => vec![format!("server/{server}/ziti")],
            Action::WgKeySet { server, .. } => vec![format!("server/{server}/wg")],
            Action::OverlayReady { server } => vec![format!("server/{server}/overlay")],
            Action::TunnelSet { a, b, .. } => vec![format!("tunnel/{}", tunnel_key(a, b))],
            Action::VaultInit { cell, .. } => vec![format!("vault/{cell}")],
            Action::VaultRekey { cell, .. } => vec![format!("vault/{cell}/shares")],
            Action::SecretSet {
                level, app, name, ..
            }
            | Action::SecretRemove { level, app, name } => {
                vec![format!("secret/{}", secret_key(level, app.as_ref(), name))]
            }
            Action::CertIssued { domain, .. } => vec![format!("cert/{domain}/issued")],
            Action::BackupDone {
                cell,
                service,
                repo,
                ..
            } => vec![format!("backup/{}", backup_key(cell, service, repo))],
            Action::RestoreChecked {
                cell,
                service,
                repo,
                ..
            } => vec![format!("restore/{}", backup_key(cell, service, repo))],
            Action::GuardianReturn { cell } => vec![format!("cell/{cell}/home")],
            Action::AlertAck { alert } => vec![format!("alert/{alert}/ack")],
            Action::AlertSent { .. } => vec![],
            Action::DrillNotice { .. } | Action::ChannelTested { .. } => vec![],
            Action::AlertChannelSet { channel } => vec![format!("channel/{}", channel.id)],
            Action::AlertChannelRemove { channel } => vec![format!("channel/{channel}")],
            Action::OnDutySet { .. } => vec!["duty".into()],
            Action::UpgradeStart { upgrade, .. } => vec![format!("upgrade/{upgrade}")],
            Action::UpgradeProgress { upgrade, state } => vec![match state {
                ReleaseState::Cell { cell, .. } => format!("upgrade/{upgrade}/cell/{cell}"),
                ReleaseState::Canary { .. } => format!("upgrade/{upgrade}/canary"),
                ReleaseState::Wave { .. } => format!("upgrade/{upgrade}/wave"),
                _ => format!("upgrade/{upgrade}/state"),
            }],
            Action::AdminPasskeyAdd {
                admin, credential, ..
            }
            | Action::AdminPasskeyRemove { admin, credential } => {
                vec![format!("admin/{admin}/passkey/{credential}")]
            }
            Action::NameRelease { name } => vec![format!("name/{name}")],
            Action::Note { .. } | Action::Unknown { .. } => vec![],
        }
    }

    pub fn needs_root(&self) -> bool {
        match self {
            Action::CombInit { .. }
            | Action::RootThresholdSet { .. }
            | Action::CellCreate { .. }
            | Action::SiteCreate { .. } => true,
            Action::AdminGrant { scope, .. } => *scope == Scope::Comb,
            _ => false,
        }
    }

    pub fn risky_in_split(&self) -> bool {
        matches!(
            self,
            Action::GuardianTakeover { .. }
                | Action::GuardianReturn { .. }
                | Action::UnitHomeSet { .. }
                | Action::NameClaim { .. }
                | Action::ServerRemove { .. }
        )
    }

    pub fn comb_wide(&self) -> bool {
        self.needs_root()
            || matches!(
                self,
                Action::AdminRevoke { .. }
                    | Action::AlertChannelSet { .. }
                    | Action::AlertChannelRemove { .. }
                    | Action::OnDutySet { .. }
                    | Action::UpgradeStart { .. }
                    | Action::DnsSet { .. }
                    | Action::S3KeysSet { .. }
                    | Action::SettingSet { .. }
                    | Action::CostSet {
                        item: CostItem {
                            scope: CostScope::Comb,
                            ..
                        }
                    }
            )
    }

    pub fn cell(&self) -> Option<&CellId> {
        match self {
            Action::CellCreate { cell, .. }
            | Action::CellSetGuardians { cell, .. }
            | Action::CellSetS3 { cell, .. }
            | Action::CellSetSpareRule { cell, .. }
            | Action::CellQuarantine { cell, .. }
            | Action::CellRelease { cell }
            | Action::SiteCreate { cell, .. }
            | Action::ServerJoin { cell, .. }
            | Action::GuardianTakeover { cell, .. }
            | Action::GuardianReturn { cell }
            | Action::BucketHandback { cell, .. }
            | Action::VaultInit { cell, .. }
            | Action::VaultRekey { cell, .. }
            | Action::BackupDone { cell, .. }
            | Action::RestoreChecked { cell, .. }
            | Action::UnitHomeSet { cell, .. }
            | Action::NameClaim { cell, .. }
            | Action::ScaleSet { cell, .. } => Some(cell),
            Action::AlertRaise { cell, .. } => cell.as_ref(),
            Action::PortOpen { rule } => match &rule.target {
                PortTarget::Cell { cell } | PortTarget::Role { cell, .. } => Some(cell),
                PortTarget::Server { .. } => None,
            },
            Action::CostSet { item } => match &item.scope {
                CostScope::Cell(c) => Some(c),
                CostScope::Comb => None,
            },
            _ => None,
        }
    }

    pub fn server(&self) -> Option<&ServerId> {
        match self {
            Action::ServerJoin { server, .. }
            | Action::ServerSetRoles { server, .. }
            | Action::ServerSetPrice { server, .. }
            | Action::ServerQuarantine { server, .. }
            | Action::ServerRelease { server }
            | Action::ServerDead { server }
            | Action::ServerRemove { server }
            | Action::ZitiEnrolled { server, .. }
            | Action::WgKeySet { server, .. }
            | Action::OverlayReady { server }
            | Action::CertIssued { server, .. } => Some(server),
            Action::PortOpen { rule } => match &rule.target {
                PortTarget::Server { server } => Some(server),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn level(&self) -> Option<&LevelId> {
        match self {
            Action::LevelCreate { level, .. }
            | Action::LevelRemove { level }
            | Action::AppDeploy { level, .. }
            | Action::AppRemove { level, .. }
            | Action::ReleaseStart { level, .. }
            | Action::ScaleSet { level, .. }
            | Action::SecretSet { level, .. }
            | Action::SecretRemove { level, .. } => Some(level),
            Action::SecretsRotate {
                scope: Scope::Level(l),
                ..
            } => Some(l),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub action: Action,
    pub split_confirmed: bool,
    pub root_sigs: Vec<String>,
    pub at: Option<Hlc>,
}

impl Draft {
    pub fn new(action: Action) -> Self {
        Self {
            action,
            split_confirmed: false,
            root_sigs: Vec::new(),
            at: None,
        }
    }
}

pub fn root_message(action: &Action) -> Vec<u8> {
    root_message_of(&serde_json::to_value(action).expect("action serialises"))
}

pub fn root_message_of(action: &serde_json::Value) -> Vec<u8> {
    let mut out = b"celliary-root-v1\n".to_vec();
    out.extend(crate::entry::canonical_json(action).into_bytes());
    out
}
