use crate::bao::{Bao, InitResult, SealStatus};
use crate::names::{host_port, voters};
use crate::seal;
use crate::store::DUTY;
use celliary_core::action::Draft;
use celliary_core::crypto::KeyPair;
use celliary_core::*;
use celliary_duty::{NodeHandle, UnitSpec, system_labels};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const SHARES: u8 = 3;
pub const THRESHOLD: u8 = 2;
pub const OPENBAO_UNIT: &str = "celliary-secrets-openbao";
pub const SHARE_CALL: &str = "share";
pub const CA_CALL: &str = "ca";
pub const TOKEN_CALL: &str = "token";
pub const STATUS_CALL: &str = "vault-status";
pub const TOKEN_RENEW_MS: u64 = 3_600_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenBaoPorts {
    pub api: u16,
    pub cluster: u16,
    pub local: u16,
}

impl Default for OpenBaoPorts {
    fn default() -> Self {
        Self {
            api: 8200,
            cluster: 8201,
            local: 8210,
        }
    }
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Held {
    pub shares: Vec<String>,
    pub root_token: String,
}

pub fn held_context(cell: &CellId, server: &ServerId) -> String {
    format!("celliary-vault:{cell}:{server}")
}

pub fn share_context(cell: &CellId, to: &ServerId) -> String {
    format!("celliary-vault-share:{cell}:{to}")
}

pub fn token_context(cell: &CellId, to: &ServerId) -> String {
    format!("celliary-vault-token:{cell}:{to}")
}

pub fn pending_context(cell: &CellId, dealer: &ServerId) -> String {
    format!("celliary-vault-rekey:{cell}:{dealer}")
}

pub fn initializer(state: &CombState, cell: &CellId) -> Option<ServerId> {
    voters(state, cell).first().map(|s| s.id.clone())
}

pub fn members(state: &CombState, cell: &CellId) -> Vec<ServerInfo> {
    let mut list: Vec<ServerInfo> = state
        .cell_servers(cell)
        .filter(|s| s.has(Role::Voter))
        .cloned()
        .collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    list
}

pub fn share_count(members: usize) -> u8 {
    members.clamp(usize::from(SHARES), usize::from(u8::MAX)) as u8
}

pub fn needs_deal(state: &CombState, cell: &CellId) -> bool {
    let Some(record) = state.vaults.get(cell) else {
        return false;
    };
    let wanted: Vec<ServerId> = members(state, cell).into_iter().map(|s| s.id).collect();
    !wanted.is_empty() && wanted.iter().ne(record.sealed.keys())
}

pub fn dealer(state: &CombState, cell: &CellId) -> Option<ServerId> {
    let record = state.vaults.get(cell)?;
    voters(state, cell)
        .into_iter()
        .map(|s| s.id)
        .find(|id| record.sealed.contains_key(id))
}

pub fn stale_peers(
    state: &CombState,
    cell: &CellId,
    me: &ServerId,
    peers: &[String],
) -> Vec<String> {
    let wanted: Vec<ServerId> = members(state, cell).into_iter().map(|s| s.id).collect();
    peers
        .iter()
        .filter(|p| p.as_str() != me.as_str() && !wanted.iter().any(|w| w.as_str() == p.as_str()))
        .cloned()
        .collect()
}

pub fn deal(
    to: &[ServerInfo],
    cell: &CellId,
    keys: &[String],
    root_token: &str,
) -> Result<BTreeMap<ServerId, String>, String> {
    if to.is_empty() {
        return Err(format!("cell {cell} has no voters"));
    }
    let mut out = BTreeMap::new();
    for (i, v) in to.iter().enumerate() {
        let shares: Vec<String> = keys
            .iter()
            .enumerate()
            .filter(|(k, _)| k % to.len() == i)
            .map(|(_, s)| s.clone())
            .collect();
        let held = Held {
            shares,
            root_token: root_token.to_string(),
        };
        out.insert(
            v.id.clone(),
            seal::seal_json(&v.public_key, &held_context(cell, &v.id), &held)?,
        );
    }
    Ok(out)
}

pub fn seal_init(
    state: &CombState,
    cell: &CellId,
    init: &InitResult,
) -> Result<BTreeMap<ServerId, String>, String> {
    deal(&voters(state, cell), cell, &init.keys, &init.root_token)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRekey {
    pub sealed: BTreeMap<ServerId, String>,
    pub mine: String,
    pub nonce: String,
}

pub fn open_held(
    state: &CombState,
    key: &KeyPair,
    cell: &CellId,
    me: &ServerId,
) -> Option<Result<Held, String>> {
    let sealed = state.vaults.get(cell)?.sealed.get(me)?;
    Some(seal::open_json(key, &held_context(cell, me), sealed))
}

pub fn config_hcl(server: &ServerId, cell: &CellId, address: &str, ports: &OpenBaoPorts) -> String {
    format!(
        "ui = false\ndisable_mlock = true\ncluster_name = \"celliary-{cell}\"\napi_addr = \"https://{api}\"\ncluster_addr = \"https://{cluster}\"\n\nstorage \"raft\" {{\n  path = \"/openbao/file\"\n  node_id = \"{server}\"\n}}\n\nlistener \"tcp\" {{\n  address = \"0.0.0.0:{p_api}\"\n  cluster_address = \"0.0.0.0:{p_cluster}\"\n  tls_cert_file = \"/openbao/config/tls/cert.pem\"\n  tls_key_file = \"/openbao/config/tls/key.pem\"\n}}\n\nlistener \"tcp\" {{\n  address = \"127.0.0.1:{p_local}\"\n  cluster_address = \"127.0.0.1:{p_local_cluster}\"\n  tls_disable = true\n}}\n\naudit \"file\" \"celliary\" {{\n  description = \"every request, written to the unit's journal\"\n  options {{\n    file_path = \"stdout\"\n  }}\n}}\n",
        api = host_port(address, ports.api),
        cluster = host_port(address, ports.cluster),
        p_api = ports.api,
        p_cluster = ports.cluster,
        p_local = ports.local,
        p_local_cluster = ports.local + 1,
    )
}

pub fn openbao_unit(image: &str, dir: &std::path::Path, stamp: &str) -> String {
    let d = dir.display();
    format!(
        "[Unit]\nDescription=Celliary OpenBao\nAfter=network-online.target\n\n[Container]\nImage={image}\nContainerName={OPENBAO_UNIT}\nNetwork=host\nVolume={d}/config:/openbao/config:Z\nVolume={d}/data:/openbao/file:Z\nExec=server\nAddCapability=IPC_LOCK\nLabel=celliary.system={DUTY}\nLabel=celliary.unit=openbao\nLabel=celliary.config={stamp}\n\n[Service]\nRestart=always\n\n[Install]\nWantedBy=multi-user.target\n"
    )
}

pub fn openbao_spec(image: &str, dir: &std::path::Path, stamp: &str) -> UnitSpec {
    UnitSpec {
        name: OPENBAO_UNIT.into(),
        unit: openbao_unit(image, dir, stamp),
        labels: system_labels(DUTY, "openbao"),
    }
}

#[derive(Default)]
struct Memory {
    status: Option<SealStatus>,
    setup_done: bool,
    token_created_ms: u64,
    token_renewed_ms: u64,
    local_init: Option<BTreeMap<ServerId, String>>,
    initialized_here: bool,
    pending: Option<PendingRekey>,
    pending_file: Option<PathBuf>,
    pending_loaded: bool,
}

pub struct Vault {
    pub bao: Arc<dyn Bao>,
    pub token: Arc<RwLock<Option<String>>>,
    pub ports: OpenBaoPorts,
    mem: Mutex<Memory>,
}

#[derive(Default, Debug)]
pub struct VaultStep {
    pub drafts: Vec<Draft>,
    pub errors: Vec<String>,
    pub detail: String,
    pub healthy: bool,
    pub unsealed: bool,
    pub wipe: bool,
    pub local_init: Option<BTreeMap<ServerId, String>>,
    pub pruned: Vec<String>,
}

impl Vault {
    pub fn new(bao: Arc<dyn Bao>, ports: OpenBaoPorts) -> Self {
        Self {
            bao,
            token: Arc::new(RwLock::new(None)),
            ports,
            mem: Mutex::new(Memory::default()),
        }
    }

    pub fn status(&self) -> Option<SealStatus> {
        self.mem.lock().status.clone()
    }

    pub fn remember_local_init(&self, sealed: BTreeMap<ServerId, String>, initialized_here: bool) {
        let mut m = self.mem.lock();
        m.local_init = Some(sealed);
        m.initialized_here = initialized_here;
    }

    pub fn forget(&self) {
        let file = self.mem.lock().pending_file.clone();
        if let Some(f) = &file {
            let _ = std::fs::remove_file(f);
        }
        *self.mem.lock() = Memory {
            pending_file: file,
            ..Memory::default()
        };
        *self.token.write() = None;
    }

    pub fn keep_pending_in(&self, file: PathBuf) {
        let mut m = self.mem.lock();
        if m.pending_file.as_ref() != Some(&file) {
            m.pending_file = Some(file);
            m.pending_loaded = false;
        }
    }

    pub fn pending(&self) -> Option<PendingRekey> {
        let mut m = self.mem.lock();
        if !m.pending_loaded {
            m.pending_loaded = true;
            if let Some(f) = &m.pending_file
                && let Ok(text) = std::fs::read_to_string(f)
                && let Ok(p) = serde_json::from_str::<PendingRekey>(&text)
            {
                m.pending = Some(p);
            }
        }
        m.pending.clone()
    }

    fn set_pending(&self, p: Option<PendingRekey>) -> Result<(), String> {
        let file = self.mem.lock().pending_file.clone();
        if let Some(f) = &file {
            match &p {
                Some(p) => {
                    let text = serde_json::to_string_pretty(p).map_err(|e| e.to_string())?;
                    let tmp = f.with_extension("tmp");
                    std::fs::write(&tmp, text)
                        .and_then(|_| std::fs::rename(&tmp, f))
                        .map_err(|e| format!("cannot keep the new unseal shares: {e}"))?;
                }
                None => {
                    let _ = std::fs::remove_file(f);
                }
            }
        }
        let mut m = self.mem.lock();
        m.pending = p;
        m.pending_loaded = true;
        Ok(())
    }

    pub fn token_created_ms(&self) -> u64 {
        self.mem.lock().token_created_ms
    }

    pub async fn step(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        rotate_after_ms: u64,
        now_ms: u64,
    ) -> VaultStep {
        let mut out = VaultStep::default();
        let me = node.server();
        let cell = node.cell();
        let status = match self.bao.status().await {
            Ok(s) => s,
            Err(e) => {
                out.detail = "OpenBao does not answer".into();
                out.errors.push(e);
                return out;
            }
        };
        self.mem.lock().status = Some(status.clone());
        let record = state.vaults.get(&cell);
        let local_init = self.mem.lock().local_init.clone();
        let initialized_here = self.mem.lock().initialized_here;
        if let Some(r) = record
            && r.by != me
            && initialized_here
            && status.initialized
        {
            out.wipe = true;
            out.detail = format!(
                "{} initialised OpenBao first; this voter's copy is wiped and joins it",
                r.by
            );
            return out;
        }
        if !status.initialized {
            if record.is_some() {
                self.join(node, state, &mut out).await;
                return out;
            }
            if initializer(state, &cell).as_ref() != Some(&me) {
                out.detail = "waiting for the first voter to initialise OpenBao".into();
                return out;
            }
            match self.initialise(node, state, &mut out).await {
                Some(keys) => {
                    for k in keys.iter().take(THRESHOLD as usize) {
                        if let Err(e) = self.bao.unseal(k).await {
                            out.errors.push(format!("unseal after init: {e}"));
                        }
                    }
                }
                None => return out,
            }
        } else if record.is_none() {
            match &local_init {
                Some(sealed) => {
                    out.drafts.push(Draft::new(Action::VaultInit {
                        cell: cell.clone(),
                        sealed: sealed.clone(),
                    }));
                }
                None if initializer(state, &cell).as_ref() == Some(&me) => {
                    out.wipe = true;
                    out.detail =
                        "OpenBao holds data that no journal entry explains; it is wiped and initialised again"
                            .into();
                    return out;
                }
                None => {}
            }
        }
        let status = match self.bao.status().await {
            Ok(s) => s,
            Err(e) => {
                out.errors.push(e);
                return out;
            }
        };
        if status.sealed
            && let Err(e) = self.unseal(node, state, local_init.as_ref()).await
        {
            out.detail = "sealed".into();
            out.errors.push(e);
            return out;
        }
        out.unsealed = true;
        if let Err(e) = self
            .keep_token(node, state, local_init.as_ref(), rotate_after_ms, now_ms)
            .await
        {
            out.errors.push(e);
            out.detail = "unsealed, no token".into();
            return out;
        }
        out.healthy = true;
        out.detail = "unsealed".into();
        if dealer(state, &cell).as_ref() == Some(&me) {
            if let Err(e) = self.keep_shares(node, state, &mut out).await {
                out.errors.push(e);
            }
            if let Err(e) = self.prune(node, state, &mut out).await {
                out.errors.push(e);
            }
        } else if self.pending().is_some() && dealer(state, &cell).is_some() {
            let _ = self.set_pending(None);
        }
        out
    }

    fn root_token(&self, node: &dyn NodeHandle, state: &CombState) -> Result<String, String> {
        let held = open_held(state, &node.key(), &node.cell(), &node.server())
            .ok_or("this voter holds no root token")??;
        Ok(held.root_token.clone())
    }

    async fn keep_shares(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        out: &mut VaultStep,
    ) -> Result<(), String> {
        let cell = node.cell();
        let me = node.server();
        let key = node.key();
        let Some(record) = state.vaults.get(&cell) else {
            return Ok(());
        };
        let pending = self.pending();
        if let Some(p) = &pending
            && p.sealed == record.sealed
        {
            return self.set_pending(None);
        }
        let to = members(state, &cell);
        let n = share_count(to.len());
        if let Some(p) = &pending {
            let fresh: Vec<String> = seal::open_json(&key, &pending_context(&cell, &me), &p.mine)?;
            if self.bao.rekey(n, THRESHOLD, &fresh).await.is_ok() {
                self.bao.rekey_cancel().await?;
                out.drafts.push(Draft::new(Action::VaultRekey {
                    cell: cell.clone(),
                    sealed: p.sealed.clone(),
                }));
                return Ok(());
            }
        } else if !needs_deal(state, &cell) {
            return Ok(());
        }
        let shares = self.collect_shares(node, state, None).await?;
        let root = self.root_token(node, state)?;
        let fresh = match self.bao.rekey(n, THRESHOLD, &shares).await {
            Ok(r) => r,
            Err(e) if pending.is_some() => {
                return Err(format!(
                    "neither the new nor the old unseal shares open OpenBao yet: {e}"
                ));
            }
            Err(e) => return Err(format!("cannot deal new unseal shares: {e}")),
        };
        let mine_info = state
            .servers
            .get(&me)
            .ok_or("this voter is not in the journal")?;
        let sealed = deal(&to, &cell, &fresh.keys, &root)?;
        let p = PendingRekey {
            sealed: sealed.clone(),
            mine: seal::seal_json(
                &mine_info.public_key,
                &pending_context(&cell, &me),
                &fresh.keys,
            )?,
            nonce: fresh.verify_nonce.clone(),
        };
        if let Err(e) = self.set_pending(Some(p)) {
            let _ = self.bao.rekey_cancel().await;
            return Err(e);
        }
        let take = usize::from(THRESHOLD).min(fresh.keys.len());
        self.bao
            .rekey_verify(&fresh.verify_nonce, &fresh.keys[..take])
            .await?;
        out.drafts
            .push(Draft::new(Action::VaultRekey { cell, sealed }));
        Ok(())
    }

    async fn prune(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        out: &mut VaultStep,
    ) -> Result<(), String> {
        let cell = node.cell();
        let me = node.server();
        let root = self.root_token(node, state)?;
        let peers = self.bao.raft_peers(&root).await?;
        if peers.len() < 2 {
            return Ok(());
        }
        if let Some(peer) = stale_peers(state, &cell, &me, &peers).into_iter().next() {
            self.bao
                .raft_remove(&root, &peer)
                .await
                .map_err(|e| format!("cannot remove {peer} from OpenBao's Raft cluster: {e}"))?;
            out.pruned.push(peer);
        }
        Ok(())
    }

    async fn initialise(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        out: &mut VaultStep,
    ) -> Option<Vec<String>> {
        let cell = node.cell();
        let init = match self.bao.init(SHARES, THRESHOLD).await {
            Ok(i) => i,
            Err(e) => {
                out.errors.push(format!("cannot initialise OpenBao: {e}"));
                return None;
            }
        };
        let sealed = match seal_init(state, &cell, &init) {
            Ok(s) => s,
            Err(e) => {
                out.errors.push(e);
                return None;
            }
        };
        self.remember_local_init(sealed.clone(), true);
        out.local_init = Some(sealed.clone());
        out.drafts
            .push(Draft::new(Action::VaultInit { cell, sealed }));
        out.detail = "initialised".into();
        Some(init.keys.clone())
    }

    async fn join(&self, node: &dyn NodeHandle, state: &CombState, out: &mut VaultStep) {
        let me = node.server();
        let cell = node.cell();
        let record = state.vaults.get(&cell);
        let mut leaders: Vec<ServerInfo> = voters(state, &cell)
            .into_iter()
            .filter(|v| v.id != me)
            .collect();
        leaders.sort_by_key(|v| (Some(&v.id) != record.map(|r| &r.by), v.id.clone()));
        for leader in leaders {
            let ca = match fetch_ca(node, state, &leader).await {
                Ok(ca) => ca,
                Err(e) => {
                    out.errors.push(format!("CA of {}: {e}", leader.id));
                    continue;
                }
            };
            let url = format!("https://{}", host_port(&leader.address, self.ports.api));
            match self.bao.join(&url, &ca).await {
                Ok(true) => {
                    out.detail = format!("joined the Raft cluster through {}", leader.id);
                    out.errors.clear();
                    return;
                }
                Ok(false) => out.errors.push(format!("{} refused the join", leader.id)),
                Err(e) => out.errors.push(format!("join through {}: {e}", leader.id)),
            }
        }
        out.detail = "waiting to join the cell's OpenBao".into();
    }

    async fn unseal(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        local_init: Option<&BTreeMap<ServerId, String>>,
    ) -> Result<(), String> {
        if let Some(p) = self.pending()
            && let Ok(fresh) = seal::open_json::<Vec<String>>(
                &node.key(),
                &pending_context(&node.cell(), &node.server()),
                &p.mine,
            )
        {
            self.bao.unseal_reset().await?;
            for s in fresh.iter().take(usize::from(THRESHOLD)) {
                if let Ok(st) = self.bao.unseal(s).await
                    && !st.sealed
                {
                    return Ok(());
                }
            }
        }
        let shares = self.collect_shares(node, state, local_init).await?;
        self.bao.unseal_reset().await?;
        for s in &shares {
            let st = self.bao.unseal(s).await?;
            if !st.sealed {
                return Ok(());
            }
        }
        Err("OpenBao is still sealed after the shares".into())
    }

    async fn collect_shares(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        local_init: Option<&BTreeMap<ServerId, String>>,
    ) -> Result<Vec<String>, String> {
        let me = node.server();
        let cell = node.cell();
        let key = node.key();
        let mut shares: Vec<String> = Vec::new();
        let own = match open_held(state, &key, &cell, &me) {
            Some(h) => Some(h),
            None => local_init
                .and_then(|m| m.get(&me))
                .map(|s| seal::open_json::<Held>(&key, &held_context(&cell, &me), s)),
        };
        if let Some(h) = own {
            shares.extend(h?.shares.iter().cloned());
        }
        let holders: Vec<ServerId> = state
            .vaults
            .get(&cell)
            .map(|r| r.sealed.keys().cloned().collect())
            .unwrap_or_default();
        let mut errors = Vec::new();
        for holder in holders.iter().filter(|h| **h != me) {
            if shares.len() >= THRESHOLD as usize {
                break;
            }
            let Some(info) = state.servers.get(holder) else {
                continue;
            };
            match fetch_share(node, state, info).await {
                Ok(s) if !shares.contains(&s) => shares.push(s),
                Ok(_) => {}
                Err(e) => errors.push(format!("{holder}: {e}")),
            }
        }
        if shares.len() < THRESHOLD as usize {
            return Err(format!(
                "has {} of {THRESHOLD} unseal shares; {}",
                shares.len(),
                if errors.is_empty() {
                    "no other voter holds one yet".to_string()
                } else {
                    errors.join("; ")
                }
            ));
        }
        Ok(shares)
    }

    async fn keep_token(
        &self,
        node: &dyn NodeHandle,
        state: &CombState,
        local_init: Option<&BTreeMap<ServerId, String>>,
        rotate_after_ms: u64,
        now_ms: u64,
    ) -> Result<(), String> {
        let me = node.server();
        let cell = node.cell();
        let key = node.key();
        let held = match open_held(state, &key, &cell, &me) {
            Some(h) => Some(h?),
            None => match local_init.and_then(|m| m.get(&me)) {
                Some(s) => Some(seal::open_json::<Held>(&key, &held_context(&cell, &me), s)?),
                None => None,
            },
        };
        if let Some(h) = &held
            && !self.mem.lock().setup_done
        {
            self.bao.setup(&h.root_token).await?;
            self.mem.lock().setup_done = true;
        }
        let (created, renewed) = {
            let m = self.mem.lock();
            (m.token_created_ms, m.token_renewed_ms)
        };
        let current = self.token.read().clone();
        let stale = current.is_none() || created < rotate_after_ms;
        if stale {
            let fresh = match &held {
                Some(h) => self.bao.create_token(&h.root_token).await?,
                None => fetch_token(node, state).await?,
            };
            *self.token.write() = Some(fresh);
            {
                let mut m = self.mem.lock();
                m.token_created_ms = now_ms;
                m.token_renewed_ms = now_ms;
            }
            if let Some(old) = current {
                let _ = self.bao.revoke_self(&old).await;
            }
        } else if now_ms.saturating_sub(renewed) >= TOKEN_RENEW_MS
            && let Some(t) = current
        {
            if let Err(e) = self.bao.renew(&t).await {
                *self.token.write() = None;
                return Err(format!("token renewal failed: {e}"));
            }
            self.mem.lock().token_renewed_ms = now_ms;
        }
        Ok(())
    }

    pub async fn serve_share(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
    ) -> Result<Vec<u8>, String> {
        let state = node.state();
        let me = node.server();
        let cell = node.cell();
        check_peer_voter(&state, &cell, &me, from)?;
        let held =
            open_held(&state, &node.key(), &cell, &me).ok_or("this voter holds no share")??;
        let pick = (blake3::hash(from.id.as_str().as_bytes()).as_bytes()[0] as usize)
            % held.shares.len().max(1);
        let share = held.shares.get(pick).ok_or("this voter holds no share")?;
        let sealed = seal::seal_to(
            &from.public_key,
            &share_context(&cell, &from.id),
            share.as_bytes(),
        )?;
        Ok(seal::sign_reply(
            &node.key(),
            &me,
            SHARE_CALL,
            sealed.as_bytes(),
        ))
    }

    pub async fn serve_token(
        &self,
        node: &dyn NodeHandle,
        from: &ServerInfo,
    ) -> Result<Vec<u8>, String> {
        let state = node.state();
        let me = node.server();
        let cell = node.cell();
        check_peer_voter(&state, &cell, &me, from)?;
        let held = open_held(&state, &node.key(), &cell, &me)
            .ok_or("this voter holds no root token")??;
        let token = self.bao.create_token(&held.root_token).await?;
        let sealed = seal::seal_to(
            &from.public_key,
            &token_context(&cell, &from.id),
            token.as_bytes(),
        )?;
        Ok(seal::sign_reply(
            &node.key(),
            &me,
            TOKEN_CALL,
            sealed.as_bytes(),
        ))
    }
}

fn check_peer_voter(
    state: &CombState,
    cell: &CellId,
    me: &ServerId,
    from: &ServerInfo,
) -> Result<(), String> {
    if &from.cell != cell || &from.id == me {
        return Err("only other voters of this cell may ask".into());
    }
    if !voters(state, cell).iter().any(|v| v.id == from.id) {
        return Err(format!("{} is not an active voter", from.id));
    }
    Ok(())
}

async fn fetch_share(
    node: &dyn NodeHandle,
    state: &CombState,
    holder: &ServerInfo,
) -> Result<String, String> {
    let raw = node
        .call(
            &holder.id,
            DUTY,
            SHARE_CALL,
            node.cell().as_str().as_bytes().to_vec(),
        )
        .await?;
    let body = seal::verify_reply(state, &holder.id, SHARE_CALL, &raw)?;
    let sealed = String::from_utf8(body).map_err(|e| e.to_string())?;
    let share = seal::open_with(
        &node.key(),
        &share_context(&node.cell(), &node.server()),
        &sealed,
    )?;
    String::from_utf8(share.to_vec()).map_err(|e| e.to_string())
}

async fn fetch_token(node: &dyn NodeHandle, state: &CombState) -> Result<String, String> {
    let me = node.server();
    let cell = node.cell();
    let holders: Vec<ServerId> = state
        .vaults
        .get(&cell)
        .map(|r| r.sealed.keys().filter(|s| **s != me).cloned().collect())
        .unwrap_or_default();
    let mut last = "no voter holds the root token".to_string();
    for h in holders {
        let raw = match node.call(&h, DUTY, TOKEN_CALL, Vec::new()).await {
            Ok(r) => r,
            Err(e) => {
                last = e;
                continue;
            }
        };
        let body = seal::verify_reply(state, &h, TOKEN_CALL, &raw)?;
        let sealed = String::from_utf8(body).map_err(|e| e.to_string())?;
        let token = seal::open_with(&node.key(), &token_context(&cell, &me), &sealed)?;
        return String::from_utf8(token.to_vec()).map_err(|e| e.to_string());
    }
    Err(last)
}

pub async fn fetch_ca(
    node: &dyn NodeHandle,
    state: &CombState,
    leader: &ServerInfo,
) -> Result<String, String> {
    let raw = node.call(&leader.id, DUTY, CA_CALL, Vec::new()).await?;
    let body = seal::verify_reply(state, &leader.id, CA_CALL, &raw)?;
    String::from_utf8(body).map_err(|e| e.to_string())
}
