use crate::ids::{AppRef, Recipient};
use crate::store::{Batch, Db, StoreError, seq_key};
use celliary_cell::Placement;
use celliary_core::{CellId, CombState, Role, ServerId, ServerState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const MAX_HOPS: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemType {
    Handoff,
    Merge,
    Export,
    Import,
    UnitLost,
    NameLost,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub stream: String,
    pub seq: u64,
    pub app: AppRef,
    pub from_cell: CellId,
    pub from_server: ServerId,
    pub to_cell: CellId,
    pub recipient: Recipient,
    pub op: String,
    #[serde(rename = "type")]
    pub kind: ItemType,
    pub body: Value,
    pub at_ms: u64,
    pub hops: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutState {
    Queued,
    Held,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutRecord {
    pub item: Item,
    pub state: OutState,
    pub holder: Option<ServerId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamMeta {
    pub stream: String,
    pub app: AppRef,
    pub to_cell: CellId,
    pub holder: Option<ServerId>,
    pub fails: u32,
    pub next_ms: u64,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutKey {
    pub stream: String,
    pub seq: u64,
    pub done_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum InState {
    Held { feed: u64 },
    Consumed { at_ms: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DKey {
    pub stream: String,
    pub seq: u64,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedRecord {
    pub id: u64,
    pub item: Item,
    pub received_ms: u64,
    pub leased_until: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Enqueued {
    pub stream: String,
    pub seq: u64,
    pub duplicate: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Deliver {
    pub stream: String,
    pub from: u64,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusQuery {
    pub stream: String,
    pub seqs: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusReply {
    pub consumed: Vec<u64>,
    pub held: Vec<u64>,
    pub unknown: Vec<u64>,
}

pub struct NewItem<'a> {
    pub origin: &'a ServerId,
    pub from_cell: &'a CellId,
    pub app: &'a AppRef,
    pub to_cell: &'a CellId,
    pub recipient: &'a Recipient,
    pub op: &'a str,
    pub kind: ItemType,
    pub body: Value,
    pub now_ms: u64,
    pub hops: u32,
}

pub fn app_tag(app: &AppRef) -> String {
    format!("{}.{}", app.level, app.app)
}

pub fn stream_id(origin: &ServerId, to_cell: &CellId, app: &AppRef) -> String {
    format!("{origin}>{to_cell}>{}", app_tag(app))
}

fn out_seq_key(stream: &str) -> String {
    format!("o.seq/{stream}")
}

fn out_item_prefix(stream: &str) -> String {
    format!("o.item/{stream}/")
}

fn out_item_key(stream: &str, seq: u64) -> String {
    format!("o.item/{stream}/{}", seq_key(seq))
}

fn out_meta_key(stream: &str) -> String {
    format!("o.stream/{stream}")
}

fn out_key(app: &AppRef, recipient: &Recipient, op: &str) -> String {
    format!("o.key/{}|{}|{op}", app_tag(app), recipient.key())
}

fn in_seen_key(stream: &str) -> String {
    format!("i.seen/{stream}")
}

fn in_state_key(stream: &str, seq: u64) -> String {
    format!("i.st/{stream}/{}", seq_key(seq))
}

fn dedup_key(app: &AppRef, recipient: &Recipient, op: &str) -> String {
    format!("i.dkey/{}|{}|{op}", app_tag(app), recipient.key())
}

fn feed_prefix(app: &AppRef) -> String {
    format!("f.item/{}/", app_tag(app))
}

fn feed_key(app: &AppRef, id: u64) -> String {
    format!("f.item/{}/{}", app_tag(app), seq_key(id))
}

const FEED_NEXT: &str = "f.next";

fn enqueue_into(
    db: &Db,
    n: NewItem<'_>,
    batch: &mut Batch,
    check: bool,
) -> Result<Enqueued, StoreError> {
    let okey = out_key(n.app, n.recipient, n.op);
    if check && let Some(found) = db.get::<OutKey>(&okey)? {
        return Ok(Enqueued {
            stream: found.stream,
            seq: found.seq,
            duplicate: true,
        });
    }
    let stream = stream_id(n.origin, n.to_cell, n.app);
    let seq = db.get::<u64>(&out_seq_key(&stream))?.unwrap_or(0) + 1;
    let item = Item {
        stream: stream.clone(),
        seq,
        app: n.app.clone(),
        from_cell: n.from_cell.clone(),
        from_server: n.origin.clone(),
        to_cell: n.to_cell.clone(),
        recipient: n.recipient.clone(),
        op: n.op.to_string(),
        kind: n.kind,
        body: n.body,
        at_ms: n.now_ms,
        hops: n.hops,
    };
    batch.put(out_seq_key(&stream), &seq);
    batch.put(
        out_item_key(&stream, seq),
        &OutRecord {
            item,
            state: OutState::Queued,
            holder: None,
        },
    );
    batch.put(
        okey,
        &OutKey {
            stream: stream.clone(),
            seq,
            done_ms: None,
        },
    );
    if db.get::<StreamMeta>(&out_meta_key(&stream))?.is_none() {
        batch.put(
            out_meta_key(&stream),
            &StreamMeta {
                stream: stream.clone(),
                app: n.app.clone(),
                to_cell: n.to_cell.clone(),
                holder: None,
                fails: 0,
                next_ms: 0,
                last_error: None,
            },
        );
    }
    Ok(Enqueued {
        stream,
        seq,
        duplicate: false,
    })
}

pub fn enqueue(db: &Db, n: NewItem<'_>) -> Result<Enqueued, StoreError> {
    enqueue_with(db, n, Batch::new())
}

pub fn enqueue_with(db: &Db, n: NewItem<'_>, mut batch: Batch) -> Result<Enqueued, StoreError> {
    let _g = db.lock();
    let out = enqueue_into(db, n, &mut batch, true)?;
    db.commit(batch)?;
    Ok(out)
}

pub fn streams(db: &Db) -> Result<Vec<StreamMeta>, StoreError> {
    Ok(db
        .scan::<StreamMeta>("o.stream/")?
        .into_iter()
        .map(|(_, m)| m)
        .collect())
}

pub fn outbox(db: &Db, stream: &str) -> Result<Vec<OutRecord>, StoreError> {
    Ok(db
        .scan::<OutRecord>(&out_item_prefix(stream))?
        .into_iter()
        .map(|(_, r)| r)
        .collect())
}

pub fn set_holder(db: &Db, stream: &str, holder: &ServerId) -> Result<bool, StoreError> {
    let _g = db.lock();
    let Some(mut meta) = db.get::<StreamMeta>(&out_meta_key(stream))? else {
        return Ok(false);
    };
    if meta.holder.as_ref() == Some(holder) {
        return Ok(false);
    }
    let mut batch = Batch::new();
    for (k, mut r) in db.scan::<OutRecord>(&out_item_prefix(stream))? {
        if r.state == OutState::Held {
            r.state = OutState::Queued;
            r.holder = None;
            batch.put(k, &r);
        }
    }
    meta.holder = Some(holder.clone());
    batch.put(out_meta_key(stream), &meta);
    db.commit(batch)?;
    Ok(true)
}

pub fn next_delivery(db: &Db, stream: &str, limit: usize) -> Result<Option<Deliver>, StoreError> {
    let all = outbox(db, stream)?;
    let Some(first) = all.first() else {
        return Ok(None);
    };
    let items: Vec<Item> = all
        .iter()
        .filter(|r| r.state == OutState::Queued)
        .take(limit)
        .map(|r| r.item.clone())
        .collect();
    if items.is_empty() {
        return Ok(None);
    }
    Ok(Some(Deliver {
        stream: stream.to_string(),
        from: first.item.seq,
        items,
    }))
}

pub fn mark_held(db: &Db, stream: &str, upto: u64, holder: &ServerId) -> Result<usize, StoreError> {
    let _g = db.lock();
    let mut batch = Batch::new();
    let mut n = 0;
    for (k, mut r) in db.scan::<OutRecord>(&out_item_prefix(stream))? {
        if r.item.seq <= upto && r.state == OutState::Queued {
            r.state = OutState::Held;
            r.holder = Some(holder.clone());
            batch.put(k, &r);
            n += 1;
        }
    }
    db.commit(batch)?;
    Ok(n)
}

pub fn held(db: &Db, stream: &str) -> Result<Vec<u64>, StoreError> {
    Ok(outbox(db, stream)?
        .into_iter()
        .filter(|r| r.state == OutState::Held)
        .map(|r| r.item.seq)
        .collect())
}

pub fn apply_status(
    db: &Db,
    stream: &str,
    reply: &StatusReply,
    now_ms: u64,
) -> Result<(usize, usize), StoreError> {
    let _g = db.lock();
    let mut batch = Batch::new();
    let (mut done, mut again) = (0, 0);
    for seq in &reply.consumed {
        let key = out_item_key(stream, *seq);
        if let Some(r) = db.get::<OutRecord>(&key)? {
            batch.delete(key);
            let okey = out_key(&r.item.app, &r.item.recipient, &r.item.op);
            batch.put(
                okey,
                &OutKey {
                    stream: stream.to_string(),
                    seq: *seq,
                    done_ms: Some(now_ms),
                },
            );
            done += 1;
        }
    }
    for seq in &reply.unknown {
        let key = out_item_key(stream, *seq);
        if let Some(mut r) = db.get::<OutRecord>(&key)?
            && r.state == OutState::Held
        {
            r.state = OutState::Queued;
            r.holder = None;
            batch.put(key, &r);
            again += 1;
        }
    }
    db.commit(batch)?;
    Ok((done, again))
}

pub fn note_failure(
    db: &Db,
    stream: &str,
    error: &str,
    now_ms: u64,
    base_ms: u64,
) -> Result<(), StoreError> {
    let _g = db.lock();
    if let Some(mut meta) = db.get::<StreamMeta>(&out_meta_key(stream))? {
        meta.fails = meta.fails.saturating_add(1);
        meta.next_ms = now_ms + backoff(base_ms, meta.fails);
        meta.last_error = Some(error.to_string());
        let mut b = Batch::new();
        b.put(out_meta_key(stream), &meta);
        db.commit(b)?;
    }
    Ok(())
}

pub fn note_success(db: &Db, stream: &str) -> Result<(), StoreError> {
    let _g = db.lock();
    if let Some(mut meta) = db.get::<StreamMeta>(&out_meta_key(stream))?
        && (meta.fails > 0 || meta.next_ms > 0 || meta.last_error.is_some())
    {
        meta.fails = 0;
        meta.next_ms = 0;
        meta.last_error = None;
        let mut b = Batch::new();
        b.put(out_meta_key(stream), &meta);
        db.commit(b)?;
    }
    Ok(())
}

pub fn backoff(base_ms: u64, fails: u32) -> u64 {
    base_ms.saturating_mul(1u64 << fails.min(6)).min(60_000)
}

pub fn receive(db: &Db, d: &Deliver, now_ms: u64) -> Result<u64, StoreError> {
    let _g = db.lock();
    let mut seen = db.get::<u64>(&in_seen_key(&d.stream))?.unwrap_or(0);
    if d.from > 0 && seen < d.from - 1 {
        seen = d.from - 1;
    }
    let mut next_feed = db.get::<u64>(FEED_NEXT)?.unwrap_or(0);
    let mut batch = Batch::new();
    let mut items: Vec<&Item> = d.items.iter().filter(|i| i.stream == d.stream).collect();
    items.sort_by_key(|i| i.seq);
    let mut fresh: BTreeMap<String, ()> = BTreeMap::new();
    for it in items {
        if it.seq <= seen {
            continue;
        }
        if it.seq != seen + 1 {
            break;
        }
        let dkey = dedup_key(&it.app, &it.recipient, &it.op);
        let duplicate = fresh.contains_key(&dkey) || db.get::<DKey>(&dkey)?.is_some();
        if duplicate {
            batch.put(
                in_state_key(&d.stream, it.seq),
                &InState::Consumed { at_ms: now_ms },
            );
        } else {
            next_feed += 1;
            batch.put(
                feed_key(&it.app, next_feed),
                &FeedRecord {
                    id: next_feed,
                    item: it.clone(),
                    received_ms: now_ms,
                    leased_until: 0,
                },
            );
            batch.put(
                &dkey,
                &DKey {
                    stream: d.stream.clone(),
                    seq: it.seq,
                    at_ms: now_ms,
                },
            );
            batch.put(
                in_state_key(&d.stream, it.seq),
                &InState::Held { feed: next_feed },
            );
            fresh.insert(dkey, ());
        }
        seen = it.seq;
    }
    batch.put(in_seen_key(&d.stream), &seen);
    batch.put(FEED_NEXT, &next_feed);
    db.commit(batch)?;
    Ok(seen)
}

pub fn status(db: &Db, q: &StatusQuery) -> Result<StatusReply, StoreError> {
    let mut out = StatusReply::default();
    for seq in &q.seqs {
        match db.get::<InState>(&in_state_key(&q.stream, *seq))? {
            Some(InState::Consumed { .. }) => out.consumed.push(*seq),
            Some(InState::Held { .. }) => out.held.push(*seq),
            None => out.unknown.push(*seq),
        }
    }
    Ok(out)
}

pub fn feed(db: &Db, app: &AppRef) -> Result<Vec<FeedRecord>, StoreError> {
    Ok(db
        .scan::<FeedRecord>(&feed_prefix(app))?
        .into_iter()
        .map(|(_, r)| r)
        .collect())
}

pub fn feed_apps(db: &Db) -> Result<BTreeMap<AppRef, usize>, StoreError> {
    let mut out = BTreeMap::new();
    for (_, r) in db.scan::<FeedRecord>("f.item/")? {
        *out.entry(r.item.app).or_insert(0) += 1;
    }
    Ok(out)
}

pub fn pull(
    db: &Db,
    app: &AppRef,
    limit: usize,
    now_ms: u64,
    lease_ms: u64,
) -> Result<Vec<FeedRecord>, StoreError> {
    let _g = db.lock();
    let mut batch = Batch::new();
    let mut out = Vec::new();
    for (k, mut r) in db.scan::<FeedRecord>(&feed_prefix(app))? {
        if out.len() >= limit {
            break;
        }
        if r.leased_until > now_ms {
            continue;
        }
        r.leased_until = now_ms + lease_ms;
        batch.put(k, &r);
        out.push(r);
    }
    db.commit(batch)?;
    Ok(out)
}

pub fn ack(db: &Db, app: &AppRef, ids: &[u64], now_ms: u64) -> Result<usize, StoreError> {
    let _g = db.lock();
    let mut batch = Batch::new();
    let mut n = 0;
    for id in ids {
        let key = feed_key(app, *id);
        if let Some(r) = db.get::<FeedRecord>(&key)? {
            batch.delete(key);
            batch.put(
                in_state_key(&r.item.stream, r.item.seq),
                &InState::Consumed { at_ms: now_ms },
            );
            n += 1;
        }
    }
    db.commit(batch)?;
    Ok(n)
}

pub struct Forward<'a> {
    pub origin: &'a ServerId,
    pub from_cell: &'a CellId,
    pub to_cell: &'a CellId,
    pub now_ms: u64,
}

pub fn forward(
    db: &Db,
    record: &FeedRecord,
    f: Forward<'_>,
) -> Result<Option<Enqueued>, StoreError> {
    let _g = db.lock();
    let key = feed_key(&record.item.app, record.id);
    let Some(current) = db.get::<FeedRecord>(&key)? else {
        return Ok(None);
    };
    if current.leased_until > f.now_ms || current.item.hops >= MAX_HOPS {
        return Ok(None);
    }
    let mut batch = Batch::new();
    let it = &current.item;
    let enq = Some(enqueue_into(
        db,
        NewItem {
            origin: f.origin,
            from_cell: f.from_cell,
            app: &it.app,
            to_cell: f.to_cell,
            recipient: &it.recipient,
            op: &it.op,
            kind: it.kind,
            body: it.body.clone(),
            now_ms: f.now_ms,
            hops: it.hops + 1,
        },
        &mut batch,
        false,
    )?);
    batch.delete(key);
    batch.put(
        in_state_key(&it.stream, it.seq),
        &InState::Consumed { at_ms: f.now_ms },
    );
    db.commit(batch)?;
    Ok(enq)
}

pub fn gc(db: &Db, now_ms: u64, retention_ms: u64, dedup_ms: u64) -> Result<usize, StoreError> {
    let _g = db.lock();
    let mut batch = Batch::new();
    for (k, st) in db.scan::<InState>("i.st/")? {
        if let InState::Consumed { at_ms } = st
            && now_ms.saturating_sub(at_ms) > retention_ms
        {
            batch.delete(k);
        }
    }
    for (k, d) in db.scan::<DKey>("i.dkey/")? {
        if now_ms.saturating_sub(d.at_ms) > dedup_ms {
            batch.delete(k);
        }
    }
    for (k, o) in db.scan::<OutKey>("o.key/")? {
        if o.done_ms
            .is_some_and(|t| now_ms.saturating_sub(t) > dedup_ms)
        {
            batch.delete(k);
        }
    }
    let n = batch.ops.len();
    db.commit(batch)?;
    Ok(n)
}

pub fn holder(
    state: &CombState,
    placement: &Placement,
    app: &AppRef,
    cell: &CellId,
) -> Option<ServerId> {
    let active = |s: &ServerId| {
        state
            .servers
            .get(s)
            .is_some_and(|x| x.state == ServerState::Active && &x.cell == cell)
    };
    let mut candidates: Vec<ServerId> = placement
        .app_servers(&app.level, &app.app, cell)
        .into_iter()
        .filter(active)
        .collect();
    if candidates.is_empty() {
        candidates = state
            .cell_servers(cell)
            .filter(|s| s.state == ServerState::Active && s.has(Role::Voter))
            .map(|s| s.id.clone())
            .collect();
    }
    if candidates.is_empty() {
        candidates = state
            .cell_servers(cell)
            .filter(|s| s.state == ServerState::Active)
            .map(|s| s.id.clone())
            .collect();
    }
    let tag = app_tag(app);
    candidates.into_iter().max_by_key(|s| {
        (
            celliary_cell::placement::rendezvous(&tag, cell, s),
            s.clone(),
        )
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueSummary {
    pub stream: String,
    pub app: String,
    pub to_cell: CellId,
    pub holder: Option<ServerId>,
    pub queued: usize,
    pub held: usize,
    pub fails: u32,
    pub last_error: Option<String>,
}

pub fn summaries(db: &Db) -> Result<Vec<QueueSummary>, StoreError> {
    let mut out = Vec::new();
    for meta in streams(db)? {
        let items = outbox(db, &meta.stream)?;
        out.push(QueueSummary {
            stream: meta.stream.clone(),
            app: meta.app.to_string(),
            to_cell: meta.to_cell.clone(),
            holder: meta.holder.clone(),
            queued: items.iter().filter(|r| r.state == OutState::Queued).count(),
            held: items.iter().filter(|r| r.state == OutState::Held).count(),
            fails: meta.fails,
            last_error: meta.last_error.clone(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::UnitRef;
    use crate::store::MemStore;
    use proptest::prelude::*;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    fn app() -> AppRef {
        AppRef::parse("prod", "chat").unwrap()
    }

    fn sid(s: &str) -> ServerId {
        ServerId::new(s).unwrap()
    }

    fn cid(s: &str) -> CellId {
        CellId::new(s).unwrap()
    }

    fn put(db: &Db, unit: &str, op: &str, now: u64) -> Enqueued {
        enqueue(
            db,
            NewItem {
                origin: &sid("mad-1"),
                from_cell: &cid("madrid"),
                app: &app(),
                to_cell: &cid("frankfurt"),
                recipient: &Recipient::Unit(UnitRef::new("room", unit).unwrap()),
                op,
                kind: ItemType::Handoff,
                body: serde_json::json!({ "op": op }),
                now_ms: now,
                hops: 0,
            },
        )
        .unwrap()
    }

    fn sync(sender: &Db, holder: &Db, holder_id: &ServerId, now: u64) {
        for meta in streams(sender).unwrap() {
            set_holder(sender, &meta.stream, holder_id).unwrap();
            if let Some(d) = next_delivery(sender, &meta.stream, 100).unwrap() {
                let upto = receive(holder, &d, now).unwrap();
                mark_held(sender, &meta.stream, upto, holder_id).unwrap();
            }
            let seqs = held(sender, &meta.stream).unwrap();
            let reply = status(
                holder,
                &StatusQuery {
                    stream: meta.stream.clone(),
                    seqs,
                },
            )
            .unwrap();
            apply_status(sender, &meta.stream, &reply, now).unwrap();
        }
    }

    fn drain(holder: &Db, now: u64) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let got = pull(holder, &app(), 10, now, 1_000).unwrap();
            if got.is_empty() {
                return out;
            }
            let ids: Vec<u64> = got.iter().map(|r| r.id).collect();
            out.extend(got.into_iter().map(|r| r.item.op));
            ack(holder, &app(), &ids, now).unwrap();
        }
    }

    #[test]
    fn items_arrive_once_in_order_and_the_sender_forgets_them() {
        let (s, h) = (Db::memory(), Db::memory());
        let hid = sid("fra-1");
        for i in 0..5 {
            put(&s, "r1", &format!("op-{i}"), 10);
        }
        assert!(put(&s, "r1", "op-2", 11).duplicate);
        sync(&s, &h, &hid, 20);
        sync(&s, &h, &hid, 21);
        assert_eq!(drain(&h, 30), vec!["op-0", "op-1", "op-2", "op-3", "op-4"]);
        sync(&s, &h, &hid, 40);
        let meta = &streams(&s).unwrap()[0];
        assert!(outbox(&s, &meta.stream).unwrap().is_empty());
        assert!(put(&s, "r1", "op-2", 50).duplicate);
    }

    #[test]
    fn a_gap_is_refused_until_the_missing_item_arrives() {
        let (s, h) = (Db::memory(), Db::memory());
        for i in 0..3 {
            put(&s, "r1", &format!("op-{i}"), 10);
        }
        let stream = streams(&s).unwrap()[0].stream.clone();
        let mut d = next_delivery(&s, &stream, 10).unwrap().unwrap();
        let first = d.items.remove(0);
        assert_eq!(receive(&h, &d, 20).unwrap(), 0);
        d.items.insert(0, first);
        assert_eq!(receive(&h, &d, 21).unwrap(), 3);
        assert_eq!(receive(&h, &d, 22).unwrap(), 3);
        assert_eq!(feed(&h, &app()).unwrap().len(), 3);
    }

    #[test]
    fn a_new_holder_gets_everything_not_yet_consumed() {
        let s = Db::memory();
        let (h1, h2) = (Db::memory(), Db::memory());
        let (a, b) = (sid("fra-1"), sid("fra-2"));
        for i in 0..4 {
            put(&s, "r1", &format!("op-{i}"), 10);
        }
        sync(&s, &h1, &a, 20);
        let first = pull(&h1, &app(), 2, 21, 1_000).unwrap();
        ack(&h1, &app(), &[first[0].id, first[1].id], 22).unwrap();
        sync(&s, &h1, &a, 23);
        sync(&s, &h2, &b, 30);
        assert_eq!(drain(&h2, 40), vec!["op-2", "op-3"]);
        sync(&s, &h2, &b, 50);
        let stream = streams(&s).unwrap()[0].stream.clone();
        assert!(outbox(&s, &stream).unwrap().is_empty());
    }

    #[test]
    fn forwarding_keeps_the_operation_and_counts_hops() {
        let (s, h) = (Db::memory(), Db::memory());
        put(&s, "r1", "op-0", 10);
        sync(&s, &h, &sid("fra-1"), 20);
        let rec = feed(&h, &app()).unwrap().remove(0);
        let enq = forward(
            &h,
            &rec,
            Forward {
                origin: &sid("fra-1"),
                from_cell: &cid("frankfurt"),
                to_cell: &cid("virginia"),
                now_ms: 30,
            },
        )
        .unwrap()
        .unwrap();
        assert!(!enq.duplicate);
        assert!(feed(&h, &app()).unwrap().is_empty());
        let out = outbox(&h, &enq.stream).unwrap();
        assert_eq!(out[0].item.op, "op-0");
        assert_eq!(out[0].item.hops, 1);
        let st = status(
            &h,
            &StatusQuery {
                stream: rec.item.stream.clone(),
                seqs: vec![1],
            },
        )
        .unwrap();
        assert_eq!(st.consumed, vec![1]);
    }

    #[test]
    fn garbage_collection_drops_old_markers_only() {
        let (s, h) = (Db::memory(), Db::memory());
        put(&s, "r1", "op-0", 10);
        sync(&s, &h, &sid("fra-1"), 20);
        drain(&h, 30);
        sync(&s, &h, &sid("fra-1"), 31);
        assert_eq!(gc(&h, 100, 1_000, 10_000).unwrap(), 0);
        assert!(gc(&h, 5_000, 1_000, 10_000).unwrap() > 0);
        assert!(gc(&s, 50_000, 1_000, 10_000).unwrap() > 0);
        assert!(!put(&s, "r1", "op-0", 60_000).duplicate);
    }

    #[test]
    fn records_survive_a_restart_of_a_file_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sdk.redb");
        let hid = sid("fra-1");
        let h = Db::memory();
        {
            let s = Db::new(Arc::new(crate::store::FileStore::open(&path).unwrap()));
            put(&s, "r1", "op-0", 10);
            put(&s, "r1", "op-1", 10);
        }
        let s = Db::new(Arc::new(crate::store::FileStore::open(&path).unwrap()));
        assert!(put(&s, "r1", "op-1", 11).duplicate);
        sync(&s, &h, &hid, 20);
        assert_eq!(drain(&h, 30), vec!["op-0", "op-1"]);
    }

    #[derive(Clone, Debug)]
    enum Step {
        Send(u8, u8),
        Deliver {
            lose_request: bool,
            lose_reply: bool,
        },
        Status {
            lose: bool,
        },
        Pull {
            ack: bool,
        },
        Restart,
        Wait,
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            4 => (0u8..3, 0u8..12).prop_map(|(u, o)| Step::Send(u, o)),
            3 => (any::<bool>(), any::<bool>()).prop_map(|(a, b)| Step::Deliver { lose_request: a, lose_reply: b }),
            2 => any::<bool>().prop_map(|lose| Step::Status { lose }),
            3 => any::<bool>().prop_map(|ack| Step::Pull { ack }),
            1 => Just(Step::Restart),
            1 => Just(Step::Wait),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]
        #[test]
        fn every_operation_reaches_the_app_exactly_once_and_in_order(steps in prop::collection::vec(step(), 1..80)) {
            let sender_store: Arc<dyn crate::store::Store> = Arc::new(MemStore::new());
            let holder_store: Arc<dyn crate::store::Store> = Arc::new(MemStore::new());
            let mut s = Db::new(sender_store.clone());
            let mut h = Db::new(holder_store.clone());
            let hid = sid("fra-1");
            let mut now = 1_000u64;
            let mut sent: BTreeSet<(u8, u8)> = BTreeSet::new();
            let mut order: Vec<String> = Vec::new();
            let mut consumed: Vec<String> = Vec::new();
            for st in steps {
                now += 10;
                match st {
                    Step::Send(u, o) => {
                        put(&s, &format!("u{u}"), &format!("u{u}-op{o}"), now);
                        if sent.insert((u, o)) {
                            order.push(format!("u{u}-op{o}"));
                        }
                    }
                    Step::Deliver { lose_request, lose_reply } => {
                        for meta in streams(&s).unwrap() {
                            set_holder(&s, &meta.stream, &hid).unwrap();
                            if let Some(d) = next_delivery(&s, &meta.stream, 3).unwrap() {
                                if lose_request { continue; }
                                let upto = receive(&h, &d, now).unwrap();
                                if !lose_reply {
                                    mark_held(&s, &meta.stream, upto, &hid).unwrap();
                                }
                            }
                        }
                    }
                    Step::Status { lose } => {
                        for meta in streams(&s).unwrap() {
                            let seqs = held(&s, &meta.stream).unwrap();
                            let reply = status(&h, &StatusQuery { stream: meta.stream.clone(), seqs }).unwrap();
                            if !lose {
                                apply_status(&s, &meta.stream, &reply, now).unwrap();
                            }
                        }
                    }
                    Step::Pull { ack: do_ack } => {
                        let got = pull(&h, &app(), 2, now, 50).unwrap();
                        if do_ack {
                            let ids: Vec<u64> = got.iter().map(|r| r.id).collect();
                            consumed.extend(got.into_iter().map(|r| r.item.op));
                            ack(&h, &app(), &ids, now).unwrap();
                        }
                    }
                    Step::Restart => {
                        s = Db::new(sender_store.clone());
                        h = Db::new(holder_store.clone());
                    }
                    Step::Wait => now += 100,
                }
            }
            for _ in 0..200 {
                now += 100;
                sync(&s, &h, &hid, now);
                consumed.extend(drain(&h, now));
                let busy = streams(&s).unwrap().iter().any(|m| !outbox(&s, &m.stream).unwrap().is_empty());
                if !busy { break; }
            }
            let mut unique = consumed.clone();
            unique.sort();
            unique.dedup();
            prop_assert_eq!(unique.len(), consumed.len(), "duplicates: {:?}", consumed);
            let mut expected = order.clone();
            expected.sort();
            prop_assert_eq!(unique, expected);
            for meta in streams(&s).unwrap() {
                prop_assert!(outbox(&s, &meta.stream).unwrap().is_empty());
            }
            let ids: Vec<u64> = feed(&h, &app()).unwrap().iter().map(|r| r.id).collect();
            prop_assert!(ids.is_empty());
        }
    }
}
