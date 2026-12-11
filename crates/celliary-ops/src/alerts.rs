use crate::config::AlertsConfig;
use crate::message::Message;
use crate::plan::{Job, PlanInput, plan, record};
use crate::secrets::{self, Pull, Put, Status};
use crate::sink::{RealSink, Secret, SimSink, Sink, check_fields, needs_secret};
use async_trait::async_trait;
use celliary_core::action::Draft;
use celliary_core::*;
use celliary_duty::{
    Duty, DutyCtx, DutyError, DutyOutcome, MemorySecretStore, NodeHandle, SecretStore,
};
use futures::StreamExt;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const NAME: &str = "ops-alerts";

pub struct AlertsDuty {
    cfg: AlertsConfig,
    sink: Option<Arc<dyn Sink>>,
    sim: Arc<SimSink>,
    real: Mutex<Option<Arc<RealSink>>>,
    fallback: Arc<MemorySecretStore>,
    last_sync: Mutex<Option<u64>>,
    last_sent: Mutex<Option<(u64, usize, usize)>>,
}

impl AlertsDuty {
    pub fn new(cfg: AlertsConfig) -> Self {
        Self {
            cfg,
            sink: None,
            sim: Arc::new(SimSink::new()),
            real: Mutex::new(None),
            fallback: Arc::new(MemorySecretStore::new()),
            last_sync: Mutex::new(None),
            last_sent: Mutex::new(None),
        }
    }

    pub fn with_sink(cfg: AlertsConfig, sink: Arc<dyn Sink>) -> Self {
        Self {
            sink: Some(sink),
            ..Self::new(cfg)
        }
    }

    pub fn simulated_sink(&self) -> Arc<SimSink> {
        self.sim.clone()
    }

    fn sink(&self, node: &dyn NodeHandle) -> Result<Arc<dyn Sink>, String> {
        if let Some(s) = &self.sink {
            return Ok(s.clone());
        }
        if node.simulated() {
            return Ok(self.sim.clone());
        }
        let mut real = self.real.lock();
        if let Some(r) = real.as_ref() {
            return Ok(r.clone());
        }
        let r = Arc::new(RealSink::new(self.cfg.clone())?);
        *real = Some(r.clone());
        Ok(r)
    }

    fn store(&self, node: &dyn NodeHandle) -> Option<Arc<dyn SecretStore>> {
        node.secrets().or_else(|| {
            node.simulated()
                .then(|| self.fallback.clone() as Arc<dyn SecretStore>)
        })
    }

    async fn secret_for(&self, node: &dyn NodeHandle, ch: &AlertChannel) -> Result<Secret, String> {
        if node.simulated() && self.sink.is_none() {
            return Ok(Secret::new());
        }
        let held = match self.store(node) {
            Some(store) => secrets::read(store.as_ref(), ch).await?,
            None => None,
        };
        match held {
            Some(s) => Ok(secrets::strip(s)),
            None if needs_secret(ch.kind) => Err(format!(
                "channel {} has no credentials on server {}",
                ch.id,
                node.server()
            )),
            None => Ok(Secret::new()),
        }
    }

    async fn run(&self, node: &dyn NodeHandle, jobs: Vec<Job>) -> (Vec<Draft>, Vec<String>) {
        let sink = match self.sink(node) {
            Ok(s) => s,
            Err(e) => return (Vec::new(), vec![format!("cannot send alerts: {e}")]),
        };
        let mut creds: BTreeMap<ObjectId, Result<Secret, String>> = BTreeMap::new();
        for job in &jobs {
            if !creds.contains_key(&job.channel.id) {
                let c = self.secret_for(node, &job.channel).await;
                creds.insert(job.channel.id.clone(), c);
            }
        }
        let mut errors = Vec::new();
        let ready: Vec<(Job, Secret)> = jobs
            .into_iter()
            .filter_map(|job| match &creds[&job.channel.id] {
                Ok(s) => Some((job, s.clone())),
                Err(e) => {
                    if !errors.contains(e) {
                        errors.push(e.clone());
                    }
                    None
                }
            })
            .collect();
        let results: Vec<(Job, Result<String, String>)> = futures::stream::iter(ready)
            .map(|(job, secret)| {
                let sink = sink.clone();
                async move {
                    let r = sink
                        .send(&job.channel, &secret, job.to.as_deref(), &job.message)
                        .await;
                    (job, r)
                }
            })
            .buffer_unordered(8)
            .collect()
            .await;
        let drafts = results
            .iter()
            .map(|(job, r)| Draft::new(record(job, r)))
            .collect();
        (drafts, errors)
    }

    async fn sync_secrets(&self, ctx: &DutyCtx<'_>, out: &mut DutyOutcome) {
        {
            let mut last = self.last_sync.lock();
            if last.is_some_and(|t| ctx.now_ms.saturating_sub(t) < self.cfg.secret_sync_ms) {
                return;
            }
            *last = Some(ctx.now_ms);
        }
        let wanted: Vec<(AlertChannel, String)> = ctx
            .state
            .channels
            .values()
            .filter_map(|c| secrets::wanted(c).1.map(|v| (c.clone(), v)))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let Some(store) = self.store(ctx.node) else {
            out.errors.push(
                "no secret store on this server; alert channel credentials cannot be kept".into(),
            );
            return;
        };
        let peers = secrets::peers(ctx.state, ctx.server, ctx.cell);
        for (ch, version) in wanted {
            let held = secrets::read(store.as_ref(), &ch).await.ok().flatten();
            if secrets::status_of(&ch, held.as_ref()) == Status::Set {
                continue;
            }
            let pull = Pull {
                channel: ch.id.clone(),
                version: version.clone(),
            };
            let body = serde_json::to_vec(&pull).expect("pull serializes");
            let mut got = false;
            for peer in peers.iter().take(8) {
                let Ok(bytes) = ctx
                    .node
                    .call(&peer.id, NAME, "secret_pull", body.clone())
                    .await
                else {
                    continue;
                };
                let Ok(put) = serde_json::from_slice::<Put>(&bytes) else {
                    continue;
                };
                if put.channel != ch.id || put.version != version {
                    continue;
                }
                match secrets::open_put(&ctx.node.key(), &put) {
                    Ok(fields) => {
                        if let Err(e) =
                            secrets::write(store.as_ref(), &ch.id, &version, &fields).await
                        {
                            out.errors
                                .push(format!("cannot keep credentials of {}: {e}", ch.id));
                        }
                        got = true;
                        break;
                    }
                    Err(e) => out
                        .errors
                        .push(format!("credentials of {} from {}: {e}", ch.id, peer.id)),
                }
            }
            if !got {
                out.errors.push(format!(
                    "credentials of channel {} (version {version}) are not on this server and no reachable voter has them",
                    ch.id
                ));
            }
        }
    }

    async fn set_secret(&self, node: &dyn NodeHandle, body: Value) -> Result<Value, DutyError> {
        #[derive(Deserialize)]
        struct Req {
            channel: ObjectId,
            version: String,
            fields: Secret,
        }
        let req: Req =
            serde_json::from_value(body).map_err(|e| DutyError::BadRequest(e.to_string()))?;
        let state = node.state();
        let ch = state
            .channels
            .get(&req.channel)
            .ok_or_else(|| DutyError::NotFound(format!("no alert channel {}", req.channel)))?;
        if !secrets::valid_version(&req.version) {
            return Err(DutyError::BadRequest("bad version".into()));
        }
        check_fields(ch.kind, &req.fields).map_err(DutyError::BadRequest)?;
        let store = self
            .store(node)
            .ok_or_else(|| DutyError::Failed("no secret store on this server".into()))?;
        secrets::write(store.as_ref(), &ch.id, &req.version, &req.fields).await?;
        let me = node.server();
        let peers = secrets::peers(&state, &me, &node.cell());
        let mut stored = vec![me.to_string()];
        let mut failed = Vec::new();
        let calls = futures::stream::iter(peers)
            .map(|peer| {
                let put = secrets::seal_for(&peer.public_key, &ch.id, &req.version, &req.fields);
                async move {
                    let r = match put {
                        Ok(put) => {
                            node.call(
                                &peer.id,
                                NAME,
                                "secret_put",
                                serde_json::to_vec(&put).expect("put serializes"),
                            )
                            .await
                        }
                        Err(e) => Err(e),
                    };
                    (peer.id, r)
                }
            })
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
        for (peer, r) in calls {
            match r {
                Ok(_) => stored.push(peer.to_string()),
                Err(e) => failed.push(json!({ "server": peer, "error": e })),
            }
        }
        stored.sort();
        Ok(json!({
            "channel": ch.id,
            "version": req.version,
            "secret_ref": secrets::secret_ref(&ch.id, &req.version),
            "stored": stored,
            "failed": failed,
        }))
    }

    async fn status(&self, node: &dyn NodeHandle) -> Result<Value, DutyError> {
        let state = node.state();
        let store = self.store(node);
        let mut rows = Vec::new();
        for ch in state.channels.values() {
            let held = match &store {
                Some(s) => secrets::read(s.as_ref(), ch).await.ok().flatten(),
                None => None,
            };
            rows.push(json!({ "channel": ch.id, "secret": secrets::status_of(ch, held.as_ref()) }));
        }
        Ok(json!({ "server": node.server(), "channels": rows }))
    }

    async fn test(&self, node: &dyn NodeHandle, body: Value) -> Result<Value, DutyError> {
        #[derive(Deserialize)]
        struct Req {
            channel: ObjectId,
            #[serde(default)]
            to: Option<String>,
        }
        let req: Req =
            serde_json::from_value(body).map_err(|e| DutyError::BadRequest(e.to_string()))?;
        let state = node.state();
        let ch = state
            .channels
            .get(&req.channel)
            .ok_or_else(|| DutyError::NotFound(format!("no alert channel {}", req.channel)))?;
        let to = req.to.filter(|t| !t.trim().is_empty());
        if to.is_none() && ch.target.trim().is_empty() {
            return Err(DutyError::BadRequest(
                "this channel has no target; give one in to".into(),
            ));
        }
        let msg = Message::test(&state, &node.server(), ch, node.now_ms());
        let secret = match self.secret_for(node, ch).await {
            Ok(s) => s,
            Err(e) => return Ok(json!({ "ok": false, "detail": e })),
        };
        let sink = self.sink(node).map_err(DutyError::Failed)?;
        let r = sink.send(ch, &secret, to.as_deref(), &msg).await;
        let (ok, detail) = match r {
            Ok(d) => (true, d),
            Err(e) => (false, e),
        };
        let recorded = node
            .write(
                Draft::new(Action::ChannelTested {
                    channel: ch.id.clone(),
                    ok,
                    detail: detail.clone(),
                }),
                false,
            )
            .is_ok();
        Ok(json!({
            "ok": ok,
            "detail": detail,
            "simulated": node.simulated(),
            "recorded": recorded,
        }))
    }
}

fn voter(state: &CombState, from: &ServerInfo) -> Result<(), DutyError> {
    let known = state
        .servers
        .get(&from.id)
        .is_some_and(|s| s.state == ServerState::Active && s.has(Role::Voter));
    if known {
        Ok(())
    } else {
        Err(DutyError::Forbidden(
            "only active voters exchange channel credentials".into(),
        ))
    }
}

#[async_trait]
impl Duty for AlertsDuty {
    fn name(&self) -> &'static str {
        NAME
    }

    fn every_ms(&self) -> u64 {
        5_000
    }

    async fn tick(&self, ctx: &DutyCtx<'_>) -> DutyOutcome {
        let mut out = DutyOutcome::default();
        if !self.cfg.enabled {
            return out;
        }
        let voter = ctx.has_role(Role::Voter);
        if voter {
            self.sync_secrets(ctx, &mut out).await;
        }
        if ctx.controller {
            let input = PlanInput {
                state: ctx.state,
                cell: ctx.cell,
                unreachable: ctx.unreachable,
                now_ms: ctx.now_ms,
                cfg: &self.cfg,
            };
            let p = plan(&input);
            out.errors.extend(p.problems);
            if !p.jobs.is_empty() {
                let (drafts, errors) = self.run(ctx.node, p.jobs).await;
                let ok = drafts
                    .iter()
                    .filter(|d| {
                        matches!(&d.action, Action::AlertSent { ok: true, .. })
                            || matches!(&d.action, Action::Note { text } if text.contains(": ok: "))
                    })
                    .count();
                *self.last_sent.lock() = Some((ctx.now_ms, ok, drafts.len() - ok));
                out.errors.extend(errors);
                out.controller_drafts.extend(drafts);
            }
        }
        if voter || ctx.controller {
            let channels = ctx.state.channels.values().filter(|c| c.enabled).count();
            let last = match *self.last_sent.lock() {
                Some((at, ok, failed)) => format!(
                    "; last round {}: {ok} sent, {failed} failed",
                    crate::message::utc(at)
                ),
                None => String::new(),
            };
            out.services.push(ServiceReport {
                name: "alert-delivery".into(),
                kind: "ops".into(),
                healthy: out.errors.is_empty(),
                role: if ctx.controller {
                    "controller"
                } else {
                    "standby"
                }
                .into(),
                detail: format!(
                    "{channels} channel(s){}{last}",
                    if ctx.node.simulated() && self.sink.is_none() {
                        ", simulated"
                    } else {
                        ""
                    }
                ),
            });
        }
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
        match call {
            "secret_put" => {
                voter(&state, from)?;
                let put: Put = serde_json::from_slice(body)
                    .map_err(|e| DutyError::BadRequest(e.to_string()))?;
                let ch = state.channels.get(&put.channel).ok_or_else(|| {
                    DutyError::NotFound(format!("no alert channel {}", put.channel))
                })?;
                if !secrets::valid_version(&put.version) {
                    return Err(DutyError::BadRequest("bad version".into()));
                }
                let fields = secrets::open_put(&node.key(), &put).map_err(DutyError::BadRequest)?;
                check_fields(ch.kind, &fields).map_err(DutyError::BadRequest)?;
                let store = self
                    .store(node)
                    .ok_or_else(|| DutyError::Failed("no secret store on this server".into()))?;
                secrets::write(store.as_ref(), &ch.id, &put.version, &fields).await?;
                Ok(b"{\"stored\":true}".to_vec())
            }
            "secret_pull" => {
                voter(&state, from)?;
                let pull: Pull = serde_json::from_slice(body)
                    .map_err(|e| DutyError::BadRequest(e.to_string()))?;
                let ch = state.channels.get(&pull.channel).ok_or_else(|| {
                    DutyError::NotFound(format!("no alert channel {}", pull.channel))
                })?;
                let store = self
                    .store(node)
                    .ok_or_else(|| DutyError::NotFound("no secret store on this server".into()))?;
                let held = secrets::read(store.as_ref(), ch)
                    .await?
                    .filter(|s| s.get(secrets::VERSION_FIELD) == Some(&pull.version))
                    .ok_or_else(|| {
                        DutyError::NotFound(format!(
                            "this server does not hold version {} of {}",
                            pull.version, pull.channel
                        ))
                    })?;
                let put = secrets::seal_for(&from.public_key, &ch.id, &pull.version, &held)
                    .map_err(DutyError::Failed)?;
                Ok(serde_json::to_vec(&put).expect("put serializes"))
            }
            other => Err(DutyError::NotFound(format!("{NAME}/{other}"))),
        }
    }

    async fn local(
        &self,
        node: &dyn NodeHandle,
        call: &str,
        body: Value,
    ) -> Result<Value, DutyError> {
        match call {
            "secret_set" => self.set_secret(node, body).await,
            "secret_status" => self.status(node).await,
            "test" => self.test(node, body).await,
            other => Err(DutyError::NotFound(format!("{NAME}/{other}"))),
        }
    }
}
