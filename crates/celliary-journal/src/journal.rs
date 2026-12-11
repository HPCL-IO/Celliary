use crate::store::{Store, StoreError};
use celliary_core::action::{Action, Draft};
use celliary_core::crypto::KeyPair;
use celliary_core::entry::{Author, Entry, EntryId, VersionVector};
use celliary_core::hlc::HlcClock;
use celliary_core::state::{CombState, OrderKey, Replayer};
use celliary_core::{CellId, EntryWriter, Role, ServerId, ServerState};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::sync::Arc;
use tokio::sync::watch;

pub struct Identity {
    pub server: ServerId,
    pub cell: CellId,
    pub key: KeyPair,
}

#[derive(Clone, Debug)]
pub struct JournalConfig {
    pub anchor: String,
    pub max_drift_ms: u64,
    pub reach_window_ms: u64,
    pub snapshot_every: usize,
    pub max_snapshots: usize,
    pub sync_limit: usize,
}

impl JournalConfig {
    pub fn new(anchor: impl Into<String>) -> Self {
        Self {
            anchor: anchor.into(),
            max_drift_ms: HlcClock::DEFAULT_MAX_DRIFT_MS,
            reach_window_ms: 15_000,
            snapshot_every: 64,
            max_snapshots: 32,
            sync_limit: 2_000,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("this server has no journal identity")]
    NoIdentity,
    #[error("this server's clock is not trusted; it writes no entries until the clock is repaired")]
    ClockOff,
    #[error(
        "cells {0:?} are unreachable; this action needs an explicit confirmation during a split"
    )]
    SplitConfirmationNeeded(Vec<CellId>),
    #[error("rejected: {0}")]
    Rejected(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IngestReport {
    pub added: usize,
    pub known: usize,
    pub parked: usize,
    pub dropped: Vec<(EntryId, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncRequest {
    pub from: ServerId,
    pub cell: CellId,
    pub vv: VersionVector,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncResponse {
    pub from: ServerId,
    pub cell: CellId,
    pub vv: VersionVector,
    pub entries: Vec<Entry>,
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub cell: CellId,
    pub vv: VersionVector,
    pub last_ok_ms: u64,
    pub last_try_ms: u64,
    pub failures: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Unreachable {
    pub cell: CellId,
    pub since_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplitView {
    pub split: bool,
    pub reachable: Vec<CellId>,
    pub unreachable: Vec<Unreachable>,
}

struct Parked {
    entry: Entry,
    reason: String,
}

struct Inner {
    entries: BTreeMap<OrderKey, Entry>,
    ids: HashMap<EntryId, OrderKey>,
    by_origin: HashMap<ServerId, BTreeMap<u64, OrderKey>>,
    vv: VersionVector,
    replayer: Replayer,
    snapshots: Vec<(OrderKey, Replayer)>,
    since_snapshot: usize,
    parked: BTreeMap<EntryId, Parked>,
    known_keys: HashMap<ServerId, Vec<String>>,
    peers: BTreeMap<ServerId, PeerInfo>,
    writer: Option<EntryWriter>,
    identity: Option<(ServerId, CellId)>,
    clock_ok: bool,
    version: u64,
}

pub struct Journal {
    inner: Mutex<Inner>,
    store: Store,
    clock: Arc<HlcClock>,
    cfg: JournalConfig,
    version_tx: watch::Sender<u64>,
}

fn key_of(e: &Entry) -> OrderKey {
    (e.hlc, e.id.origin.clone(), e.id.seq)
}

enum SigCheck {
    Good,
    Unknown,
    Bad(String),
}

impl Journal {
    pub fn open(
        store: Store,
        clock: Arc<HlcClock>,
        cfg: JournalConfig,
        identity: Option<Identity>,
    ) -> Result<Self, StoreError> {
        let loaded = store.load_entries()?;
        let (version_tx, _) = watch::channel(0);
        let mut inner = Inner {
            entries: BTreeMap::new(),
            ids: HashMap::new(),
            by_origin: HashMap::new(),
            vv: VersionVector::new(),
            replayer: Replayer::new(Some(cfg.anchor.clone()), true),
            snapshots: Vec::new(),
            since_snapshot: 0,
            parked: BTreeMap::new(),
            known_keys: HashMap::new(),
            peers: BTreeMap::new(),
            writer: None,
            identity: None,
            clock_ok: true,
            version: 0,
        };
        for e in loaded {
            let _ = clock.observe(e.hlc);
            remember_keys(&mut inner.known_keys, &e);
            insert(&mut inner, e);
        }
        let journal = Self {
            inner: Mutex::new(inner),
            store,
            clock,
            cfg,
            version_tx,
        };
        {
            let mut inner = journal.inner.lock();
            journal.rebuild_from(&mut inner, None);
            if let Some(id) = identity {
                let next = inner
                    .by_origin
                    .get(&id.server)
                    .and_then(|m| m.keys().next_back().copied())
                    .unwrap_or(0)
                    + 1;
                inner.identity = Some((id.server.clone(), id.cell.clone()));
                inner.writer = Some(EntryWriter::node(id.server, id.cell, id.key, next));
            }
        }
        Ok(journal)
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn clock(&self) -> &Arc<HlcClock> {
        &self.clock
    }

    pub fn config(&self) -> &JournalConfig {
        &self.cfg
    }

    pub fn identity(&self) -> Option<(ServerId, CellId)> {
        self.inner.lock().identity.clone()
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&CombState) -> R) -> R {
        f(self.inner.lock().replayer.state())
    }

    pub fn state(&self) -> CombState {
        self.inner.lock().replayer.state().clone()
    }

    pub fn version(&self) -> u64 {
        self.inner.lock().version
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.version_tx.subscribe()
    }

    pub fn vv(&self) -> VersionVector {
        self.inner.lock().vv.clone()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn set_clock_ok(&self, ok: bool) {
        self.inner.lock().clock_ok = ok;
    }

    pub fn clock_ok(&self) -> bool {
        self.inner.lock().clock_ok
    }

    pub fn get(&self, id: &EntryId) -> Option<Entry> {
        let inner = self.inner.lock();
        inner
            .ids
            .get(id)
            .and_then(|k| inner.entries.get(k))
            .cloned()
    }

    pub fn page(
        &self,
        before: Option<&OrderKey>,
        limit: usize,
        filter: impl Fn(&Entry) -> bool,
    ) -> Vec<Entry> {
        let inner = self.inner.lock();
        let upper = match before {
            Some(k) => Bound::Excluded(k.clone()),
            None => Bound::Unbounded,
        };
        inner
            .entries
            .range((Bound::Unbounded, upper))
            .rev()
            .map(|(_, e)| e)
            .filter(|e| filter(e))
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn parked(&self) -> Vec<(EntryId, String)> {
        self.inner
            .lock()
            .parked
            .iter()
            .map(|(id, p)| (id.clone(), p.reason.clone()))
            .collect()
    }

    pub fn ingest(&self, entries: Vec<Entry>, now_ms: u64) -> Result<IngestReport, StoreError> {
        let mut inner = self.inner.lock();
        let report = self.ingest_locked(&mut inner, entries, now_ms)?;
        Ok(report)
    }

    pub fn retry_parked(&self, now_ms: u64) -> Result<IngestReport, StoreError> {
        self.ingest(Vec::new(), now_ms)
    }

    fn ingest_locked(
        &self,
        inner: &mut Inner,
        entries: Vec<Entry>,
        now_ms: u64,
    ) -> Result<IngestReport, StoreError> {
        let mut report = IngestReport::default();
        let mut pending: Vec<Entry> = std::mem::take(&mut inner.parked)
            .into_values()
            .map(|p| p.entry)
            .collect();
        let parked_count = pending.len();
        pending.extend(entries);
        let mut accepted: Vec<Entry> = Vec::new();
        let mut accepted_ids: BTreeSet<EntryId> = BTreeSet::new();
        let mut future: Vec<Entry> = Vec::new();
        loop {
            let mut progress = false;
            let mut next = Vec::new();
            for e in pending.drain(..) {
                if let Some(k) = inner.ids.get(&e.id) {
                    if inner
                        .entries
                        .get(k)
                        .map(|s| s.sig == e.sig)
                        .unwrap_or(false)
                    {
                        report.known += 1;
                    } else {
                        report.dropped.push((
                            e.id.clone(),
                            "a different entry with this id is already held".into(),
                        ));
                    }
                    continue;
                }
                if accepted_ids.contains(&e.id) {
                    report.known += 1;
                    continue;
                }
                if e.hlc.wall_ms > now_ms.saturating_add(self.cfg.max_drift_ms) {
                    future.push(e);
                    continue;
                }
                match self.check_signature(inner, &e) {
                    SigCheck::Good => {
                        remember_keys(&mut inner.known_keys, &e);
                        accepted_ids.insert(e.id.clone());
                        accepted.push(e);
                        progress = true;
                    }
                    SigCheck::Unknown => next.push(e),
                    SigCheck::Bad(reason) => report.dropped.push((e.id.clone(), reason)),
                }
            }
            pending = next;
            if !progress || pending.is_empty() {
                break;
            }
        }
        for e in future {
            inner.parked.insert(
                e.id.clone(),
                Parked {
                    entry: e,
                    reason: "timestamp is ahead of this server's clock".into(),
                },
            );
        }
        for e in pending {
            inner.parked.insert(
                e.id.clone(),
                Parked {
                    entry: e,
                    reason: "origin server is not known yet".into(),
                },
            );
        }
        report.parked = inner.parked.len();
        let _ = parked_count;
        if accepted.is_empty() {
            return Ok(report);
        }
        self.store.put_entries(&accepted)?;
        report.added = accepted.len();
        let mut first: Option<OrderKey> = None;
        for e in accepted {
            let _ = self.clock.observe(e.hlc);
            let k = key_of(&e);
            if first.as_ref().is_none_or(|f| &k < f) {
                first = Some(k);
            }
            insert(inner, e);
        }
        self.apply_from(inner, first.expect("accepted is not empty"));
        self.bump(inner);
        Ok(report)
    }

    fn check_signature(&self, inner: &Inner, e: &Entry) -> SigCheck {
        if e.is_genesis() {
            if let Action::CombInit { root_public, .. } = &e.action
                && root_public != &self.cfg.anchor
            {
                return SigCheck::Bad("genesis of a different comb".into());
            }
            return match e.verify(&self.cfg.anchor) {
                Ok(()) => SigCheck::Good,
                Err(err) => SigCheck::Bad(format!("genesis signature: {err}")),
            };
        }
        match inner.known_keys.get(&e.id.origin) {
            None => SigCheck::Unknown,
            Some(keys) => {
                if keys.iter().any(|k| e.verify(k).is_ok()) {
                    SigCheck::Good
                } else {
                    SigCheck::Bad("signature does not match the origin server".into())
                }
            }
        }
    }

    fn apply_from(&self, inner: &mut Inner, first: OrderKey) {
        let in_order = match inner.replayer.last_key() {
            None => true,
            Some(last) => &first > last,
        };
        if in_order {
            let keys: Vec<OrderKey> = inner
                .entries
                .range((Bound::Included(first), Bound::Unbounded))
                .map(|(k, _)| k.clone())
                .collect();
            for k in keys {
                self.push(inner, &k);
            }
        } else {
            self.rebuild_from(inner, Some(first));
        }
    }

    fn rebuild_from(&self, inner: &mut Inner, first: Option<OrderKey>) {
        let keep = match &first {
            Some(f) => inner.snapshots.iter().rposition(|(k, _)| k < f),
            None => None,
        };
        match keep {
            Some(i) => {
                inner.snapshots.truncate(i + 1);
                inner.replayer = inner.snapshots[i].1.clone();
            }
            None => {
                inner.snapshots.clear();
                inner.replayer = Replayer::new(Some(self.cfg.anchor.clone()), true);
            }
        }
        inner.since_snapshot = 0;
        let start = match inner.replayer.last_key() {
            Some(k) => Bound::Excluded(k.clone()),
            None => Bound::Unbounded,
        };
        let keys: Vec<OrderKey> = inner
            .entries
            .range((start, Bound::Unbounded))
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            self.push(inner, &k);
        }
    }

    fn push(&self, inner: &mut Inner, k: &OrderKey) {
        let e = inner.entries.get(k).expect("entry exists").clone();
        let _ = inner.replayer.push(&e);
        inner.since_snapshot += 1;
        if inner.since_snapshot >= self.cfg.snapshot_every {
            inner.snapshots.push((k.clone(), inner.replayer.clone()));
            inner.since_snapshot = 0;
            if inner.snapshots.len() > self.cfg.max_snapshots {
                inner.snapshots.remove(0);
            }
        }
    }

    fn bump(&self, inner: &mut Inner) {
        inner.version += 1;
        self.version_tx.send_replace(inner.version);
    }

    pub fn write(&self, draft: Draft, author: Author, now_ms: u64) -> Result<Entry, WriteError> {
        let mut inner = self.inner.lock();
        if !inner.clock_ok {
            return Err(WriteError::ClockOff);
        }
        if inner.writer.is_none() {
            return Err(WriteError::NoIdentity);
        }
        if draft.action.risky_in_split() && !draft.split_confirmed {
            let view = split_view(&inner, now_ms, self.cfg.reach_window_ms);
            if view.split {
                return Err(WriteError::SplitConfirmationNeeded(
                    view.unreachable.into_iter().map(|u| u.cell).collect(),
                ));
            }
        }
        let hlc = self.clock.now();
        let entry = inner.writer.as_ref().expect("writer checked").sign_next(
            hlc,
            author,
            inner.vv.clone(),
            draft,
        );
        inner
            .replayer
            .state()
            .check_entry(&entry)
            .map_err(WriteError::Rejected)?;
        self.store.put_entries(std::slice::from_ref(&entry))?;
        inner.writer.as_mut().expect("writer checked").advance();
        let k = key_of(&entry);
        insert(&mut inner, entry.clone());
        self.apply_from(&mut inner, k);
        self.bump(&mut inner);
        Ok(entry)
    }

    pub fn preview(&self, draft: &Draft, author: &Author) -> Result<(), String> {
        let inner = self.inner.lock();
        let writer = inner
            .writer
            .as_ref()
            .ok_or("this server has no journal identity")?;
        let entry = writer.sign_next(
            self.clock.peek(),
            author.clone(),
            inner.vv.clone(),
            draft.clone(),
        );
        inner.replayer.state().check_entry(&entry)
    }

    pub fn sync_request(&self, peer: &ServerId) -> Option<SyncRequest> {
        let inner = self.inner.lock();
        let (me, cell) = inner.identity.clone()?;
        let entries = match inner.peers.get(peer) {
            Some(p) => missing_for(&inner, &p.vv, self.cfg.sync_limit).0,
            None => Vec::new(),
        };
        Some(SyncRequest {
            from: me,
            cell,
            vv: inner.vv.clone(),
            entries,
        })
    }

    pub fn handle_sync(&self, req: SyncRequest, now_ms: u64) -> Result<SyncResponse, StoreError> {
        let mut inner = self.inner.lock();
        self.ingest_locked(&mut inner, req.entries, now_ms)?;
        let peer = inner
            .peers
            .entry(req.from.clone())
            .or_insert_with(|| PeerInfo {
                cell: req.cell.clone(),
                vv: VersionVector::new(),
                last_ok_ms: 0,
                last_try_ms: 0,
                failures: 0,
            });
        peer.cell = req.cell.clone();
        merge_vv(&mut peer.vv, &req.vv);
        peer.last_ok_ms = now_ms;
        peer.last_try_ms = now_ms;
        peer.failures = 0;
        let (entries, more) = missing_for(&inner, &req.vv, self.cfg.sync_limit);
        let (from, cell) = inner.identity.clone().unwrap_or_else(|| {
            (
                ServerId::new("unknown").unwrap(),
                CellId::new("unknown").unwrap(),
            )
        });
        Ok(SyncResponse {
            from,
            cell,
            vv: inner.vv.clone(),
            entries,
            more,
        })
    }

    pub fn apply_response(
        &self,
        resp: SyncResponse,
        now_ms: u64,
    ) -> Result<IngestReport, StoreError> {
        let mut inner = self.inner.lock();
        let report = self.ingest_locked(&mut inner, resp.entries, now_ms)?;
        let peer = inner
            .peers
            .entry(resp.from.clone())
            .or_insert_with(|| PeerInfo {
                cell: resp.cell.clone(),
                vv: VersionVector::new(),
                last_ok_ms: 0,
                last_try_ms: 0,
                failures: 0,
            });
        peer.cell = resp.cell;
        merge_vv(&mut peer.vv, &resp.vv);
        peer.last_ok_ms = now_ms;
        peer.last_try_ms = now_ms;
        peer.failures = 0;
        Ok(report)
    }

    pub fn note_sent(&self, peer: &ServerId, sent: &VersionVector) {
        let mut inner = self.inner.lock();
        if let Some(p) = inner.peers.get_mut(peer) {
            merge_vv(&mut p.vv, sent);
        }
    }

    pub fn note_failure(&self, peer: &ServerId, cell: &CellId, now_ms: u64) {
        let mut inner = self.inner.lock();
        let p = inner.peers.entry(peer.clone()).or_insert_with(|| PeerInfo {
            cell: cell.clone(),
            vv: VersionVector::new(),
            last_ok_ms: 0,
            last_try_ms: 0,
            failures: 0,
        });
        p.last_try_ms = now_ms;
        p.failures += 1;
    }

    pub fn peers(&self) -> BTreeMap<ServerId, PeerInfo> {
        self.inner.lock().peers.clone()
    }

    pub fn split_view(&self, now_ms: u64) -> SplitView {
        split_view(&self.inner.lock(), now_ms, self.cfg.reach_window_ms)
    }

    pub fn committed(&self, id: &EntryId) -> bool {
        committed(&self.inner.lock(), id)
    }

    pub fn uncommitted_own(&self) -> Vec<EntryId> {
        let inner = self.inner.lock();
        let Some((me, _)) = &inner.identity else {
            return Vec::new();
        };
        inner
            .by_origin
            .get(me)
            .map(|m| {
                m.keys()
                    .rev()
                    .take(1_000)
                    .map(|seq| EntryId {
                        origin: me.clone(),
                        seq: *seq,
                    })
                    .filter(|id| !committed(&inner, id))
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn insert(inner: &mut Inner, e: Entry) {
    let k = key_of(&e);
    inner.ids.insert(e.id.clone(), k.clone());
    inner
        .by_origin
        .entry(e.id.origin.clone())
        .or_default()
        .insert(e.id.seq, k.clone());
    let origin = e.id.origin.clone();
    inner.entries.insert(k, e);
    let mut next = inner.vv.get(&origin).copied().unwrap_or(0);
    let seqs = &inner.by_origin[&origin];
    while seqs.contains_key(&(next + 1)) {
        next += 1;
    }
    if next > 0 {
        inner.vv.insert(origin, next);
    }
}

fn remember_keys(keys: &mut HashMap<ServerId, Vec<String>>, e: &Entry) {
    if let Action::ServerJoin {
        server, public_key, ..
    } = &e.action
    {
        let list = keys.entry(server.clone()).or_default();
        if !list.contains(public_key) {
            list.push(public_key.clone());
        }
    }
}

fn merge_vv(into: &mut VersionVector, from: &VersionVector) {
    for (k, v) in from {
        let slot = into.entry(k.clone()).or_insert(0);
        *slot = (*slot).max(*v);
    }
}

fn missing_for(inner: &Inner, vv: &VersionVector, limit: usize) -> (Vec<Entry>, bool) {
    let mut out = Vec::new();
    let mut origins: Vec<&ServerId> = inner.by_origin.keys().collect();
    origins.sort();
    for origin in origins {
        let have = vv.get(origin).copied().unwrap_or(0);
        for (_, k) in inner.by_origin[origin].range(have + 1..) {
            if out.len() >= limit {
                return (out, true);
            }
            out.push(inner.entries[k].clone());
        }
    }
    (out, false)
}

fn split_view(inner: &Inner, now_ms: u64, window_ms: u64) -> SplitView {
    let state = inner.replayer.state();
    let own = inner.identity.as_ref().map(|(_, c)| c.clone());
    let mut last_ok: BTreeMap<CellId, u64> = BTreeMap::new();
    for p in inner.peers.values() {
        if p.last_ok_ms > 0 {
            let slot = last_ok.entry(p.cell.clone()).or_insert(0);
            *slot = (*slot).max(p.last_ok_ms);
        }
    }
    let mut reachable = Vec::new();
    let mut unreachable = Vec::new();
    for cell in state.cells.keys() {
        if Some(cell) == own.as_ref() {
            reachable.push(cell.clone());
            continue;
        }
        let has_servers = state
            .cell_servers(cell)
            .any(|s| s.state == ServerState::Active);
        if !has_servers {
            continue;
        }
        match last_ok.get(cell) {
            Some(t) if now_ms.saturating_sub(*t) <= window_ms => reachable.push(cell.clone()),
            other => unreachable.push(Unreachable {
                cell: cell.clone(),
                since_ms: other.copied(),
            }),
        }
    }
    SplitView {
        split: !unreachable.is_empty(),
        reachable,
        unreachable,
    }
}

fn committed(inner: &Inner, id: &EntryId) -> bool {
    if !inner.ids.contains_key(id) {
        return false;
    }
    let state = inner.replayer.state();
    let Some(origin) = state.servers.get(&id.origin) else {
        return true;
    };
    let voters: Vec<_> = state
        .cell_servers(&origin.cell)
        .filter(|s| s.has(Role::Voter))
        .collect();
    let all_sites: BTreeSet<_> = voters.iter().map(|s| &s.site).collect();
    let need = all_sites.len().clamp(1, 2);
    let me = inner.identity.as_ref().map(|(s, _)| s);
    let mut holding = BTreeSet::new();
    for v in voters {
        let holds = if Some(&v.id) == me {
            true
        } else {
            inner
                .peers
                .get(&v.id)
                .and_then(|p| p.vv.get(&id.origin))
                .is_some_and(|seq| *seq >= id.seq)
        };
        if holds {
            holding.insert(&v.site);
        }
    }
    holding.len() >= need
}
