use crate::action::Action;
use crate::crypto;
use crate::entry::{Author, Entry, EntryId, VersionVector, order};
use crate::hlc::Hlc;
use crate::id::*;
use crate::model::*;
use crate::rbac;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const CHANNEL_TESTS_KEPT: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    pub key: String,
    pub winner: EntryId,
    pub loser: EntryId,
    pub winner_kind: String,
    pub loser_kind: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejected {
    pub id: EntryId,
    pub kind: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rotation {
    pub scope: Scope,
    pub reason: String,
    pub at: Hlc,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CombState {
    pub comb: Option<CombInfo>,
    pub cells: BTreeMap<CellId, CellInfo>,
    pub sites: BTreeMap<SiteId, SiteInfo>,
    pub servers: BTreeMap<ServerId, ServerInfo>,
    pub levels: BTreeMap<LevelId, LevelInfo>,
    pub apps: BTreeMap<LevelId, BTreeMap<AppId, AppInfo>>,
    pub releases: BTreeMap<ObjectId, Release>,
    pub ports: BTreeMap<ObjectId, PortRule>,
    pub admins: BTreeMap<AdminId, AdminInfo>,
    pub costs: BTreeMap<ObjectId, CostItem>,
    pub dns: Option<DnsMode>,
    pub certs: BTreeMap<String, CertMode>,
    pub alerts: BTreeMap<ObjectId, Alert>,
    pub drills: BTreeMap<ObjectId, Drill>,
    pub takeovers: Vec<Takeover>,
    pub units: BTreeMap<String, UnitHome>,
    pub scales: BTreeMap<String, u32>,
    pub names: BTreeMap<String, NameClaim>,
    pub settings: BTreeMap<String, serde_json::Value>,
    pub tunnels: BTreeMap<String, TunnelInfo>,
    pub vaults: BTreeMap<CellId, VaultInfo>,
    pub secrets: BTreeMap<String, SecretInfo>,
    pub cert_status: BTreeMap<String, CertStatus>,
    pub backups: BTreeMap<String, BackupRecord>,
    pub backups_ok: BTreeMap<String, BackupRecord>,
    pub restores: BTreeMap<String, RestoreRecord>,
    pub channels: BTreeMap<ObjectId, AlertChannel>,
    pub duty: Vec<DutyShift>,
    pub upgrades: BTreeMap<ObjectId, Upgrade>,
    pub rotations: Vec<Rotation>,
    pub notes: Vec<(Hlc, Author, String)>,
    #[serde(default)]
    pub channel_tests: Vec<ChannelTest>,
    pub conflicts: Vec<Conflict>,
    pub rejected: Vec<Rejected>,
    pub vv: VersionVector,
    pub applied: usize,
    pub last: Hlc,
}

#[derive(Clone)]
struct Writer {
    id: EntryId,
    seen: VersionVector,
    kind: &'static str,
}

pub type OrderKey = (Hlc, ServerId, u64);

#[derive(Clone)]
pub struct Replayer {
    state: CombState,
    writers: HashMap<String, Writer>,
    verify: bool,
    anchor: Option<String>,
    last: Option<OrderKey>,
}

impl Replayer {
    pub fn new(anchor: Option<String>, verify: bool) -> Self {
        Self {
            state: CombState::default(),
            writers: HashMap::new(),
            verify,
            anchor,
            last: None,
        }
    }

    pub fn state(&self) -> &CombState {
        &self.state
    }

    pub fn into_state(self) -> CombState {
        self.state
    }

    pub fn last_key(&self) -> Option<&OrderKey> {
        self.last.as_ref()
    }

    pub fn accepts_next(&self, e: &Entry) -> bool {
        match &self.last {
            None => true,
            Some(last) => (e.hlc, &e.id.origin, e.id.seq) > (last.0, &last.1, last.2),
        }
    }

    pub fn push(&mut self, e: &Entry) -> Result<(), String> {
        debug_assert!(self.accepts_next(e));
        self.last = Some((e.hlc, e.id.origin.clone(), e.id.seq));
        let state = &mut self.state;
        let origin_max = state.vv.entry(e.id.origin.clone()).or_insert(0);
        *origin_max = (*origin_max).max(e.id.seq);
        if e.is_unknown() {
            return Ok(());
        }
        if let Err(reason) = state.check(e, self.verify, self.anchor.as_deref()) {
            state.rejected.push(Rejected {
                id: e.id.clone(),
                kind: e.action.kind().to_string(),
                reason: reason.clone(),
            });
            return Err(reason);
        }
        for key in e.action.keys() {
            if let Some(prev) = self.writers.get(&key)
                && prev.id.origin != e.id.origin
                && !e.saw(&prev.id)
                && !saw_vv(&prev.seen, &e.id)
            {
                state.conflicts.push(Conflict {
                    key: key.clone(),
                    winner: e.id.clone(),
                    loser: prev.id.clone(),
                    winner_kind: e.action.kind().to_string(),
                    loser_kind: prev.kind.to_string(),
                    at: e.hlc,
                });
            }
            self.writers.insert(
                key,
                Writer {
                    id: e.id.clone(),
                    seen: e.seen.clone(),
                    kind: e.action.kind(),
                },
            );
        }
        state.apply(e);
        state.applied += 1;
        state.last = state.last.max(e.hlc);
        Ok(())
    }
}

pub fn sorted_unique<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> Vec<&'a Entry> {
    let mut seen_ids = HashSet::new();
    let mut list: Vec<&Entry> = entries
        .into_iter()
        .filter(|e| seen_ids.insert(e.id.clone()))
        .collect();
    list.sort_by(|a, b| order(a, b));
    list
}

impl CombState {
    pub fn replay<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> CombState {
        let mut r = Replayer::new(None, true);
        for e in sorted_unique(entries) {
            let _ = r.push(e);
        }
        r.into_state()
    }

    pub fn check_entry(&self, e: &Entry) -> Result<(), String> {
        self.check(e, true, None)
    }

    fn check(&self, e: &Entry, verify: bool, anchor: Option<&str>) -> Result<(), String> {
        if let Action::Unknown { kind } = &e.action {
            return Err(format!("this version does not know the action {kind:?}"));
        }
        if e.is_genesis() {
            let key = match (&e.action, &self.comb) {
                (Action::CombInit { root_public, .. }, None) => {
                    if anchor.is_some_and(|a| a != root_public) {
                        return Err("genesis is signed by a different root than this comb's".into());
                    }
                    root_public.clone()
                }
                (Action::CombInit { .. }, Some(_)) => return Err("comb already initialised".into()),
                (_, Some(c)) => {
                    if c.root_threshold.is_some() {
                        return Err(
                            "the root is split between keys; sign the action with them instead"
                                .into(),
                        );
                    }
                    c.root_public.clone()
                }
                (_, None) => return Err("comb not initialised".into()),
            };
            if verify {
                e.verify(&key)
                    .map_err(|err| format!("genesis signature: {err}"))?;
            }
            if e.author != Author::Root {
                return Err("genesis entries are written by the root".into());
            }
            return self.check_body(e);
        }
        if self.comb.is_none() {
            return Err("comb not initialised".into());
        }
        let origin = self
            .servers
            .get(&e.id.origin)
            .ok_or_else(|| format!("origin server {} has not joined", e.id.origin))?;
        if verify {
            e.verify(&origin.public_key)
                .map_err(|err| format!("signature: {err}"))?;
        }
        if matches!(origin.state, ServerState::Removed) {
            return Err(format!("origin server {} was removed", e.id.origin));
        }
        if e.cell.as_ref() != Some(&origin.cell) {
            return Err("entry cell does not match its origin server".into());
        }
        let quiet = matches!(
            e.action,
            Action::Note { .. } | Action::AlertRaise { .. } | Action::AlertResolve { .. }
        );
        if !quiet {
            if matches!(&origin.state, ServerState::Quarantined { reason, .. } if reason.starts_with("clock"))
            {
                return Err(format!(
                    "origin server {} is quarantined for its clock",
                    e.id.origin
                ));
            }
            if self.cells.get(&origin.cell).is_some_and(|c| {
                c.quarantined
                    .as_deref()
                    .is_some_and(|r| r.starts_with("clock"))
            }) {
                return Err(format!(
                    "cell {} is quarantined for its clocks",
                    origin.cell
                ));
            }
        }
        if e.action.needs_root() {
            self.check_root(e)?;
        }
        self.check_body(e)?;
        match &e.author {
            Author::Root => {
                if !e.action.needs_root() {
                    self.check_root(e)?;
                }
                Ok(())
            }
            Author::Admin(id) => {
                let admin = self
                    .admins
                    .get(id)
                    .ok_or_else(|| format!("unknown admin {id}"))?;
                if admin.revoked.is_some() {
                    return Err(format!("admin {id} was revoked before this action"));
                }
                if let Action::AdminCredentials { admin: target, .. }
                | Action::AdminPasskeyAdd { admin: target, .. }
                | Action::AdminPasskeyRemove { admin: target, .. } = &e.action
                    && target == id
                {
                    return Ok(());
                }
                if e.action.needs_root() || rbac::allowed(admin, &e.action, self) {
                    Ok(())
                } else {
                    Err(format!("admin {id} may not perform {}", e.action.kind()))
                }
            }
            Author::Controller(cell) => {
                if e.cell.as_ref() != Some(cell) {
                    return Err("controller wrote from another cell".into());
                }
                if rbac::system_may(&e.action) {
                    Ok(())
                } else {
                    Err(format!("controller may not perform {}", e.action.kind()))
                }
            }
            Author::Node(server) => {
                if server != &e.id.origin {
                    return Err("node wrote as another server".into());
                }
                if rbac::system_may(&e.action) {
                    Ok(())
                } else {
                    Err(format!("node may not perform {}", e.action.kind()))
                }
            }
        }
    }

    fn check_body(&self, e: &Entry) -> Result<(), String> {
        match &e.action {
            Action::SiteCreate { cell, site, .. } => {
                if !self.cells.contains_key(cell) {
                    return Err(format!("cell {cell} does not exist"));
                }
                if let Some(existing) = self.sites.get(site)
                    && &existing.cell != cell
                {
                    return Err(format!(
                        "site {site} already belongs to cell {}",
                        existing.cell
                    ));
                }
                Ok(())
            }
            Action::ServerJoin { cell, site, .. } => match self.sites.get(site) {
                Some(s) if &s.cell == cell => Ok(()),
                Some(s) => Err(format!("site {site} belongs to cell {}", s.cell)),
                None => Err(format!("site {site} does not exist")),
            },
            Action::AppDeploy { level, .. } | Action::ReleaseStart { level, .. } => {
                if self.levels.contains_key(level) {
                    Ok(())
                } else {
                    Err(format!("level {level} does not exist"))
                }
            }
            _ => Ok(()),
        }
    }

    fn check_root(&self, e: &Entry) -> Result<(), String> {
        let comb = self.comb.as_ref().ok_or("comb not initialised")?;
        let msg = e.root_message();
        match &comb.root_threshold {
            None => {
                if e.root_sigs
                    .iter()
                    .any(|s| crypto::verify_b64(&comb.root_public, &msg, s).is_ok())
                {
                    Ok(())
                } else {
                    Err(format!("{} needs the root signature", e.action.kind()))
                }
            }
            Some(t) => {
                let signers: BTreeSet<&String> = t
                    .keys
                    .iter()
                    .filter(|k| {
                        e.root_sigs
                            .iter()
                            .any(|s| crypto::verify_b64(k, &msg, s).is_ok())
                    })
                    .collect();
                if signers.len() >= t.k as usize {
                    Ok(())
                } else {
                    Err(format!(
                        "{} needs {} of {} root signatures, has {}",
                        e.action.kind(),
                        t.k,
                        t.keys.len(),
                        signers.len()
                    ))
                }
            }
        }
    }

    fn apply(&mut self, e: &Entry) {
        let at = e.hlc;
        match &e.action {
            Action::CombInit {
                comb,
                name,
                root_public,
            } => {
                self.comb = Some(CombInfo {
                    id: comb.clone(),
                    name: name.clone(),
                    root_public: root_public.clone(),
                    root_threshold: None,
                    created: at,
                });
            }
            Action::RootThresholdSet { threshold } => {
                if let Some(c) = self.comb.as_mut() {
                    c.root_threshold = threshold.clone();
                }
            }
            Action::CellCreate {
                cell,
                name,
                zone,
                city,
                geo,
                guardians,
                s3,
            } => {
                let spare_rule = self.cells.get(cell).map(|c| c.spare_rule).unwrap_or(0);
                self.cells.insert(
                    cell.clone(),
                    CellInfo {
                        id: cell.clone(),
                        name: name.clone(),
                        zone: zone.clone(),
                        city: city.clone(),
                        geo: *geo,
                        guardians: guardians.clone(),
                        s3: s3.clone(),
                        spare_rule,
                        quarantined: None,
                        created: at,
                    },
                );
            }
            Action::CellSetGuardians { cell, guardians } => {
                if let Some(c) = self.cells.get_mut(cell) {
                    c.guardians = guardians.clone();
                }
            }
            Action::CellSetS3 { cell, s3 } => {
                if let Some(c) = self.cells.get_mut(cell) {
                    c.s3 = s3.clone();
                }
            }
            Action::CellSetSpareRule {
                cell,
                spares_per_site,
            } => {
                if let Some(c) = self.cells.get_mut(cell) {
                    c.spare_rule = *spares_per_site;
                }
            }
            Action::CellQuarantine { cell, reason } => {
                if let Some(c) = self.cells.get_mut(cell) {
                    c.quarantined = Some(reason.clone());
                }
            }
            Action::CellRelease { cell } => {
                if let Some(c) = self.cells.get_mut(cell) {
                    c.quarantined = None;
                }
            }
            Action::SiteCreate {
                cell,
                site,
                name,
                city,
                geo,
            } => {
                self.sites.insert(
                    site.clone(),
                    SiteInfo {
                        id: site.clone(),
                        cell: cell.clone(),
                        name: name.clone(),
                        city: city.clone(),
                        geo: *geo,
                    },
                );
            }
            Action::ServerJoin {
                server,
                cell,
                site,
                address,
                roles,
                public_key,
                os,
                cpu,
                memory_mb,
                disk_gb,
            } => {
                let old = self.servers.get(server);
                let price = old.and_then(|s| s.price.clone());
                let ziti = old.and_then(|s| s.ziti.clone());
                let wg_public = old.and_then(|s| s.wg_public.clone());
                let overlay = old.is_some_and(|s| s.overlay && &s.public_key == public_key);
                self.servers.insert(
                    server.clone(),
                    ServerInfo {
                        id: server.clone(),
                        cell: cell.clone(),
                        site: site.clone(),
                        address: address.clone(),
                        roles: roles.clone(),
                        public_key: public_key.clone(),
                        os: os.clone(),
                        cpu: *cpu,
                        memory_mb: *memory_mb,
                        disk_gb: *disk_gb,
                        price,
                        state: ServerState::Active,
                        joined: at,
                        ziti,
                        wg_public,
                        overlay,
                    },
                );
            }
            Action::ServerSetRoles { server, roles } => {
                if let Some(s) = self.servers.get_mut(server) {
                    s.roles = roles.clone();
                }
            }
            Action::ServerSetPrice { server, price } => {
                if let Some(s) = self.servers.get_mut(server) {
                    s.price = price.clone();
                }
            }
            Action::ServerQuarantine { server, reason } => {
                if let Some(s) = self.servers.get_mut(server)
                    && s.state != ServerState::Removed
                {
                    s.state = ServerState::Quarantined {
                        reason: reason.clone(),
                        since: at,
                    };
                }
            }
            Action::ServerRelease { server } => {
                if let Some(s) = self.servers.get_mut(server)
                    && s.state != ServerState::Removed
                {
                    s.state = ServerState::Active;
                }
            }
            Action::ServerDead { server } => {
                if let Some(s) = self.servers.get_mut(server)
                    && s.state != ServerState::Removed
                {
                    s.state = ServerState::Dead { since: at };
                }
            }
            Action::ServerRemove { server } => {
                if let Some(s) = self.servers.get_mut(server) {
                    s.state = ServerState::Removed;
                }
            }
            Action::LevelCreate {
                level,
                name,
                kind,
                priority,
                servers,
                domain_prefix,
                resource_share,
            } => {
                self.levels.insert(
                    level.clone(),
                    LevelInfo {
                        id: level.clone(),
                        name: name.clone(),
                        kind: kind.clone(),
                        priority: *priority,
                        servers: servers.clone(),
                        domain_prefix: domain_prefix.clone(),
                        resource_share: *resource_share,
                    },
                );
            }
            Action::LevelRemove { level } => {
                self.levels.remove(level);
                self.apps.remove(level);
            }
            Action::AppDeploy {
                level,
                app,
                manifest,
                version,
            } => {
                let apps = self.apps.entry(level.clone()).or_default();
                let (previous_version, previous_manifest) = match apps.get(app) {
                    Some(old) if &old.version != version => {
                        (Some(old.version.clone()), Some(old.manifest.clone()))
                    }
                    Some(old) => (old.previous_version.clone(), old.previous_manifest.clone()),
                    None => (None, None),
                };
                apps.insert(
                    app.clone(),
                    AppInfo {
                        level: level.clone(),
                        app: app.clone(),
                        manifest: manifest.clone(),
                        version: version.clone(),
                        deployed: at,
                        previous_version,
                        previous_manifest,
                    },
                );
            }
            Action::AppRemove { level, app } => {
                if let Some(apps) = self.apps.get_mut(level) {
                    apps.remove(app);
                    if apps.is_empty() {
                        self.apps.remove(level);
                    }
                }
            }
            Action::ReleaseStart {
                release,
                level,
                app,
                version,
                from_version,
            } => {
                self.releases.insert(
                    release.clone(),
                    Release {
                        id: release.clone(),
                        level: level.clone(),
                        app: app.clone(),
                        version: version.clone(),
                        from_version: from_version.clone(),
                        state: ReleaseState::Planned,
                        started: at,
                        updated: at,
                        history: vec![ReleaseStep {
                            at,
                            state: ReleaseState::Planned,
                        }],
                    },
                );
            }
            Action::ReleaseProgress { release, state } => {
                if let Some(r) = self.releases.get_mut(release) {
                    r.state = state.clone();
                    r.updated = at;
                    r.history.push(ReleaseStep {
                        at,
                        state: state.clone(),
                    });
                }
            }
            Action::ScaleSet {
                level,
                app,
                component,
                cell,
                replicas,
            } => {
                self.scales
                    .insert(scale_key(level, app, component, cell), *replicas);
            }
            Action::PortOpen { rule } => {
                self.ports.insert(rule.id.clone(), rule.clone());
            }
            Action::PortClose { rule } => {
                self.ports.remove(rule);
            }
            Action::AdminGrant {
                admin,
                name,
                role,
                scope,
                public_key,
                adapters,
            } => {
                self.admins.insert(
                    admin.clone(),
                    AdminInfo {
                        id: admin.clone(),
                        name: name.clone(),
                        role: *role,
                        scope: scope.clone(),
                        public_key: public_key.clone(),
                        adapters: adapters.clone(),
                        granted: at,
                        revoked: None,
                        password_phc: None,
                        totp_sealed: None,
                        credentials_at: None,
                        passkeys: BTreeMap::new(),
                    },
                );
            }
            Action::AdminCredentials {
                admin,
                public_key,
                password_phc,
                totp_sealed,
            } => {
                if let Some(a) = self.admins.get_mut(admin) {
                    if public_key.is_some() {
                        a.public_key = public_key.clone();
                    }
                    a.password_phc = password_phc.clone();
                    a.totp_sealed = totp_sealed.clone();
                    a.credentials_at = Some(at);
                }
            }
            Action::AdminRevoke { admin } => {
                if let Some(a) = self.admins.get_mut(admin) {
                    a.revoked = Some(at);
                }
            }
            Action::SecretsRotate { scope, reason } => {
                self.rotations.push(Rotation {
                    scope: scope.clone(),
                    reason: reason.clone(),
                    at,
                });
            }
            Action::CostSet { item } => {
                self.costs.insert(item.id.clone(), item.clone());
            }
            Action::CostRemove { item } => {
                self.costs.remove(item);
            }
            Action::DnsSet { mode } => self.dns = Some(mode.clone()),
            Action::CertSet { domain, mode } => {
                self.certs.insert(domain.clone(), mode.clone());
            }
            Action::AlertRaise {
                alert,
                cell,
                severity,
                key,
                text,
                server,
            } => {
                self.alerts.insert(
                    alert.clone(),
                    Alert {
                        id: alert.clone(),
                        cell: cell.clone(),
                        severity: *severity,
                        key: key.clone(),
                        text: text.clone(),
                        raised: at,
                        resolved: None,
                        server: server.clone(),
                        acked: None,
                        deliveries: Vec::new(),
                    },
                );
            }
            Action::AlertResolve { alert } => {
                if let Some(a) = self.alerts.get_mut(alert) {
                    a.resolved = Some(at);
                }
            }
            Action::DrillSchedule { drill, kind, at_ms } => {
                self.drills.insert(
                    drill.clone(),
                    Drill {
                        id: drill.clone(),
                        kind: kind.clone(),
                        at_ms: *at_ms,
                        state: DrillState::Scheduled,
                        notices: Vec::new(),
                    },
                );
            }
            Action::DrillUpdate { drill, state } => {
                if let Some(d) = self.drills.get_mut(drill) {
                    d.state = state.clone();
                }
            }
            Action::DrillNotice {
                drill,
                event,
                channel,
                ok,
                detail,
            } => {
                if let Some(d) = self.drills.get_mut(drill) {
                    d.notices.push(DrillNotice {
                        at,
                        event: event.clone(),
                        channel: channel.clone(),
                        ok: *ok,
                        detail: detail.clone(),
                    });
                }
            }
            Action::ChannelTested {
                channel,
                ok,
                detail,
            } => {
                self.channel_tests.push(ChannelTest {
                    at,
                    channel: channel.clone(),
                    server: match &e.author {
                        Author::Node(s) => Some(s.clone()),
                        _ => None,
                    },
                    ok: *ok,
                    detail: detail.clone(),
                });
                let extra = self.channel_tests.len().saturating_sub(CHANNEL_TESTS_KEPT);
                self.channel_tests.drain(..extra);
            }
            Action::GuardianTakeover { cell, guardian } => {
                self.takeovers.push(Takeover {
                    cell: cell.clone(),
                    guardian: guardian.clone(),
                    at,
                });
            }
            Action::UnitHomeSet {
                kind,
                unit,
                cell,
                epoch,
            } => {
                let key = unit_key(kind, unit);
                let newer = self
                    .units
                    .get(&key)
                    .map(|u| *epoch > u.epoch)
                    .unwrap_or(true);
                if newer {
                    self.units.insert(
                        key,
                        UnitHome {
                            kind: kind.clone(),
                            unit: unit.clone(),
                            cell: cell.clone(),
                            epoch: *epoch,
                        },
                    );
                }
            }
            Action::NameClaim { name, unit, cell } => {
                self.names.insert(
                    name.clone(),
                    NameClaim {
                        name: name.clone(),
                        unit: unit.clone(),
                        cell: cell.clone(),
                        at,
                    },
                );
            }
            Action::SettingSet { key, value } => {
                self.settings.insert(key.clone(), value.clone());
            }
            Action::ZitiEnrolled { server, identity } => {
                if let Some(s) = self.servers.get_mut(server) {
                    s.ziti = Some(identity.clone());
                }
            }
            Action::WgKeySet { server, public_key } => {
                if let Some(s) = self.servers.get_mut(server) {
                    s.wg_public = Some(public_key.clone());
                }
            }
            Action::OverlayReady { server } => {
                if let Some(s) = self.servers.get_mut(server) {
                    s.overlay = true;
                }
            }
            Action::TunnelSet { a, b, classes } => {
                let key = tunnel_key(a, b);
                if classes.is_empty() {
                    self.tunnels.remove(&key);
                } else {
                    let (a, b) = if a <= b {
                        (a.clone(), b.clone())
                    } else {
                        (b.clone(), a.clone())
                    };
                    self.tunnels.insert(
                        key,
                        TunnelInfo {
                            a,
                            b,
                            classes: classes.clone(),
                            set: at,
                        },
                    );
                }
            }
            Action::VaultInit { cell, sealed } => {
                if !self.vaults.contains_key(cell) {
                    let by = e.id.origin.clone();
                    self.vaults.insert(
                        cell.clone(),
                        VaultInfo {
                            cell: cell.clone(),
                            sealed: sealed.clone(),
                            by,
                            at,
                        },
                    );
                }
            }
            Action::VaultRekey { cell, sealed } => {
                if let Some(v) = self.vaults.get_mut(cell) {
                    v.sealed = sealed.clone();
                }
            }
            Action::SecretSet {
                level,
                app,
                name,
                version,
            } => {
                self.secrets.insert(
                    secret_key(level, app.as_ref(), name),
                    SecretInfo {
                        level: level.clone(),
                        app: app.clone(),
                        name: name.clone(),
                        version: *version,
                        set: at,
                    },
                );
            }
            Action::SecretRemove { level, app, name } => {
                self.secrets.remove(&secret_key(level, app.as_ref(), name));
            }
            Action::CertIssued {
                domain,
                not_after_ms,
                fingerprint,
                issuer,
                server,
            } => {
                self.cert_status.insert(
                    domain.clone(),
                    CertStatus {
                        domain: domain.clone(),
                        not_after_ms: *not_after_ms,
                        fingerprint: fingerprint.clone(),
                        issuer: issuer.clone(),
                        server: server.clone(),
                        at,
                    },
                );
            }
            Action::BackupDone {
                cell,
                service,
                repo,
                kind,
                ok,
                size_bytes,
                duration_ms,
                detail,
            } => {
                let key = backup_key(cell, service, repo);
                let record = BackupRecord {
                    cell: cell.clone(),
                    service: service.clone(),
                    repo: repo.clone(),
                    kind: *kind,
                    ok: *ok,
                    size_bytes: *size_bytes,
                    duration_ms: *duration_ms,
                    detail: detail.clone(),
                    at,
                };
                if *ok {
                    self.backups_ok.insert(key.clone(), record.clone());
                }
                self.backups.insert(key, record);
            }
            Action::RestoreChecked {
                cell,
                service,
                repo,
                ok,
                duration_ms,
                detail,
            } => {
                self.restores.insert(
                    backup_key(cell, service, repo),
                    RestoreRecord {
                        cell: cell.clone(),
                        service: service.clone(),
                        repo: repo.clone(),
                        ok: *ok,
                        duration_ms: *duration_ms,
                        detail: detail.clone(),
                        at,
                    },
                );
            }
            Action::GuardianReturn { cell } => {
                self.takeovers.retain(|t| &t.cell != cell);
            }
            Action::AlertAck { alert } => {
                if let (Some(a), Author::Admin(admin)) = (self.alerts.get_mut(alert), &e.author) {
                    a.acked = Some(Ack {
                        admin: admin.clone(),
                        at,
                    });
                }
            }
            Action::AlertSent {
                alert,
                channel,
                ok,
                detail,
            } => {
                if let Some(a) = self.alerts.get_mut(alert) {
                    a.deliveries.push(Delivery {
                        channel: channel.clone(),
                        ok: *ok,
                        detail: detail.clone(),
                        at,
                    });
                }
            }
            Action::AlertChannelSet { channel } => {
                self.channels.insert(channel.id.clone(), channel.clone());
            }
            Action::AlertChannelRemove { channel } => {
                self.channels.remove(channel);
            }
            Action::OnDutySet { shifts } => self.duty = shifts.clone(),
            Action::UpgradeStart {
                upgrade,
                version,
                artifacts,
                signature,
            } => {
                self.upgrades.insert(
                    upgrade.clone(),
                    Upgrade {
                        id: upgrade.clone(),
                        version: version.clone(),
                        artifacts: artifacts.clone(),
                        signature: signature.clone(),
                        state: ReleaseState::Planned,
                        started: at,
                        updated: at,
                        history: vec![ReleaseStep {
                            at,
                            state: ReleaseState::Planned,
                        }],
                    },
                );
            }
            Action::UpgradeProgress { upgrade, state } => {
                if let Some(u) = self.upgrades.get_mut(upgrade) {
                    u.state = state.clone();
                    u.updated = at;
                    u.history.push(ReleaseStep {
                        at,
                        state: state.clone(),
                    });
                }
            }
            Action::AdminPasskeyAdd {
                admin,
                credential,
                label,
                passkey,
            } => {
                if let Some(a) = self.admins.get_mut(admin) {
                    a.passkeys.insert(
                        credential.clone(),
                        PasskeyInfo {
                            credential: credential.clone(),
                            label: label.clone(),
                            passkey: passkey.clone(),
                            added: at,
                        },
                    );
                }
            }
            Action::AdminPasskeyRemove { admin, credential } => {
                if let Some(a) = self.admins.get_mut(admin) {
                    a.passkeys.remove(credential);
                }
            }
            Action::NameRelease { name } => {
                self.names.remove(name);
            }
            Action::Note { text } => self.notes.push((at, e.author.clone(), text.clone())),
            Action::Unknown { .. } | Action::BucketHandback { .. } | Action::S3KeysSet { .. } => {}
        }
    }

    pub fn cell_servers<'a>(
        &'a self,
        cell: &'a CellId,
    ) -> impl Iterator<Item = &'a ServerInfo> + 'a {
        self.servers
            .values()
            .filter(move |s| &s.cell == cell && s.state != ServerState::Removed)
    }

    pub fn cell_sites<'a>(&'a self, cell: &'a CellId) -> impl Iterator<Item = &'a SiteInfo> + 'a {
        self.sites.values().filter(move |s| &s.cell == cell)
    }

    pub fn active_alerts(&self) -> impl Iterator<Item = &Alert> {
        self.alerts.values().filter(|a| a.resolved.is_none())
    }

    pub fn home_of(&self, cell: &CellId) -> CellId {
        self.takeovers
            .iter()
            .rev()
            .find(|t| &t.cell == cell)
            .map(|t| t.guardian.clone())
            .unwrap_or_else(|| cell.clone())
    }
}

pub fn scale_key(level: &LevelId, app: &AppId, component: &str, cell: &CellId) -> String {
    format!("{level}/{app}/{component}/{cell}")
}

pub fn unit_key(kind: &str, unit: &str) -> String {
    format!("{kind}/{unit}")
}

fn saw_vv(vv: &VersionVector, id: &EntryId) -> bool {
    vv.get(&id.origin).copied().unwrap_or(0) >= id.seq
}
