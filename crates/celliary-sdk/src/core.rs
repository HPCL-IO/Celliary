use crate::cellmap::{
    CellMap, SignedSection, card_of, check_proof, merge_signatures, quorum, section_of,
    sign_section, valid_signers,
};
use crate::duty::{Config, StoreChoice};
use crate::epoch::{Guard, Home, Place, first_epoch, guard, home_of, next_epoch, place, units_of};
use crate::handoff::{self, Deliver, Enqueued, FeedRecord, ItemType, NewItem, StatusQuery};
use crate::ids::{
    AppRef, Recipient, UnitRef, check_key, check_name, journal_kind, journal_unit_key,
};
use crate::names::{self, Decision, Holder, NameView};
use crate::relocation::{self as rel, Fence, FenceResult, InState, Incoming, RelState, Relocation};
use crate::store::{Batch, Db, FileStore, StoreError};
use crate::wire::*;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use celliary_cell::{Placement, demands_from_state, place as place_all};
use celliary_core::action::{Action, Draft};
use celliary_core::crypto::KeyPair;
use celliary_core::{CellId, CombState, Entry, Role, ServerId, ServerInfo, ServerState};
use celliary_duty::{DutyCtx, DutyError, DutyOutcome, NodeHandle};
use parking_lot::{Mutex, RwLock};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

type PlacementCache = ((usize, u64), Arc<Placement>);

pub type ProofSource = Arc<dyn Fn(&CellId) -> Option<Entry> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SdkError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("the unit lives in cell {} at epoch {}", home.cell, home.epoch)]
    Moved { home: Home },
    #[error("the unit is fenced by relocation {relocation}; retry shortly")]
    Fenced { epoch: u64, relocation: String },
    #[error("this agent knows epoch {known} only; retry shortly")]
    Behind { known: u64 },
    #[error("the name is held by {}/{} in cell {}", holder.kind, holder.unit, holder.cell)]
    Taken { holder: Holder },
    #[error("the unit already exists in cell {} at epoch {}", home.cell, home.epoch)]
    Exists { home: Home },
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("the bundle is larger than {limit} bytes")]
    TooLarge { limit: usize },
    #[error("{0}")]
    Internal(String),
}

impl From<StoreError> for SdkError {
    fn from(e: StoreError) -> Self {
        SdkError::Internal(e.to_string())
    }
}

impl From<crate::ids::IdError> for SdkError {
    fn from(e: crate::ids::IdError) -> Self {
        SdkError::BadRequest(e.to_string())
    }
}

impl SdkError {
    pub fn code(&self) -> &'static str {
        match self {
            SdkError::BadRequest(_) => "bad_request",
            SdkError::NotFound(_) => "not_found",
            SdkError::Forbidden(_) => "forbidden",
            SdkError::Unauthorized(_) => "unauthorized",
            SdkError::Moved { .. } => "moved",
            SdkError::Fenced { .. } => "fenced",
            SdkError::Behind { .. } => "behind",
            SdkError::Taken { .. } => "taken",
            SdkError::Exists { .. } => "exists",
            SdkError::Conflict(_) => "conflict",
            SdkError::Unavailable(_) => "unavailable",
            SdkError::TooLarge { .. } => "too_large",
            SdkError::Internal(_) => "internal",
        }
    }

    pub fn from_code(code: &str, message: String) -> SdkError {
        match code {
            "bad_request" => SdkError::BadRequest(message),
            "not_found" => SdkError::NotFound(message),
            "forbidden" | "unauthorized" => SdkError::Forbidden(message),
            "unavailable" | "behind" | "fenced" => SdkError::Unavailable(message),
            "internal" => SdkError::Internal(message),
            _ => SdkError::Conflict(message),
        }
    }
}

impl From<SdkResult<Value>> for Remote {
    fn from(r: SdkResult<Value>) -> Self {
        match r {
            Ok(value) => Remote::Ok { value },
            Err(e) => Remote::Error {
                code: e.code().to_string(),
                message: e.to_string(),
            },
        }
    }
}

pub type SdkResult<T> = Result<T, SdkError>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitInfo {
    pub kind: String,
    pub unit: String,
    pub home: Option<Home>,
    pub place: PlaceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relocation: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceKind {
    Here,
    Fenced,
    Elsewhere,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedOut {
    pub server: ServerId,
    pub id: u64,
    #[serde(rename = "type")]
    pub kind: ItemType,
    pub from_cell: CellId,
    pub recipient: Recipient,
    pub op: String,
    pub body: Value,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimMode {
    Arbiter,
    Local,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimRecord {
    pub app: AppRef,
    pub space: String,
    pub name: String,
    pub unit: UnitRef,
    pub mode: ClaimMode,
    pub at_ms: u64,
    pub settled_since: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimOutcome {
    pub state: String,
    pub arbiter: Option<CellId>,
    pub cell: CellId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailoverRecord {
    pub app: AppRef,
    pub unit: UnitRef,
    pub from: CellId,
    pub epoch: u64,
    pub at_ms: u64,
}

#[derive(Default)]
struct View {
    unreachable: BTreeSet<CellId>,
    controller: bool,
    ticks: u64,
    last_errors: Vec<String>,
}

pub struct Core {
    pub cfg: Config,
    db: Mutex<Option<Db>>,
    injected: Option<Db>,
    pub(crate) key: OnceLock<KeyPair>,
    pub(crate) node: OnceLock<Arc<dyn NodeHandle>>,
    view: RwLock<View>,
    arbiter: tokio::sync::Mutex<()>,
    ticking: tokio::sync::Mutex<()>,
    proofs: RwLock<BTreeMap<CellId, Entry>>,
    proof_source: Option<ProofSource>,
    sections: RwLock<BTreeMap<CellId, SignedSection>>,
    placement: Mutex<Option<PlacementCache>>,
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, DutyError> {
    serde_json::from_slice(body).map_err(|e| DutyError::BadRequest(e.to_string()))
}

fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>, DutyError> {
    serde_json::to_vec(v).map_err(|e| DutyError::Failed(e.to_string()))
}

fn duty_err(e: SdkError) -> DutyError {
    match e {
        SdkError::BadRequest(m) => DutyError::BadRequest(m),
        SdkError::NotFound(m) => DutyError::NotFound(m),
        SdkError::Forbidden(m) | SdkError::Unauthorized(m) => DutyError::Forbidden(m),
        other => DutyError::Failed(other.to_string()),
    }
}

fn live(s: &ServerInfo) -> bool {
    !matches!(s.state, ServerState::Dead { .. } | ServerState::Removed)
}

pub fn agent_url(address: &str) -> String {
    let a = address.trim();
    if let Ok(sa) = a.parse::<std::net::SocketAddr>() {
        return format!("http://{sa}");
    }
    if let Ok(ip) = a.parse::<std::net::Ipv6Addr>() {
        return format!("http://[{ip}]:{}", crate::duty::AGENT_PORT);
    }
    if a.rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
    {
        return format!("http://{a}");
    }
    format!("http://{a}:{}", crate::duty::AGENT_PORT)
}

impl Core {
    pub fn new(cfg: Config, injected: Option<Db>, proof_source: Option<ProofSource>) -> Self {
        Self {
            cfg,
            db: Mutex::new(None),
            injected,
            key: OnceLock::new(),
            node: OnceLock::new(),
            view: RwLock::new(View::default()),
            arbiter: tokio::sync::Mutex::new(()),
            ticking: tokio::sync::Mutex::new(()),
            proofs: RwLock::new(BTreeMap::new()),
            proof_source,
            sections: RwLock::new(BTreeMap::new()),
            placement: Mutex::new(None),
        }
    }

    pub fn remember(&self, node: &dyn NodeHandle) {
        let _ = self.key.set(node.key());
    }

    pub fn db(&self, node: &dyn NodeHandle) -> SdkResult<Db> {
        if let Some(d) = &self.injected {
            return Ok(d.clone());
        }
        let mut slot = self.db.lock();
        if let Some(d) = slot.as_ref() {
            return Ok(d.clone());
        }
        let memory = match self.cfg.store {
            StoreChoice::Memory => true,
            StoreChoice::File => false,
            StoreChoice::Auto => node.simulated() || node.data_dir().is_none(),
        };
        let db = if memory {
            Db::memory()
        } else {
            let dir = node
                .data_dir()
                .ok_or_else(|| SdkError::Internal("the agent has no data directory".into()))?;
            let store = FileStore::open(dir.join("sdk.redb"))
                .map_err(|e| SdkError::Internal(e.to_string()))?;
            Db::new(Arc::new(store))
        };
        *slot = Some(db.clone());
        Ok(db)
    }

    pub fn unreachable(&self) -> BTreeSet<CellId> {
        self.view.read().unreachable.clone()
    }

    pub fn errors(&self) -> Vec<String> {
        self.view.read().last_errors.clone()
    }

    fn placement(&self, state: &CombState) -> Arc<Placement> {
        let key = (state.applied, state.last.wall_ms);
        let mut slot = self.placement.lock();
        if let Some((k, p)) = slot.as_ref()
            && *k == key
        {
            return p.clone();
        }
        let p = Arc::new(place_all(state, &demands_from_state(state)));
        *slot = Some((key, p.clone()));
        p
    }

    async fn call<T: Serialize, R: DeserializeOwned>(
        &self,
        node: &dyn NodeHandle,
        to: &ServerId,
        call: &str,
        body: &T,
    ) -> Result<R, String> {
        let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let out = if to == &node.server() {
            self.handle_inner(node, to, call, &bytes)
                .await
                .map_err(|e| e.to_string())?
        } else {
            node.call(to, crate::duty::NAME, call, bytes).await?
        };
        serde_json::from_slice(&out).map_err(|e| format!("bad reply to {call}: {e}"))
    }

    fn write(&self, node: &dyn NodeHandle, action: Action) -> SdkResult<Entry> {
        let mut d = Draft::new(action);
        d.split_confirmed = true;
        node.write(d, false)
            .map_err(|e| SdkError::Unavailable(format!("cannot write to the journal: {e}")))
    }

    pub fn unit_info(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        unit: &UnitRef,
    ) -> SdkResult<UnitInfo> {
        unit.check()?;
        let state = node.state();
        let db = self.db(node)?;
        let home = home_of(&state, app, unit);
        let fence = rel::fence_of(&db, app, unit)?;
        let (place, relocation) = match place(
            home.as_ref(),
            &node.cell(),
            fence.as_ref().map(|f| (f.epoch, f.relocation.as_str())),
        ) {
            Place::Here { .. } => (PlaceKind::Here, None),
            Place::Fenced { relocation, .. } => (PlaceKind::Fenced, Some(relocation)),
            Place::Elsewhere { .. } => (PlaceKind::Elsewhere, None),
            Place::Unknown => (PlaceKind::Unknown, None),
        };
        Ok(UnitInfo {
            kind: unit.kind.clone(),
            unit: unit.unit.clone(),
            home,
            place,
            relocation,
        })
    }

    pub fn list_units(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        kind: Option<&str>,
        cell: Option<&CellId>,
        limit: usize,
    ) -> Vec<crate::epoch::UnitView> {
        let state = node.state();
        units_of(&state, Some(app))
            .map(|(_, u)| u)
            .filter(|u| kind.is_none_or(|k| u.kind == k))
            .filter(|u| cell.is_none_or(|c| &u.home == c))
            .take(limit)
            .collect()
    }

    pub fn create_unit(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        unit: &UnitRef,
    ) -> SdkResult<UnitInfo> {
        unit.check()?;
        let state = node.state();
        if let Some(home) = home_of(&state, app, unit) {
            return Err(SdkError::Exists { home });
        }
        self.write(
            node,
            Action::UnitHomeSet {
                kind: journal_kind(app, &unit.kind),
                unit: unit.unit.clone(),
                cell: node.cell(),
                epoch: first_epoch(node.now_ms()),
            },
        )?;
        self.unit_info(node, app, unit)
    }

    pub fn guard(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        unit: &UnitRef,
        epoch: u64,
    ) -> SdkResult<u64> {
        unit.check()?;
        let state = node.state();
        let db = self.db(node)?;
        let fence = rel::fence_of(&db, app, unit)?;
        match guard(
            home_of(&state, app, unit).as_ref(),
            &node.cell(),
            epoch,
            fence.as_ref().map(|f| (f.epoch, f.relocation.as_str())),
        ) {
            Guard::Ok { epoch } => Ok(epoch),
            Guard::Moved { home } => Err(SdkError::Moved { home }),
            Guard::Fenced { epoch, relocation } => Err(SdkError::Fenced { epoch, relocation }),
            Guard::Behind { known } => Err(SdkError::Behind { known }),
            Guard::Unknown => Err(SdkError::NotFound(format!("no unit {unit}"))),
        }
    }

    pub async fn relocate(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        unit: &UnitRef,
        to: &CellId,
        reason: &str,
    ) -> SdkResult<Relocation> {
        unit.check()?;
        let state = node.state();
        let me = node.server();
        let my_cell = node.cell();
        if !state.cells.contains_key(to) {
            return Err(SdkError::BadRequest(format!("there is no cell {to}")));
        }
        let home = home_of(&state, app, unit)
            .ok_or_else(|| SdkError::NotFound(format!("no unit {unit}")))?;
        if home.cell != my_cell {
            return Err(SdkError::Moved { home });
        }
        if to == &my_cell {
            return Err(SdkError::BadRequest(format!(
                "the unit already lives in {to}"
            )));
        }
        if self.unreachable().contains(to) {
            return Err(SdkError::Unavailable(format!(
                "cell {to} cannot be reached now"
            )));
        }
        let db = self.db(node)?;
        if let Some(f) = rel::fence_of(&db, app, unit)?
            && f.epoch == home.epoch
        {
            return Err(SdkError::Fenced {
                epoch: f.epoch,
                relocation: f.relocation,
            });
        }
        if let Some(r) = rel::active_for(&db, app, unit)? {
            return Err(SdkError::Conflict(format!(
                "relocation {} is already moving this unit",
                r.id
            )));
        }
        let now = node.now_ms();
        let r = Relocation {
            id: rel::new_id(&me),
            app: app.clone(),
            unit: unit.clone(),
            from: my_cell,
            to: to.clone(),
            epoch: home.epoch,
            new_epoch: next_epoch(home.epoch, now),
            state: RelState::Fencing,
            coordinator: me,
            target: None,
            digest: None,
            fenced: BTreeSet::new(),
            reason: reason.to_string(),
            abort: false,
            recorded: false,
            started_ms: now,
            updated_ms: now,
            error: None,
        };
        rel::save(&db, &r)?;
        let r = self.advance(node, &db, &state, r).await;
        Ok(r)
    }

    pub async fn relocation(&self, node: &dyn NodeHandle, id: &str) -> SdkResult<Relocation> {
        let coordinator = rel::coordinator_of(id)
            .ok_or_else(|| SdkError::BadRequest(format!("bad relocation id {id}")))?;
        if coordinator == node.server() {
            let db = self.db(node)?;
            return rel::load(&db, id)?
                .ok_or_else(|| SdkError::NotFound(format!("no relocation {id}")));
        }
        match self
            .call::<_, RGetReply>(
                node,
                &coordinator,
                call::RGET,
                &IdReq { id: id.to_string() },
            )
            .await
        {
            Ok(RGetReply::Found { relocation }) => Ok(*relocation),
            Ok(RGetReply::Unknown) => Err(SdkError::NotFound(format!("no relocation {id}"))),
            Err(e) => Err(SdkError::Unavailable(format!(
                "cannot reach {coordinator}: {e}"
            ))),
        }
    }

    pub async fn upload_bundle(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        id: &str,
        bundle: &str,
        digest: Option<String>,
    ) -> SdkResult<()> {
        let r = self.relocation(node, id).await?;
        if &r.app != app {
            return Err(SdkError::Forbidden(
                "the relocation belongs to another application".into(),
            ));
        }
        let coordinator = r.coordinator.clone();
        let reply: BundleReply = self
            .call(
                node,
                &coordinator,
                call::BUNDLE,
                &BundleReq {
                    id: id.to_string(),
                    bundle: bundle.to_string(),
                    digest,
                },
            )
            .await
            .map_err(SdkError::Unavailable)?;
        match reply {
            BundleReply::Stored => Ok(()),
            BundleReply::WrongState { state } => Err(SdkError::Conflict(format!(
                "relocation {id} is {state}, not waiting for a bundle"
            ))),
            BundleReply::BadDigest => Err(SdkError::BadRequest(
                "the bundle does not match its digest".into(),
            )),
            BundleReply::TooLarge { limit } => Err(SdkError::TooLarge { limit }),
            BundleReply::Unknown => Err(SdkError::NotFound(format!("no relocation {id}"))),
        }
    }

    pub async fn imported(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        id: &str,
        server: &ServerId,
    ) -> SdkResult<RStatus> {
        let st: RStatus = self
            .call(node, server, call::IMPORTED, &IdReq { id: id.to_string() })
            .await
            .map_err(SdkError::Unavailable)?;
        let _ = app;
        match st {
            RStatus::Active => Ok(st),
            RStatus::Cancelled => Err(SdkError::Conflict(format!(
                "relocation {id} was cancelled; discard the imported unit"
            ))),
            RStatus::Unknown => Err(SdkError::NotFound(format!(
                "no incoming relocation {id} on {server}"
            ))),
            RStatus::Importing => Err(SdkError::Unavailable(
                "the import could not be recorded; retry".into(),
            )),
        }
    }

    pub async fn abort(
        &self,
        node: &dyn NodeHandle,
        app: Option<&AppRef>,
        id: &str,
    ) -> SdkResult<Relocation> {
        let r = self.relocation(node, id).await?;
        if app.is_some_and(|a| a != &r.app) {
            return Err(SdkError::Forbidden(
                "the relocation belongs to another application".into(),
            ));
        }
        let coordinator = r.coordinator.clone();
        match self
            .call::<_, RGetReply>(
                node,
                &coordinator,
                call::ABORT,
                &IdReq { id: id.to_string() },
            )
            .await
        {
            Ok(RGetReply::Found { relocation }) => Ok(*relocation),
            Ok(RGetReply::Unknown) => Err(SdkError::NotFound(format!("no relocation {id}"))),
            Err(e) => Err(SdkError::Unavailable(e)),
        }
    }

    pub async fn failover(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        unit: &UnitRef,
        force: bool,
    ) -> SdkResult<UnitInfo> {
        unit.check()?;
        let state = node.state();
        let my_cell = node.cell();
        let home = home_of(&state, app, unit)
            .ok_or_else(|| SdkError::NotFound(format!("no unit {unit}")))?;
        if home.cell == my_cell {
            return Err(SdkError::BadRequest(
                "the unit already lives in this cell".into(),
            ));
        }
        let guards = state
            .cells
            .get(&home.cell)
            .is_some_and(|c| c.guardians.iter().any(|g| g.cell == my_cell));
        if !guards && !force {
            return Err(SdkError::Forbidden(format!(
                "cell {my_cell} is not a guardian of {}",
                home.cell
            )));
        }
        let taken = state
            .takeovers
            .iter()
            .any(|t| t.cell == home.cell && t.guardian == my_cell);
        if !taken && !force && !self.unreachable().contains(&home.cell) {
            return Err(SdkError::Conflict(format!(
                "cell {} is reachable; relocate the unit instead of failing it over",
                home.cell
            )));
        }
        let db = self.db(node)?;
        let epoch = next_epoch(home.epoch, node.now_ms());
        self.write(
            node,
            Action::UnitHomeSet {
                kind: journal_kind(app, &unit.kind),
                unit: unit.unit.clone(),
                cell: my_cell,
                epoch,
            },
        )?;
        let mut b = Batch::new();
        b.put(
            failover_key(app, unit),
            &FailoverRecord {
                app: app.clone(),
                unit: unit.clone(),
                from: home.cell,
                epoch,
                at_ms: node.now_ms(),
            },
        );
        db.commit(b)?;
        self.unit_info(node, app, unit)
    }

    pub fn name(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        space: &str,
        name: &str,
    ) -> SdkResult<NameView> {
        check_name("space", space)?;
        check_key("name", name)?;
        let state = node.state();
        let journal = names::journal_of(app, space, name);
        let holder = names::holder_of(&state, &journal)
            .ok_or_else(|| SdkError::NotFound(format!("nobody holds {space}/{name}")))?;
        let at_ms = state.names.get(&journal).map(|c| c.at.wall_ms).unwrap_or(0);
        Ok(NameView {
            space: space.to_string(),
            name: name.to_string(),
            holder,
            at_ms,
            arbiter: names::arbiter(&state, &journal),
        })
    }

    pub async fn claim(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        space: &str,
        name: &str,
        unit: &UnitRef,
    ) -> SdkResult<ClaimOutcome> {
        check_name("space", space)?;
        check_key("name", name)?;
        unit.check()?;
        let state = node.state();
        let journal = names::journal_of(app, space, name);
        let arbiter = names::arbiter(&state, &journal);
        let req = ClaimReq {
            app: app.clone(),
            space: space.to_string(),
            name: name.to_string(),
            unit: unit.clone(),
            cell: home_of(&state, app, unit)
                .map(|h| h.cell)
                .unwrap_or_else(|| node.cell()),
        };
        let outcome = |s: &str| ClaimOutcome {
            state: s.to_string(),
            arbiter: arbiter.clone(),
            cell: req.cell.clone(),
        };
        let Some(arb) = arbiter.clone() else {
            return Err(SdkError::Unavailable("the comb has no cells".into()));
        };
        let mut answered = false;
        let cut = self.unreachable().contains(&arb) && arb != node.cell();
        for v in voters(&state, &arb).into_iter().filter(|_| !cut) {
            match self
                .call::<_, ClaimReply>(node, &v, call::CLAIM, &req)
                .await
            {
                Ok(ClaimReply::Granted) => return Ok(outcome("held")),
                Ok(ClaimReply::AlreadyYours) => return Ok(outcome("held")),
                Ok(ClaimReply::Taken { holder }) => return Err(SdkError::Taken { holder }),
                Ok(ClaimReply::Failed { reason }) => return Err(SdkError::Unavailable(reason)),
                Ok(ClaimReply::NotController) => answered = true,
                Err(_) => {}
            }
        }
        if answered {
            return Err(SdkError::Unavailable(format!(
                "the arbiter cell {arb} has no controller right now; retry"
            )));
        }
        let _g = self.arbiter.lock().await;
        let state = node.state();
        match names::decide(&state, &journal, unit) {
            Decision::Taken { holder } => Err(SdkError::Taken { holder }),
            Decision::AlreadyYours => Ok(outcome("held")),
            Decision::Grant => {
                self.write(
                    node,
                    Action::NameClaim {
                        name: journal.clone(),
                        unit: unit.key(),
                        cell: req.cell.clone(),
                    },
                )?;
                self.record_claim(node, &req, ClaimMode::Local)?;
                Ok(outcome("provisional"))
            }
        }
    }

    fn record_claim(
        &self,
        node: &dyn NodeHandle,
        req: &ClaimReq,
        mode: ClaimMode,
    ) -> SdkResult<()> {
        let db = self.db(node)?;
        let journal = names::journal_of(&req.app, &req.space, &req.name);
        let mut b = Batch::new();
        b.put(
            claim_key(&journal, &req.unit),
            &ClaimRecord {
                app: req.app.clone(),
                space: req.space.clone(),
                name: req.name.clone(),
                unit: req.unit.clone(),
                mode,
                at_ms: node.now_ms(),
                settled_since: None,
            },
        );
        db.commit(b)?;
        Ok(())
    }

    async fn arbitrate(&self, node: &dyn NodeHandle, req: &ClaimReq) -> ClaimReply {
        if !node.is_controller() {
            return ClaimReply::NotController;
        }
        let _g = self.arbiter.lock().await;
        let state = node.state();
        let journal = names::journal_of(&req.app, &req.space, &req.name);
        match names::decide(&state, &journal, &req.unit) {
            Decision::Taken { holder } => ClaimReply::Taken { holder },
            Decision::AlreadyYours => ClaimReply::AlreadyYours,
            Decision::Grant => {
                if let Err(e) = self.write(
                    node,
                    Action::NameClaim {
                        name: journal,
                        unit: req.unit.key(),
                        cell: req.cell.clone(),
                    },
                ) {
                    return ClaimReply::Failed {
                        reason: e.to_string(),
                    };
                }
                match self.record_claim(node, req, ClaimMode::Arbiter) {
                    Ok(()) => ClaimReply::Granted,
                    Err(e) => ClaimReply::Failed {
                        reason: e.to_string(),
                    },
                }
            }
        }
    }

    async fn arbitrate_release(
        &self,
        node: &dyn NodeHandle,
        req: &ClaimReq,
        local: bool,
    ) -> ReleaseReply {
        if !local && !node.is_controller() {
            return ReleaseReply::NotController;
        }
        let _g = self.arbiter.lock().await;
        let state = node.state();
        let journal = names::journal_of(&req.app, &req.space, &req.name);
        match names::holder_of(&state, &journal) {
            None => ReleaseReply::Absent,
            Some(h) if h.kind != req.unit.kind || h.unit != req.unit.unit => {
                ReleaseReply::NotHolder { holder: h }
            }
            Some(_) => match self.write(node, Action::NameRelease { name: journal }) {
                Ok(_) => ReleaseReply::Released,
                Err(e) => ReleaseReply::Failed {
                    reason: e.to_string(),
                },
            },
        }
    }

    pub async fn release(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        space: &str,
        name: &str,
        unit: &UnitRef,
    ) -> SdkResult<()> {
        check_name("space", space)?;
        check_key("name", name)?;
        unit.check()?;
        let state = node.state();
        let journal = names::journal_of(app, space, name);
        let req = ClaimReq {
            app: app.clone(),
            space: space.to_string(),
            name: name.to_string(),
            unit: unit.clone(),
            cell: node.cell(),
        };
        let arb = names::arbiter(&state, &journal)
            .ok_or_else(|| SdkError::Unavailable("the comb has no cells".into()))?;
        let mut answered = false;
        let mut reply = None;
        let cut = self.unreachable().contains(&arb) && arb != node.cell();
        for v in voters(&state, &arb).into_iter().filter(|_| !cut) {
            match self
                .call::<_, ReleaseReply>(node, &v, call::RELEASE, &req)
                .await
            {
                Ok(ReleaseReply::NotController) => answered = true,
                Ok(r) => {
                    reply = Some(r);
                    break;
                }
                Err(_) => {}
            }
        }
        let reply = match reply {
            Some(r) => r,
            None if answered => {
                return Err(SdkError::Unavailable(format!(
                    "the arbiter cell {arb} has no controller right now; retry"
                )));
            }
            None => self.arbitrate_release(node, &req, true).await,
        };
        match reply {
            ReleaseReply::Released | ReleaseReply::Absent => Ok(()),
            ReleaseReply::NotHolder { holder } => Err(SdkError::Taken { holder }),
            ReleaseReply::NotController => Err(SdkError::Unavailable("retry".into())),
            ReleaseReply::Failed { reason } => Err(SdkError::Unavailable(reason)),
        }
    }

    pub fn send(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        recipient: &Recipient,
        op: &str,
        body: Value,
        kind: ItemType,
    ) -> SdkResult<Enqueued> {
        recipient.check()?;
        crate::ids::check_op(op)?;
        let state = node.state();
        let to = match recipient {
            Recipient::Cell(c) => {
                if !state.cells.contains_key(c) {
                    return Err(SdkError::BadRequest(format!("there is no cell {c}")));
                }
                c.clone()
            }
            Recipient::Unit(u) => home_of(&state, app, u)
                .map(|h| h.cell)
                .ok_or_else(|| SdkError::NotFound(format!("no unit {u}")))?,
        };
        let size = serde_json::to_vec(&body).map(|v| v.len()).unwrap_or(0);
        if size > self.cfg.max_item_bytes {
            return Err(SdkError::TooLarge {
                limit: self.cfg.max_item_bytes,
            });
        }
        let db = self.db(node)?;
        Ok(handoff::enqueue(
            &db,
            NewItem {
                origin: &node.server(),
                from_cell: &node.cell(),
                app,
                to_cell: &to,
                recipient,
                op,
                kind,
                body,
                now_ms: node.now_ms(),
                hops: 0,
            },
        )?)
    }

    fn feed_out(server: &ServerId, r: FeedRecord) -> FeedOut {
        FeedOut {
            server: server.clone(),
            id: r.id,
            kind: r.item.kind,
            from_cell: r.item.from_cell,
            recipient: r.item.recipient,
            op: r.item.op,
            body: r.item.body,
            at_ms: r.item.at_ms,
        }
    }

    pub async fn pull(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        limit: usize,
    ) -> SdkResult<Vec<FeedOut>> {
        let limit = limit.clamp(1, 500);
        let state = node.state();
        let me = node.server();
        let db = self.db(node)?;
        let mut out: Vec<FeedOut> =
            handoff::pull(&db, app, limit, node.now_ms(), self.cfg.lease_ms)?
                .into_iter()
                .map(|r| Self::feed_out(&me, r))
                .collect();
        let placement = self.placement(&state);
        if out.len() < limit
            && let Some(h) = handoff::holder(&state, &placement, app, &node.cell())
            && h != me
        {
            let reply: PullReply = self
                .call(
                    node,
                    &h,
                    call::PULL,
                    &PullReq {
                        app: app.clone(),
                        limit: limit - out.len(),
                    },
                )
                .await
                .map_err(|e| {
                    SdkError::Unavailable(format!("cannot reach the feed holder {h}: {e}"))
                })?;
            out.extend(reply.items.into_iter().map(|r| Self::feed_out(&h, r)));
        }
        Ok(out)
    }

    pub async fn ack(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        items: &[(ServerId, u64)],
    ) -> SdkResult<usize> {
        let mut by: BTreeMap<ServerId, Vec<u64>> = BTreeMap::new();
        for (s, id) in items {
            by.entry(s.clone()).or_default().push(*id);
        }
        let mut n = 0;
        for (server, ids) in by {
            let reply: AckReply = self
                .call(
                    node,
                    &server,
                    call::ACK,
                    &AckReq {
                        app: app.clone(),
                        ids,
                    },
                )
                .await
                .map_err(|e| SdkError::Unavailable(format!("cannot reach {server}: {e}")))?;
            n += reply.acked;
        }
        Ok(n)
    }

    pub fn add_proofs(&self, state: &CombState, proofs: impl IntoIterator<Item = Entry>) -> usize {
        let Some(root) = state.comb.as_ref().map(|c| c.root_public.clone()) else {
            return 0;
        };
        let mut n = 0;
        let mut all = self.proofs.write();
        for e in proofs {
            if let Action::CellCreate { cell, .. } = &e.action
                && check_proof(&root, cell, &e).is_ok()
            {
                let newer = all.get(cell).is_none_or(|old| old.hlc < e.hlc);
                if newer {
                    all.insert(cell.clone(), e);
                    n += 1;
                }
            }
        }
        n
    }

    fn proof(&self, cell: &CellId) -> Option<Entry> {
        if let Some(p) = self.proofs.read().get(cell) {
            return Some(p.clone());
        }
        self.proof_source.as_ref().and_then(|f| f(cell))
    }

    pub fn proofs(&self) -> BTreeMap<CellId, Entry> {
        self.proofs.read().clone()
    }

    async fn own_section(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        cell: &CellId,
    ) -> Option<SignedSection> {
        let me = node.server();
        let info = state.servers.get(&me)?;
        if &info.cell != cell || !info.has(Role::Voter) || info.state != ServerState::Active {
            return None;
        }
        let section = section_of(state, cell, node.now_ms());
        if let Some(cached) = self.sections.read().get(cell)
            && cached.section == section
            && valid_signers(cached).len() >= quorum(section.voters.len())
        {
            return Some(cached.clone());
        }
        let mut signed = SignedSection {
            signatures: vec![sign_section(&node.key(), &me, &section)],
            section: section.clone(),
        };
        let need = quorum(section.voters.len());
        for v in &section.voters {
            if valid_signers(&signed).len() >= need {
                break;
            }
            if v.server == me {
                continue;
            }
            if let Ok(SignReply {
                signature: Some(sig),
            }) = self
                .call::<_, SignReply>(
                    node,
                    &v.server,
                    call::SIGN,
                    &SignReq {
                        section: section.clone(),
                    },
                )
                .await
            {
                let other = SignedSection {
                    section: section.clone(),
                    signatures: vec![sig],
                };
                merge_signatures(&mut signed, &other);
            }
        }
        if valid_signers(&signed).len() >= need {
            self.sections.write().insert(cell.clone(), signed.clone());
        }
        Some(signed)
    }

    async fn fetch_section(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        cell: &CellId,
    ) -> Option<SignedSection> {
        let now = node.now_ms();
        if let Some(cached) = self.sections.read().get(cell)
            && cached.section.expires_ms > now + 24 * 3_600_000
            && cached.section == section_of(state, cell, now)
        {
            return Some(cached.clone());
        }
        if let Some(own) = self.own_section(node, state, cell).await {
            return Some(own);
        }
        let mut best: Option<SignedSection> = None;
        if !self.unreachable().contains(cell) || cell == &node.cell() {
            for v in voters(state, cell) {
                if let Ok(reply) = self
                    .call::<_, SectionReply>(
                        node,
                        &v,
                        call::SECTION,
                        &SectionReq { cell: cell.clone() },
                    )
                    .await
                {
                    if let Some(p) = reply.proof {
                        self.add_proofs(state, [p]);
                    }
                    if let Some(s) = reply.section
                        && &s.section.cell == cell
                        && valid_signers(&s).len() >= quorum(s.section.voters.len())
                    {
                        best = Some(s);
                        break;
                    }
                }
            }
        }
        match best {
            Some(s) => {
                self.sections.write().insert(cell.clone(), s.clone());
                Some(s)
            }
            None => self
                .sections
                .read()
                .get(cell)
                .filter(|s| s.section.expires_ms > now)
                .cloned(),
        }
    }

    pub async fn cellmap(&self, node: &dyn NodeHandle) -> SdkResult<CellMap> {
        let state = node.state();
        let comb = state
            .comb
            .as_ref()
            .ok_or_else(|| SdkError::Unavailable("the comb is not initialised here yet".into()))?;
        let mut cells = Vec::new();
        for cell in state.cells.keys() {
            let Some(mut card) = card_of(&state, cell) else {
                continue;
            };
            card.proof = self.proof(cell);
            card.section = self.fetch_section(node, &state, cell).await;
            cells.push(card);
        }
        Ok(CellMap {
            comb: comb.id.to_string(),
            root_public: comb.root_public.clone(),
            issued_ms: node.now_ms(),
            cells,
        })
    }

    pub async fn handle(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
        call: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        self.handle_inner(node, &from.id, call, body).await
    }

    fn handle_inner<'a>(
        &'a self,
        node: &'a dyn NodeHandle,
        from: &'a ServerId,
        name: &'a str,
        body: &'a [u8],
    ) -> futures::future::BoxFuture<'a, Result<Vec<u8>, DutyError>> {
        Box::pin(self.dispatch(node, from, name, body))
    }

    async fn dispatch(
        &self,
        node: &dyn NodeHandle,
        from: &ServerId,
        name: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DutyError> {
        self.remember(node);
        let db = self.db(node).map_err(duty_err)?;
        let now = node.now_ms();
        let state = node.state();
        let my_cell = node.cell();
        let same_cell = state.servers.get(from).is_some_and(|s| s.cell == my_cell);
        let need_same_cell = || {
            if same_cell {
                Ok(())
            } else {
                Err(DutyError::Forbidden(format!(
                    "{name} is answered only to servers of cell {my_cell}"
                )))
            }
        };
        match name {
            call::FENCE => {
                need_same_cell()?;
                let req: FenceReq = decode(body)?;
                encode(&rel::fence(&db, &req.fence).map_err(|e| DutyError::Failed(e.to_string()))?)
            }
            call::UNFENCE => {
                need_same_cell()?;
                let req: UnfenceReq = decode(body)?;
                let ok = rel::unfence(
                    &db,
                    &req.app,
                    &req.unit,
                    &req.relocation,
                    req.moved_to.as_ref(),
                    now,
                )
                .map_err(|e| DutyError::Failed(e.to_string()))?;
                encode(&json!({ "ok": ok }))
            }
            call::OFFER => {
                let req: OfferReq = decode(body)?;
                encode(&self.offer(node, &db, from, req).map_err(duty_err)?)
            }
            call::RSTATUS => {
                let req: IdReq = decode(body)?;
                let st = match rel::incoming(&db, &req.id)
                    .map_err(|e| DutyError::Failed(e.to_string()))?
                {
                    None => RStatus::Unknown,
                    Some(i) => in_status(i.state),
                };
                encode(&st)
            }
            call::CANCEL => {
                let req: IdReq = decode(body)?;
                encode(&self.cancel_incoming(node, &db, &req.id).map_err(duty_err)?)
            }
            call::IMPORTED => {
                need_same_cell()?;
                let req: IdReq = decode(body)?;
                encode(&self.activate(node, &db, &req.id).map_err(duty_err)?)
            }
            call::BUNDLE => {
                need_same_cell()?;
                let req: BundleReq = decode(body)?;
                encode(&self.store_bundle(&db, req, now).map_err(duty_err)?)
            }
            call::RGET => {
                let req: IdReq = decode(body)?;
                let r = rel::load(&db, &req.id).map_err(|e| DutyError::Failed(e.to_string()))?;
                encode(&match r {
                    Some(r) => RGetReply::Found {
                        relocation: Box::new(r),
                    },
                    None => RGetReply::Unknown,
                })
            }
            call::ABORT => {
                need_same_cell()?;
                let req: IdReq = decode(body)?;
                let r = rel::load(&db, &req.id).map_err(|e| DutyError::Failed(e.to_string()))?;
                encode(&match r {
                    Some(mut r) => {
                        if !r.state.finished() && r.state != RelState::Activated {
                            r.abort = true;
                            r.updated_ms = now;
                            rel::save(&db, &r).map_err(|e| DutyError::Failed(e.to_string()))?;
                            r = self.advance(node, &db, &state, r).await;
                        }
                        RGetReply::Found {
                            relocation: Box::new(r),
                        }
                    }
                    None => RGetReply::Unknown,
                })
            }
            call::DELIVER => {
                let req: Deliver = decode(body)?;
                let upto = handoff::receive(&db, &req, now)
                    .map_err(|e| DutyError::Failed(e.to_string()))?;
                encode(&DeliverReply {
                    accepted_upto: upto,
                })
            }
            call::HSTATUS => {
                let req: StatusQuery = decode(body)?;
                encode(&handoff::status(&db, &req).map_err(|e| DutyError::Failed(e.to_string()))?)
            }
            call::PULL => {
                need_same_cell()?;
                let req: PullReq = decode(body)?;
                let items = handoff::pull(
                    &db,
                    &req.app,
                    req.limit.clamp(1, 500),
                    now,
                    self.cfg.lease_ms,
                )
                .map_err(|e| DutyError::Failed(e.to_string()))?;
                encode(&PullReply { items })
            }
            call::ACK => {
                need_same_cell()?;
                let req: AckReq = decode(body)?;
                let acked = handoff::ack(&db, &req.app, &req.ids, now)
                    .map_err(|e| DutyError::Failed(e.to_string()))?;
                encode(&AckReply { acked })
            }
            call::CLAIM => {
                let req: ClaimReq = decode(body)?;
                encode(&self.arbitrate(node, &req).await)
            }
            call::RELEASE => {
                let req: ClaimReq = decode(body)?;
                encode(&self.arbitrate_release(node, &req, false).await)
            }
            call::SECTION => {
                let req: SectionReq = decode(body)?;
                let section = self.own_section(node, &state, &req.cell).await;
                encode(&SectionReply {
                    section,
                    proof: self.proof(&req.cell),
                })
            }
            call::SIGN => {
                need_same_cell()?;
                let req: SignReq = decode(body)?;
                let me = node.server();
                let mine = section_of(&state, &req.section.cell, now);
                let voter = state.servers.get(&me).is_some_and(|s| {
                    s.cell == req.section.cell
                        && s.has(Role::Voter)
                        && s.state == ServerState::Active
                });
                let signature =
                    (voter && mine == req.section).then(|| sign_section(&node.key(), &me, &mine));
                encode(&SignReply { signature })
            }
            call::PROOFS => encode(&ProofsReply {
                proofs: self.proofs(),
            }),
            call::QUEUES => {
                need_same_cell()?;
                encode(&self.queues(node, &db).map_err(duty_err)?)
            }
            call::RELOCATE => {
                let req: RemoteUnit = decode(body)?;
                let to = req
                    .to
                    .clone()
                    .ok_or_else(|| DutyError::BadRequest("missing to".into()))?;
                encode(&Remote::from(
                    self.relocate(node, &req.app, &req.unit, &to, &req.reason)
                        .await
                        .map(|r| val(&r)),
                ))
            }
            call::FAILOVER => {
                let req: RemoteUnit = decode(body)?;
                encode(&Remote::from(
                    self.failover(node, &req.app, &req.unit, req.force)
                        .await
                        .map(|r| val(&r)),
                ))
            }
            other => Err(DutyError::NotFound(format!("sdk/{other}"))),
        }
    }

    fn store_bundle(&self, db: &Db, req: BundleReq, now: u64) -> SdkResult<BundleReply> {
        let Some(mut r) = rel::load(db, &req.id)? else {
            return Ok(BundleReply::Unknown);
        };
        let bytes = B64
            .decode(req.bundle.as_bytes())
            .map_err(|e| SdkError::BadRequest(format!("the bundle is not base64: {e}")))?;
        if bytes.len() > self.cfg.max_bundle_bytes {
            return Ok(BundleReply::TooLarge {
                limit: self.cfg.max_bundle_bytes,
            });
        }
        let digest = rel::digest(&bytes);
        if req.digest.as_ref().is_some_and(|d| d != &digest) {
            return Ok(BundleReply::BadDigest);
        }
        if r.state != RelState::Exporting {
            if r.digest.as_ref() == Some(&digest) {
                return Ok(BundleReply::Stored);
            }
            return Ok(BundleReply::WrongState {
                state: format!("{:?}", r.state).to_lowercase(),
            });
        }
        rel::put_bundle(db, &req.id, &req.bundle)?;
        r.digest = Some(digest);
        r.state = RelState::Shipping;
        r.updated_ms = now;
        rel::save(db, &r)?;
        Ok(BundleReply::Stored)
    }

    fn offer(
        &self,
        node: &dyn NodeHandle,
        db: &Db,
        from: &ServerId,
        req: OfferReq,
    ) -> SdkResult<OfferReply> {
        let my_cell = node.cell();
        let inc = req.incoming;
        if inc.to != my_cell {
            return Ok(OfferReply::Refused {
                reason: format!("this server is in {my_cell}, not {}", inc.to),
            });
        }
        if &inc.coordinator != from {
            return Ok(OfferReply::Refused {
                reason: "the offer must come from its coordinator".into(),
            });
        }
        let _g = db.lock();
        if let Some(found) = rel::incoming(db, &inc.id)? {
            return Ok(match found.state {
                InState::Importing => OfferReply::Accepted,
                InState::Active => OfferReply::Active,
                InState::Cancelled => OfferReply::Cancelled,
            });
        }
        drop(_g);
        let bytes = B64
            .decode(req.bundle.as_bytes())
            .map_err(|e| SdkError::BadRequest(format!("the bundle is not base64: {e}")))?;
        if bytes.len() > self.cfg.max_bundle_bytes {
            return Ok(OfferReply::Refused {
                reason: format!(
                    "the bundle is larger than {} bytes",
                    self.cfg.max_bundle_bytes
                ),
            });
        }
        if rel::digest(&bytes) != inc.digest {
            return Ok(OfferReply::Refused {
                reason: "the bundle does not match its digest".into(),
            });
        }
        let now = node.now_ms();
        let me = node.server();
        let record = Incoming {
            state: InState::Importing,
            at_ms: now,
            ..inc.clone()
        };
        let mut extra = Batch::new();
        extra.put(format!("r.dst/{}", inc.id), &record);
        handoff::enqueue_with(
            db,
            NewItem {
                origin: &me,
                from_cell: &my_cell,
                app: &inc.app,
                to_cell: &my_cell,
                recipient: &Recipient::Cell(my_cell.clone()),
                op: &format!("import/{}", inc.id),
                kind: ItemType::Import,
                body: json!({
                    "relocation": inc.id,
                    "kind": inc.unit.kind,
                    "unit": inc.unit.unit,
                    "epoch": inc.new_epoch,
                    "from": inc.from,
                    "digest": inc.digest,
                    "bundle": req.bundle,
                    "server": me,
                }),
                now_ms: now,
                hops: 0,
            },
            extra,
        )?;
        Ok(OfferReply::Accepted)
    }

    fn cancel_incoming(&self, node: &dyn NodeHandle, db: &Db, id: &str) -> SdkResult<RStatus> {
        let _g = db.lock();
        match rel::incoming(db, id)? {
            Some(i) if i.state == InState::Active => Ok(RStatus::Active),
            Some(mut i) => {
                i.state = InState::Cancelled;
                i.at_ms = node.now_ms();
                rel::save_incoming(db, &i)?;
                Ok(RStatus::Cancelled)
            }
            None => {
                let Some(coordinator) = rel::coordinator_of(id) else {
                    return Ok(RStatus::Unknown);
                };
                let placeholder = Incoming {
                    id: id.to_string(),
                    app: AppRef::parse("unknown", "unknown").expect("valid ids"),
                    unit: UnitRef::new("unknown", "unknown").expect("valid ids"),
                    from: node.cell(),
                    to: node.cell(),
                    new_epoch: 0,
                    coordinator,
                    digest: String::new(),
                    state: InState::Cancelled,
                    at_ms: node.now_ms(),
                };
                rel::save_incoming(db, &placeholder)?;
                Ok(RStatus::Cancelled)
            }
        }
    }

    fn activate(&self, node: &dyn NodeHandle, db: &Db, id: &str) -> SdkResult<RStatus> {
        let _g = db.lock();
        let Some(mut i) = rel::incoming(db, id)? else {
            return Ok(RStatus::Unknown);
        };
        match i.state {
            InState::Active => return Ok(RStatus::Active),
            InState::Cancelled => return Ok(RStatus::Cancelled),
            InState::Importing => {}
        }
        let state = node.state();
        let known = home_of(&state, &i.app, &i.unit)
            .map(|h| h.epoch)
            .unwrap_or(0);
        if known < i.new_epoch {
            self.write(
                node,
                Action::UnitHomeSet {
                    kind: journal_kind(&i.app, &i.unit.kind),
                    unit: i.unit.unit.clone(),
                    cell: node.cell(),
                    epoch: i.new_epoch,
                },
            )?;
        }
        i.state = InState::Active;
        i.at_ms = node.now_ms();
        rel::save_incoming(db, &i)?;
        Ok(RStatus::Active)
    }

    pub async fn advance(
        &self,
        node: &dyn NodeHandle,
        db: &Db,
        state: &CombState,
        mut r: Relocation,
    ) -> Relocation {
        let before = r.clone();
        let now = node.now_ms();
        let home = home_of(state, &r.app, &r.unit);
        match r.state {
            RelState::Fencing => {
                let current = home.as_ref()
                    == Some(&Home {
                        cell: r.from.clone(),
                        epoch: r.epoch,
                    });
                if r.abort || !current {
                    if !current {
                        r.error = Some("the unit changed home or epoch before the move".into());
                    }
                    r.state = RelState::Aborting;
                } else {
                    let targets: Vec<ServerId> = state
                        .cell_servers(&r.from)
                        .filter(|s| live(s))
                        .map(|s| s.id.clone())
                        .filter(|s| !r.fenced.contains(s))
                        .collect();
                    let fence = Fence {
                        app: r.app.clone(),
                        unit: r.unit.clone(),
                        epoch: r.epoch,
                        relocation: r.id.clone(),
                        coordinator: r.coordinator.clone(),
                        to: r.to.clone(),
                        at_ms: now,
                    };
                    let calls = targets.iter().map(|t| {
                        let req = FenceReq {
                            fence: fence.clone(),
                        };
                        async move {
                            (
                                t.clone(),
                                self.call::<_, FenceResult>(node, t, call::FENCE, &req)
                                    .await,
                            )
                        }
                    });
                    let mut busy = None;
                    let mut missing = Vec::new();
                    for (t, res) in futures::future::join_all(calls).await {
                        match res {
                            Ok(FenceResult::Fenced) => {
                                r.fenced.insert(t);
                            }
                            Ok(FenceResult::Busy { relocation }) => busy = Some(relocation),
                            Err(e) => missing.push(format!("{t}: {e}")),
                        }
                    }
                    if let Some(other) = busy {
                        r.error = Some(format!("relocation {other} holds the unit"));
                        r.state = RelState::Aborting;
                    } else if missing.is_empty() {
                        let sent = self.send(
                            node,
                            &r.app,
                            &Recipient::Cell(r.from.clone()),
                            &format!("export/{}", r.id),
                            json!({
                                "relocation": r.id,
                                "kind": r.unit.kind,
                                "unit": r.unit.unit,
                                "epoch": r.epoch,
                                "to": r.to,
                            }),
                            ItemType::Export,
                        );
                        match sent {
                            Ok(_) => r.state = RelState::Exporting,
                            Err(e) => r.error = Some(e.to_string()),
                        }
                    } else if now.saturating_sub(r.started_ms) > self.cfg.fence_timeout_ms {
                        r.error = Some(format!(
                            "could not fence every server: {}",
                            missing.join("; ")
                        ));
                        r.state = RelState::Aborting;
                    } else {
                        r.error = Some(format!("waiting to fence: {}", missing.join("; ")));
                    }
                }
            }
            RelState::Exporting => {
                if r.abort {
                    r.state = RelState::Aborting;
                } else if now.saturating_sub(r.updated_ms) > self.cfg.export_timeout_ms {
                    r.error = Some("the application did not export the unit in time".into());
                    r.state = RelState::Aborting;
                }
            }
            RelState::Shipping => {
                if r.abort {
                    r.state = RelState::Aborting;
                } else if !self.unreachable().contains(&r.to) {
                    let placement = self.placement(state);
                    let target = r
                        .target
                        .clone()
                        .or_else(|| handoff::holder(state, &placement, &r.app, &r.to));
                    let bundle = rel::bundle(db, &r.id).ok().flatten();
                    match (target, bundle, r.digest.clone()) {
                        (Some(t), Some(bundle), Some(digest)) => {
                            r.target = Some(t.clone());
                            let _ = rel::save(db, &r);
                            let offer = OfferReq {
                                incoming: Incoming {
                                    id: r.id.clone(),
                                    app: r.app.clone(),
                                    unit: r.unit.clone(),
                                    from: r.from.clone(),
                                    to: r.to.clone(),
                                    new_epoch: r.new_epoch,
                                    coordinator: r.coordinator.clone(),
                                    digest,
                                    state: InState::Importing,
                                    at_ms: now,
                                },
                                bundle,
                            };
                            match self
                                .call::<_, OfferReply>(node, &t, call::OFFER, &offer)
                                .await
                            {
                                Ok(OfferReply::Accepted) => {
                                    r.state = RelState::Importing;
                                    r.error = None;
                                }
                                Ok(OfferReply::Active) => r.state = RelState::Activated,
                                Ok(OfferReply::Cancelled) => {
                                    r.error = Some("the target cancelled the move".into());
                                    r.state = RelState::Aborting;
                                }
                                Ok(OfferReply::Refused { reason }) => {
                                    r.error = Some(reason);
                                    r.state = RelState::Aborting;
                                }
                                Err(e) => r.error = Some(format!("offer to {t}: {e}")),
                            }
                        }
                        (None, _, _) => {
                            r.error = Some(format!("no server of {} can take the unit", r.to))
                        }
                        _ => {
                            r.error = Some("the bundle is missing".into());
                            r.state = RelState::Aborting;
                        }
                    }
                }
            }
            RelState::Importing => {
                if home
                    .as_ref()
                    .is_some_and(|h| h.cell == r.to && h.epoch >= r.new_epoch)
                {
                    r.state = RelState::Activated;
                } else if let Some(t) = r.target.clone() {
                    match self
                        .call::<_, RStatus>(node, &t, call::RSTATUS, &IdReq { id: r.id.clone() })
                        .await
                    {
                        Ok(RStatus::Active) => r.state = RelState::Activated,
                        Ok(RStatus::Cancelled) => {
                            r.error = Some("the target cancelled the move".into());
                            r.state = RelState::Aborting;
                        }
                        Ok(RStatus::Unknown) => r.state = RelState::Shipping,
                        Ok(RStatus::Importing) => {
                            if r.abort {
                                r.state = RelState::Aborting;
                            }
                        }
                        Err(_) => {}
                    }
                }
            }
            RelState::Activated => {
                let known = home.as_ref().map(|h| h.epoch).unwrap_or(0);
                if !r.recorded {
                    if known > r.new_epoch {
                        r.recorded = true;
                    } else {
                        match self.write(
                            node,
                            Action::UnitHomeSet {
                                kind: journal_kind(&r.app, &r.unit.kind),
                                unit: r.unit.unit.clone(),
                                cell: r.to.clone(),
                                epoch: r.new_epoch,
                            },
                        ) {
                            Ok(_) => {
                                r.recorded = true;
                                r.error = None;
                            }
                            Err(e) => r.error = Some(e.to_string()),
                        }
                    }
                }
                if r.recorded {
                    let moved = Some(r.to.clone());
                    self.unfence_all(node, state, &mut r, moved).await;
                    if r.fenced.is_empty() {
                        let _ = rel::drop_bundle(db, &r.id);
                        r.state = RelState::Done;
                    }
                }
            }
            RelState::Aborting => {
                let mut cancelled = true;
                if let Some(t) = r.target.clone() {
                    match self
                        .call::<_, RStatus>(node, &t, call::CANCEL, &IdReq { id: r.id.clone() })
                        .await
                    {
                        Ok(RStatus::Active) => {
                            cancelled = false;
                            r.state = RelState::Activated;
                        }
                        Ok(_) => {}
                        Err(_) => cancelled = false,
                    }
                }
                if cancelled {
                    self.unfence_all(node, state, &mut r, None).await;
                    if r.fenced.is_empty() {
                        let _ = rel::drop_bundle(db, &r.id);
                        r.state = RelState::Aborted;
                    }
                }
            }
            RelState::Done | RelState::Aborted | RelState::Failed => {
                if now.saturating_sub(r.updated_ms) > self.cfg.retention_ms {
                    let _ = rel::remove(db, &r.id);
                    return r;
                }
            }
        }
        if r != before {
            r.updated_ms = if r.state != before.state {
                now
            } else {
                r.updated_ms
            };
            let _ = rel::save(db, &r);
        }
        if r.state != before.state
            && !r.state.finished()
            && r.state != RelState::Exporting
            && r.state != RelState::Importing
        {
            return Box::pin(self.advance(node, db, state, r)).await;
        }
        r
    }

    async fn unfence_all(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        r: &mut Relocation,
        moved: Option<CellId>,
    ) {
        let req = UnfenceReq {
            app: r.app.clone(),
            unit: r.unit.clone(),
            relocation: r.id.clone(),
            moved_to: moved,
        };
        let list: Vec<ServerId> = r.fenced.iter().cloned().collect();
        let calls = list.iter().map(|t| {
            let req = req.clone();
            async move {
                (
                    t.clone(),
                    self.call::<_, Value>(node, t, call::UNFENCE, &req).await,
                )
            }
        });
        for (t, res) in futures::future::join_all(calls).await {
            let gone = state.servers.get(&t).is_none_or(|s| !live(s));
            if res.is_ok() || gone {
                r.fenced.remove(&t);
            }
        }
    }

    pub async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome {
        let node = ctx.node;
        self.remember(node);
        let Ok(_g) = self.ticking.try_lock() else {
            return DutyOutcome::default();
        };
        {
            let mut v = self.view.write();
            v.unreachable = ctx.unreachable.iter().map(|(c, _)| c.clone()).collect();
            v.controller = ctx.controller;
            v.ticks += 1;
        }
        let mut out = DutyOutcome::default();
        let db = match self.db(node) {
            Ok(d) => d,
            Err(e) => return out.error(e.to_string()),
        };
        let state = ctx.state;
        let mut errors = Vec::new();
        if state.comb.is_none() || !state.servers.contains_key(ctx.server) {
            return out;
        }
        if let Err(e) = self.tick_relocations(node, &db, state).await {
            errors.push(format!("relocations: {e}"));
        }
        if let Err(e) = self.tick_fences(node, &db, state).await {
            errors.push(format!("fences: {e}"));
        }
        if let Err(e) = self.tick_forward(node, &db, state) {
            errors.push(format!("feed: {e}"));
        }
        if let Err(e) = self.tick_send(node, &db, state).await {
            errors.push(format!("handoff: {e}"));
        }
        if let Err(e) = self.tick_claims(node, &db, state) {
            errors.push(format!("names: {e}"));
        }
        if let Err(e) = self.tick_homes(node, &db, state) {
            errors.push(format!("homes: {e}"));
        }
        if ctx.controller
            && let Err(e) = self.tick_takeovers(node, &db, state).await
        {
            errors.push(format!("failover: {e}"));
        }
        if let Err(e) = self.tick_cellmap(node, state).await {
            errors.push(format!("cell map: {e}"));
        }
        let now = node.now_ms();
        if let Err(e) = handoff::gc(&db, now, self.cfg.retention_ms, self.cfg.dedup_ms)
            .and_then(|_| rel::gc_moved(&db, now, self.cfg.dedup_ms))
        {
            errors.push(format!("gc: {e}"));
        }
        out.services.push(self.service(&db, &errors));
        self.view.write().last_errors = errors.clone();
        out.errors = errors;
        out
    }

    fn service(&self, db: &Db, errors: &[String]) -> celliary_core::ServiceReport {
        let queues = handoff::summaries(db).unwrap_or_default();
        let queued: usize = queues.iter().map(|q| q.queued).sum();
        let held: usize = queues.iter().map(|q| q.held).sum();
        let feed: usize = handoff::feed_apps(db)
            .map(|m| m.values().sum())
            .unwrap_or(0);
        let moving = rel::all(db)
            .map(|v| v.iter().filter(|r| !r.state.finished()).count())
            .unwrap_or(0);
        let fences = rel::fences(db).map(|v| v.len()).unwrap_or(0);
        celliary_core::ServiceReport {
            name: "sdk".into(),
            kind: "sdk".into(),
            healthy: errors.is_empty(),
            role: if self.view.read().controller {
                "controller".into()
            } else {
                "agent".into()
            },
            detail: format!(
                "{} streams, {queued} queued, {held} awaiting consumption, {feed} in feeds, {moving} relocations, {fences} fences",
                queues.len()
            ),
        }
    }

    async fn tick_relocations(
        &self,
        node: &dyn NodeHandle,
        db: &Db,
        state: &CombState,
    ) -> SdkResult<()> {
        for r in rel::all(db)? {
            if r.coordinator != node.server() {
                continue;
            }
            self.advance(node, db, state, r).await;
        }
        let now = node.now_ms();
        for i in rel::incomings(db)? {
            if i.state != InState::Importing && now.saturating_sub(i.at_ms) > self.cfg.retention_ms
            {
                rel::remove_incoming(db, &i.id)?;
            }
        }
        Ok(())
    }

    async fn tick_fences(
        &self,
        node: &dyn NodeHandle,
        db: &Db,
        state: &CombState,
    ) -> SdkResult<()> {
        let now = node.now_ms();
        for f in rel::fences(db)? {
            let home = home_of(state, &f.app, &f.unit);
            if home.as_ref().is_some_and(|h| h.epoch > f.epoch) {
                let moved = home.filter(|h| h.cell == f.to).map(|h| h.cell);
                rel::unfence(db, &f.app, &f.unit, &f.relocation, moved.as_ref(), now)?;
                continue;
            }
            let orphan = state.servers.get(&f.coordinator).is_none_or(|s| !live(s));
            if !orphan
                || now.saturating_sub(f.at_ms) < self.cfg.orphan_ms
                || self.unreachable().contains(&f.to)
            {
                continue;
            }
            let targets: Vec<ServerId> = state
                .cell_servers(&f.to)
                .filter(|s| live(s))
                .map(|s| s.id.clone())
                .collect();
            let mut all_answered = true;
            let mut active = false;
            for t in &targets {
                match self
                    .call::<_, RStatus>(
                        node,
                        t,
                        call::CANCEL,
                        &IdReq {
                            id: f.relocation.clone(),
                        },
                    )
                    .await
                {
                    Ok(RStatus::Active) => active = true,
                    Ok(_) => {}
                    Err(_) => all_answered = false,
                }
            }
            if active {
                continue;
            }
            if all_answered {
                rel::unfence(db, &f.app, &f.unit, &f.relocation, None, now)?;
            }
        }
        Ok(())
    }

    fn tick_forward(&self, node: &dyn NodeHandle, db: &Db, state: &CombState) -> SdkResult<()> {
        let me = node.server();
        let my_cell = node.cell();
        let now = node.now_ms();
        let placement = self.placement(state);
        for app in handoff::feed_apps(db)?.into_keys() {
            let holder = handoff::holder(state, &placement, &app, &my_cell);
            for rec in handoff::feed(db, &app)? {
                if rec.leased_until > now {
                    continue;
                }
                let target = match &rec.item.recipient {
                    Recipient::Unit(u)
                        if !matches!(rec.item.kind, ItemType::Export | ItemType::Import) =>
                    {
                        home_of(state, &app, u)
                            .map(|h| h.cell)
                            .unwrap_or_else(|| my_cell.clone())
                    }
                    Recipient::Unit(_) => my_cell.clone(),
                    Recipient::Cell(c) => c.clone(),
                };
                let wrong_holder = target == my_cell && holder.as_ref().is_some_and(|h| h != &me);
                if target != my_cell || wrong_holder {
                    handoff::forward(
                        db,
                        &rec,
                        handoff::Forward {
                            origin: &me,
                            from_cell: &my_cell,
                            to_cell: &target,
                            now_ms: now,
                        },
                    )?;
                }
            }
        }
        Ok(())
    }

    async fn tick_send(&self, node: &dyn NodeHandle, db: &Db, state: &CombState) -> SdkResult<()> {
        let me = node.server();
        let now = node.now_ms();
        let placement = self.placement(state);
        let unreachable = self.unreachable();
        let mut problems = Vec::new();
        for meta in handoff::streams(db)? {
            if meta.next_ms > now || unreachable.contains(&meta.to_cell) {
                continue;
            }
            let Some(holder) = handoff::holder(state, &placement, &meta.app, &meta.to_cell) else {
                continue;
            };
            handoff::set_holder(db, &meta.stream, &holder)?;
            if let Some(d) = handoff::next_delivery(db, &meta.stream, self.cfg.batch)? {
                let reply: Result<DeliverReply, String> = if holder == me {
                    handoff::receive(db, &d, now)
                        .map(|accepted_upto| DeliverReply { accepted_upto })
                        .map_err(|e| e.to_string())
                } else {
                    self.call(node, &holder, call::DELIVER, &d).await
                };
                match reply {
                    Ok(r) => {
                        handoff::mark_held(db, &meta.stream, r.accepted_upto, &holder)?;
                        handoff::note_success(db, &meta.stream)?;
                    }
                    Err(e) => {
                        handoff::note_failure(db, &meta.stream, &e, now, self.cfg.tick_ms)?;
                        problems.push(format!("{} to {holder}: {e}", meta.stream));
                        continue;
                    }
                }
            }
            let seqs = handoff::held(db, &meta.stream)?;
            if seqs.is_empty() {
                continue;
            }
            let q = StatusQuery {
                stream: meta.stream.clone(),
                seqs,
            };
            let reply = if holder == me {
                handoff::status(db, &q).map_err(|e| e.to_string())
            } else {
                self.call(node, &holder, call::HSTATUS, &q).await
            };
            match reply {
                Ok(r) => {
                    handoff::apply_status(db, &meta.stream, &r, now)?;
                }
                Err(e) => problems.push(format!("{} status from {holder}: {e}", meta.stream)),
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(SdkError::Unavailable(problems.join("; ")))
        }
    }

    fn tick_claims(&self, node: &dyn NodeHandle, db: &Db, state: &CombState) -> SdkResult<()> {
        let now = node.now_ms();
        let split = !self.unreachable().is_empty();
        let mut b = Batch::new();
        for (key, mut c) in db.scan::<ClaimRecord>("n.claim/")? {
            let journal = names::journal_of(&c.app, &c.space, &c.name);
            match names::holder_of(state, &journal) {
                Some(h) if h.kind == c.unit.kind && h.unit == c.unit.unit => {
                    if split {
                        if c.settled_since.is_some() {
                            c.settled_since = None;
                            b.put(key, &c);
                        }
                    } else {
                        let since = *c.settled_since.get_or_insert(now);
                        if now.saturating_sub(since) > self.cfg.settle_ms {
                            b.delete(key);
                        } else {
                            b.put(key, &c);
                        }
                    }
                }
                Some(winner) => {
                    let to = if home_of(state, &c.app, &c.unit).is_some() {
                        Recipient::Unit(c.unit.clone())
                    } else {
                        Recipient::Cell(node.cell())
                    };
                    {
                        self.send(
                            node,
                            &c.app,
                            &to,
                            &format!("name_lost/{}/{}/{}", c.space, c.name, c.at_ms),
                            json!({
                                "space": c.space,
                                "name": c.name,
                                "kind": c.unit.kind,
                                "unit": c.unit.unit,
                                "winner": winner,
                            }),
                            ItemType::NameLost,
                        )?;
                    }
                    b.delete(key);
                }
                None => {
                    b.delete(key);
                }
            }
        }
        db.commit(b)?;
        Ok(())
    }

    fn tick_homes(&self, node: &dyn NodeHandle, db: &Db, state: &CombState) -> SdkResult<()> {
        let my_cell = node.cell();
        let current: BTreeMap<String, u64> = state
            .units
            .iter()
            .filter(|(_, u)| u.cell == my_cell)
            .map(|(k, u)| (k.clone(), u.epoch))
            .collect();
        let tracked: BTreeMap<String, u64> = db
            .scan::<u64>("h.unit/")?
            .into_iter()
            .map(|(k, v)| (k["h.unit/".len()..].to_string(), v))
            .collect();
        let mut b = Batch::new();
        for (key, epoch) in &tracked {
            if current.get(key) == Some(epoch) {
                continue;
            }
            if let Some(e) = current.get(key) {
                b.put(format!("h.unit/{key}"), e);
                continue;
            }
            b.delete(format!("h.unit/{key}"));
            let Some(now) = state.units.get(key) else {
                continue;
            };
            let Some((app, kind)) = crate::ids::split_journal_kind(&now.kind) else {
                continue;
            };
            let Ok(unit) = UnitRef::new(kind, now.unit.clone()) else {
                continue;
            };
            if now.epoch <= *epoch || now.cell == my_cell {
                continue;
            }
            let fence = rel::fence_of(db, &app, &unit)?;
            let clean = rel::was_moved(db, &app, &unit, *epoch)?
                || fence.is_some_and(|f| f.epoch == *epoch && f.to == now.cell);
            if clean {
                continue;
            }
            self.send(
                node,
                &app,
                &Recipient::Cell(my_cell.clone()),
                &format!("unit_lost/{}/{}/{epoch}", unit.kind, unit.unit),
                json!({
                    "kind": unit.kind,
                    "unit": unit.unit,
                    "lost_epoch": epoch,
                    "home": { "cell": now.cell, "epoch": now.epoch },
                }),
                ItemType::UnitLost,
            )?;
        }
        for (key, epoch) in &current {
            if !tracked.contains_key(key) {
                b.put(format!("h.unit/{key}"), epoch);
            }
        }
        db.commit(b)?;
        Ok(())
    }

    async fn tick_takeovers(
        &self,
        node: &dyn NodeHandle,
        db: &Db,
        state: &CombState,
    ) -> SdkResult<()> {
        let my_cell = node.cell();
        let now = node.now_ms();
        let taken: BTreeSet<CellId> = state
            .takeovers
            .iter()
            .filter(|t| t.guardian == my_cell)
            .map(|t| t.cell.clone())
            .collect();
        let mut budget = self.cfg.failover_batch;
        for (app, u) in units_of(state, None) {
            if budget == 0 {
                break;
            }
            if !taken.contains(&u.home) || state.home_of(&u.home) != my_cell {
                continue;
            }
            let Ok(unit) = UnitRef::new(u.kind.clone(), u.unit.clone()) else {
                continue;
            };
            let epoch = next_epoch(u.epoch, now);
            self.write(
                node,
                Action::UnitHomeSet {
                    kind: journal_kind(&app, &unit.kind),
                    unit: unit.unit.clone(),
                    cell: my_cell.clone(),
                    epoch,
                },
            )?;
            let mut b = Batch::new();
            b.put(
                failover_key(&app, &unit),
                &FailoverRecord {
                    app: app.clone(),
                    unit,
                    from: u.home.clone(),
                    epoch,
                    at_ms: now,
                },
            );
            db.commit(b)?;
            budget -= 1;
        }
        let unreachable = self.unreachable();
        let fresh = node.state();
        let state = &fresh;
        let mut b = Batch::new();
        for (key, f) in db.scan::<FailoverRecord>("f.over/")? {
            let home = home_of(state, &f.app, &f.unit);
            if home.as_ref()
                != Some(&Home {
                    cell: my_cell.clone(),
                    epoch: f.epoch,
                })
            {
                b.delete(key);
                continue;
            }
            let still_taken = state.takeovers.iter().any(|t| t.cell == f.from);
            if still_taken || unreachable.contains(&f.from) || budget == 0 {
                continue;
            }
            let returns = state.cells.contains_key(&f.from)
                && state
                    .cell_servers(&f.from)
                    .any(|s| s.state == ServerState::Active);
            if !returns {
                continue;
            }
            match self
                .relocate(node, &f.app, &f.unit, &f.from, "return")
                .await
            {
                Ok(_) | Err(SdkError::Conflict(_)) | Err(SdkError::Fenced { .. }) => {
                    b.delete(key);
                    budget -= 1;
                }
                Err(_) => {}
            }
        }
        db.commit(b)?;
        Ok(())
    }

    async fn tick_cellmap(&self, node: &dyn NodeHandle, state: &CombState) -> SdkResult<()> {
        let ticks = self.view.read().ticks;
        if ticks % 15 != 1 {
            return Ok(());
        }
        let my_cell = node.cell();
        let recorded = node.entries(&["cell_create"], 4096);
        if !recorded.is_empty() {
            self.add_proofs(state, recorded);
        }
        if let Some(p) = self.proof_source.as_ref() {
            let found: Vec<Entry> = state.cells.keys().filter_map(|c| p(c)).collect();
            self.add_proofs(state, found);
        }
        let missing = state
            .cells
            .keys()
            .any(|c| !self.proofs.read().contains_key(c));
        if missing {
            for v in voters(state, &my_cell) {
                if v == node.server() {
                    continue;
                }
                if let Ok(reply) = self
                    .call::<_, ProofsReply>(node, &v, call::PROOFS, &json!({}))
                    .await
                {
                    self.add_proofs(state, reply.proofs.into_values());
                    break;
                }
            }
        }
        self.own_section(node, state, &my_cell).await;
        Ok(())
    }

    fn queues(&self, node: &dyn NodeHandle, db: &Db) -> SdkResult<Value> {
        let queues = handoff::summaries(db)?;
        let feeds: Vec<Value> = handoff::feed_apps(db)?
            .into_iter()
            .map(|(a, n)| json!({ "app": a.to_string(), "items": n }))
            .collect();
        let relocations = rel::all(db)?;
        let incoming: Vec<Value> = rel::incomings(db)?
            .into_iter()
            .map(|i| {
                json!({
                    "id": i.id, "app": i.app.to_string(), "kind": i.unit.kind, "unit": i.unit.unit,
                    "from": i.from, "to": i.to, "epoch": i.new_epoch, "state": i.state, "at_ms": i.at_ms,
                })
            })
            .collect();
        let fences = rel::fences(db)?;
        let claims: Vec<ClaimRecord> = db
            .scan::<ClaimRecord>("n.claim/")?
            .into_iter()
            .map(|(_, c)| c)
            .collect();
        let failovers: Vec<FailoverRecord> = db
            .scan::<FailoverRecord>("f.over/")?
            .into_iter()
            .map(|(_, c)| c)
            .collect();
        Ok(json!({
            "server": node.server(),
            "cell": node.cell(),
            "outbox": queues,
            "feeds": feeds,
            "relocations": relocations,
            "incoming": incoming,
            "fences": fences,
            "claims": claims,
            "failovers": failovers,
            "unreachable": self.unreachable(),
            "errors": self.errors(),
        }))
    }

    pub async fn relocate_anywhere(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        unit: &UnitRef,
        to: &CellId,
    ) -> SdkResult<Relocation> {
        unit.check()?;
        let state = node.state();
        let home = home_of(&state, app, unit)
            .ok_or_else(|| SdkError::NotFound(format!("no unit {unit}")))?;
        if home.cell == node.cell() {
            return self.relocate(node, app, unit, to, "admin").await;
        }
        let req = RemoteUnit {
            app: app.clone(),
            unit: unit.clone(),
            to: Some(to.clone()),
            force: false,
            reason: "admin".into(),
        };
        let v = self
            .remote(node, &state, &home.cell, call::RELOCATE, &req)
            .await?;
        serde_json::from_value(v).map_err(|e| SdkError::Internal(e.to_string()))
    }

    pub async fn failover_in(
        &self,
        node: &dyn NodeHandle,
        app: &AppRef,
        unit: &UnitRef,
        guardian: &CellId,
        force: bool,
    ) -> SdkResult<UnitInfo> {
        if guardian == &node.cell() {
            return self.failover(node, app, unit, force).await;
        }
        let state = node.state();
        let req = RemoteUnit {
            app: app.clone(),
            unit: unit.clone(),
            to: Some(guardian.clone()),
            force,
            reason: "admin".into(),
        };
        let v = self
            .remote(node, &state, guardian, call::FAILOVER, &req)
            .await?;
        serde_json::from_value(v).map_err(|e| SdkError::Internal(e.to_string()))
    }

    async fn remote(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        cell: &CellId,
        name: &str,
        req: &RemoteUnit,
    ) -> SdkResult<Value> {
        let mut problems = Vec::new();
        let mut targets = voters(state, cell);
        targets.extend(
            state
                .cell_servers(cell)
                .filter(|s| s.state == ServerState::Active && !s.has(Role::Voter))
                .map(|s| s.id.clone()),
        );
        for t in targets {
            match self.call::<_, Remote>(node, &t, name, req).await {
                Ok(Remote::Ok { value }) => return Ok(value),
                Ok(Remote::Error { code, message }) => {
                    return Err(SdkError::from_code(&code, message));
                }
                Err(e) => problems.push(format!("{t}: {e}")),
            }
        }
        Err(SdkError::Unavailable(format!(
            "no server of cell {cell} answers: {}",
            problems.join("; ")
        )))
    }

    pub async fn local(
        &self,
        node: &dyn NodeHandle,
        name: &str,
        body: Value,
    ) -> Result<Value, DutyError> {
        self.remember(node);
        let db = self.db(node).map_err(duty_err)?;
        match name {
            "queues" => self.queues(node, &db).map_err(duty_err),
            "cell_queues" => {
                let state = node.state();
                let me = node.server();
                let mut servers = vec![self.queues(node, &db).map_err(duty_err)?];
                let others: Vec<ServerId> = state
                    .cell_servers(&node.cell())
                    .filter(|s| live(s) && s.id != me)
                    .map(|s| s.id.clone())
                    .collect();
                let calls = others.iter().map(|t| async move {
                    (
                        t.clone(),
                        self.call::<_, Value>(node, t, call::QUEUES, &json!({}))
                            .await,
                    )
                });
                let mut missing = Vec::new();
                for (t, r) in futures::future::join_all(calls).await {
                    match r {
                        Ok(v) => servers.push(v),
                        Err(e) => missing.push(json!({ "server": t, "error": e })),
                    }
                }
                Ok(json!({ "cell": node.cell(), "servers": servers, "missing": missing }))
            }
            "relocate" => {
                let req: AdminUnit = serde_json::from_value(body)
                    .map_err(|e| DutyError::BadRequest(e.to_string()))?;
                let to = req
                    .to
                    .clone()
                    .ok_or_else(|| DutyError::BadRequest("missing to".into()))?;
                let r = self
                    .relocate_anywhere(node, &req.app()?, &req.unit()?, &to)
                    .await
                    .map_err(duty_err)?;
                Ok(val(&r))
            }
            "abort" => {
                let req: IdReq = serde_json::from_value(body)
                    .map_err(|e| DutyError::BadRequest(e.to_string()))?;
                let r = self.abort(node, None, &req.id).await.map_err(duty_err)?;
                Ok(val(&r))
            }
            "failover" => {
                let req: AdminUnit = serde_json::from_value(body)
                    .map_err(|e| DutyError::BadRequest(e.to_string()))?;
                let to = req.to.clone().unwrap_or_else(|| node.cell());
                let u = self
                    .failover_in(node, &req.app()?, &req.unit()?, &to, req.force)
                    .await
                    .map_err(duty_err)?;
                Ok(val(&u))
            }
            "cellmap" => {
                let m = self.cellmap(node).await.map_err(duty_err)?;
                Ok(val(&m))
            }
            "root_proofs" => {
                let req: ProofsIn = serde_json::from_value(body)
                    .map_err(|e| DutyError::BadRequest(e.to_string()))?;
                let added = self.add_proofs(&node.state(), req.proofs);
                Ok(json!({ "added": added }))
            }
            other => Err(DutyError::NotFound(format!("sdk/{other}"))),
        }
    }
}

fn val<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

#[derive(Clone, Debug, Deserialize)]
struct ProofsIn {
    proofs: Vec<Entry>,
}

#[derive(Clone, Debug, Deserialize)]
struct AdminUnit {
    level: String,
    app: String,
    kind: String,
    unit: String,
    #[serde(default)]
    to: Option<CellId>,
    #[serde(default)]
    force: bool,
}

impl AdminUnit {
    fn app(&self) -> Result<AppRef, DutyError> {
        AppRef::parse(&self.level, &self.app)
            .ok_or_else(|| DutyError::BadRequest("bad level or app".into()))
    }

    fn unit(&self) -> Result<UnitRef, DutyError> {
        UnitRef::new(self.kind.clone(), self.unit.clone())
            .map_err(|e| DutyError::BadRequest(e.to_string()))
    }
}

fn in_status(s: InState) -> RStatus {
    match s {
        InState::Importing => RStatus::Importing,
        InState::Active => RStatus::Active,
        InState::Cancelled => RStatus::Cancelled,
    }
}

pub fn voters(state: &CombState, cell: &CellId) -> Vec<ServerId> {
    let mut v: Vec<ServerId> = state
        .cell_servers(cell)
        .filter(|s| s.has(Role::Voter) && s.state == ServerState::Active)
        .map(|s| s.id.clone())
        .collect();
    v.sort();
    v
}

fn claim_key(journal: &str, unit: &UnitRef) -> String {
    format!("n.claim/{journal}|{}", unit.key())
}

fn failover_key(app: &AppRef, unit: &UnitRef) -> String {
    format!("f.over/{}", journal_unit_key(app, unit))
}
