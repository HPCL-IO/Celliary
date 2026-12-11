use celliary_core::action::Draft;
use celliary_core::fixture::Fixture;
use celliary_core::hlc::{HlcClock, ManualTime};
use celliary_core::*;
use celliary_journal::*;
use rand::{RngExt, SeedableRng};
use std::collections::BTreeSet;
use std::sync::Arc;

struct Node {
    id: ServerId,
    journal: Journal,
}

struct Net {
    time: ManualTime,
    nodes: Vec<Node>,
}

fn owner() -> Author {
    Author::Admin(AdminId::new("owner").unwrap())
}

impl Net {
    fn new(f: &Fixture, servers: &[ServerId]) -> Self {
        let time = ManualTime::new(f.clock_ms + 1_000);
        let nodes = servers
            .iter()
            .map(|s| {
                let state = f.state();
                let cell = state.servers[s].cell.clone();
                let clock = Arc::new(HlcClock::new(Arc::new(time.clone())));
                let journal = Journal::open(
                    Store::memory(),
                    clock,
                    JournalConfig::new(f.root.public_b64()),
                    Some(Identity {
                        server: s.clone(),
                        cell,
                        key: f.keys[s].clone(),
                    }),
                )
                .unwrap();
                Node {
                    id: s.clone(),
                    journal,
                }
            })
            .collect();
        Self { time, nodes }
    }

    fn now(&self) -> u64 {
        self.time.now_ms()
    }

    fn sync(&self, a: usize, b: usize) {
        loop {
            let now = self.now();
            let req = self.nodes[a]
                .journal
                .sync_request(&self.nodes[b].id)
                .unwrap();
            let sent = req.vv.clone();
            let resp = self.nodes[b].journal.handle_sync(req, now).unwrap();
            let more = resp.more;
            self.nodes[a].journal.apply_response(resp, now).unwrap();
            self.nodes[b].journal.note_sent(&self.nodes[a].id, &sent);
            if !more {
                break;
            }
        }
    }

    fn sync_group(&self, group: &[usize]) {
        for _ in 0..2 {
            for &a in group {
                for &b in group {
                    if a != b {
                        self.sync(a, b);
                    }
                }
            }
        }
    }

    fn sync_all(&self) {
        let all: Vec<usize> = (0..self.nodes.len()).collect();
        self.sync_group(&all);
    }
}

fn comb() -> (Fixture, Vec<ServerId>, Vec<ServerId>) {
    let mut f = Fixture::new("acme");
    let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
    let fra = f.standard_cell("frankfurt", "eu", "Frankfurt", 50.1, 8.7);
    (f, mad, fra)
}

#[test]
fn journals_converge_after_gossip() {
    let (f, mad, fra) = comb();
    let servers = vec![
        mad[0].clone(),
        mad[2].clone(),
        mad[4].clone(),
        fra[0].clone(),
        fra[2].clone(),
    ];
    let net = Net::new(&f, &servers);
    let now = net.now();
    net.nodes[0].journal.ingest(f.entries.clone(), now).unwrap();
    net.sync_all();
    let expected = CombState::replay(&f.entries);
    for n in &net.nodes {
        assert_eq!(n.journal.state(), expected);
    }
    let e = net.nodes[3]
        .journal
        .write(
            Draft::new(Action::Note {
                text: "hello".into(),
            }),
            owner(),
            now,
        )
        .unwrap();
    net.sync_all();
    for n in &net.nodes {
        assert!(n.journal.get(&e.id).is_some());
        assert_eq!(n.journal.state().notes.len(), 1);
    }
}

#[test]
fn an_entry_counts_once_voters_on_two_sites_hold_it() {
    let (f, mad, _) = comb();
    let servers = vec![mad[0].clone(), mad[2].clone(), mad[4].clone()];
    let net = Net::new(&f, &servers);
    let now = net.now();
    for n in &net.nodes {
        n.journal.ingest(f.entries.clone(), now).unwrap();
    }
    let e = net.nodes[0]
        .journal
        .write(Draft::new(Action::Note { text: "x".into() }), owner(), now)
        .unwrap();
    assert!(!net.nodes[0].journal.committed(&e.id));
    assert_eq!(net.nodes[0].journal.uncommitted_own(), vec![e.id.clone()]);
    net.sync(1, 0);
    net.sync(0, 1);
    assert!(net.nodes[0].journal.committed(&e.id));
    assert!(net.nodes[0].journal.uncommitted_own().is_empty());
}

#[test]
fn entries_from_unknown_servers_wait_for_their_join() {
    let (f, mad, _) = comb();
    let net = Net::new(&f, &[mad[0].clone()]);
    let now = net.now();
    let mut f2 = f;
    let note = f2.write(
        &mad[1],
        owner(),
        Action::Note {
            text: "early".into(),
        },
    );
    let j = &net.nodes[0].journal;
    let report = j.ingest(vec![note.clone()], now).unwrap();
    assert_eq!(report.added, 0);
    assert_eq!(report.parked, 1);
    let rest: Vec<Entry> = f2
        .entries
        .iter()
        .filter(|e| e.id != note.id)
        .cloned()
        .collect();
    let report = j.ingest(rest, now).unwrap();
    assert_eq!(report.parked, 0);
    assert!(j.get(&note.id).is_some());
    assert_eq!(j.state(), CombState::replay(&f2.entries));
}

#[test]
fn future_entries_wait_and_forgeries_do_not_block_the_real_entry() {
    let (mut f, mad, _) = comb();
    let net = Net::new(&f, &[mad[0].clone()]);
    let now = net.now();
    let j = &net.nodes[0].journal;
    j.ingest(f.entries.clone(), now).unwrap();
    let mut draft = Draft::new(Action::Note {
        text: "from the future".into(),
    });
    draft.at = Some(Hlc::new(now + 60_000, 0));
    let seen = f.vv();
    let future = f.write_seen(&mad[1], owner(), draft, seen);
    let report = j.ingest(vec![future.clone()], now).unwrap();
    assert_eq!(report.parked, 1);
    net.time.advance(61_000);
    j.retry_parked(net.now()).unwrap();
    assert!(j.get(&future.id).is_some());

    let real = f.write(
        &mad[1],
        owner(),
        Action::Note {
            text: "real".into(),
        },
    );
    let mut forged = real.clone();
    forged.set_action(Action::Note {
        text: "forged".into(),
    });
    let report = j.ingest(vec![forged], net.now()).unwrap();
    assert_eq!(report.dropped.len(), 1);
    j.ingest(vec![real.clone()], net.now()).unwrap();
    assert_eq!(
        j.get(&real.id).unwrap().action,
        Action::Note {
            text: "real".into()
        }
    );
}

#[test]
fn late_entries_rewind_to_a_snapshot_and_match_full_replay() {
    let (mut f, mad, fra) = comb();
    let time = ManualTime::new(f.clock_ms + 1_000_000);
    let mut cfg = JournalConfig::new(f.root.public_b64());
    cfg.snapshot_every = 4;
    cfg.max_snapshots = 8;
    let j = Journal::open(
        Store::memory(),
        Arc::new(HlcClock::new(Arc::new(time.clone()))),
        cfg,
        None,
    )
    .unwrap();
    for i in 0..40 {
        let s = if i % 2 == 0 { &mad[0] } else { &fra[0] };
        f.write(
            s,
            owner(),
            Action::Note {
                text: format!("n{i}"),
            },
        );
    }
    let mut entries = f.entries.clone();
    let mut rng = rand::rngs::StdRng::seed_from_u64(7);
    for i in (1..entries.len()).rev() {
        let j = rng.random_range(0..=i);
        entries.swap(i, j);
    }
    for chunk in entries.chunks(3) {
        j.ingest(chunk.to_vec(), time.now_ms()).unwrap();
    }
    assert_eq!(j.state(), CombState::replay(&f.entries));
}

#[test]
fn random_splits_end_in_the_same_state_everywhere() {
    for seed in 0..6u64 {
        let (f, mad, fra) = comb();
        let servers = vec![
            mad[0].clone(),
            mad[2].clone(),
            mad[4].clone(),
            fra[0].clone(),
            fra[2].clone(),
            fra[4].clone(),
        ];
        let net = Net::new(&f, &servers);
        let now = net.now();
        for n in &net.nodes {
            n.journal.ingest(f.entries.clone(), now).unwrap();
        }
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let targets: Vec<ServerId> = mad.iter().chain(fra.iter()).cloned().collect();
        for _round in 0..8 {
            let mut a = Vec::new();
            let mut b = Vec::new();
            for i in 0..net.nodes.len() {
                if rng.random_bool(0.5) {
                    a.push(i)
                } else {
                    b.push(i)
                }
            }
            for _ in 0..6 {
                let i = rng.random_range(0..net.nodes.len());
                net.time.advance(rng.random_range(1..50));
                let target = targets[rng.random_range(0..targets.len())].clone();
                let action = match rng.random_range(0..4) {
                    0 => Action::ServerSetRoles {
                        server: target,
                        roles: BTreeSet::from([Role::Worker, Role::Spare]),
                    },
                    1 => Action::ServerSetRoles {
                        server: target,
                        roles: BTreeSet::from([Role::Worker]),
                    },
                    2 => Action::ServerQuarantine {
                        server: target,
                        reason: "drill".into(),
                    },
                    _ => Action::ServerRelease { server: target },
                };
                let mut draft = Draft::new(action);
                draft.split_confirmed = true;
                let _ = net.nodes[i].journal.write(draft, owner(), net.now());
            }
            net.sync_group(&a);
            net.sync_group(&b);
        }
        net.sync_all();
        let first = net.nodes[0].journal.state();
        for n in &net.nodes[1..] {
            assert_eq!(n.journal.state(), first, "seed {seed}");
        }
        let mut all = Vec::new();
        for n in &net.nodes {
            all.extend(n.journal.page(None, usize::MAX, |_| true));
        }
        assert_eq!(CombState::replay(&all), first, "seed {seed}");
    }
}

#[test]
fn risky_actions_need_confirmation_during_a_split() {
    let (f, mad, _) = comb();
    let net = Net::new(&f, &[mad[0].clone()]);
    let now = net.now();
    let j = &net.nodes[0].journal;
    j.ingest(f.entries.clone(), now).unwrap();
    let view = j.split_view(now);
    assert!(view.split);
    assert_eq!(view.unreachable[0].cell.as_str(), "frankfurt");
    let action = Action::NameClaim {
        name: "alice".into(),
        unit: "u1".into(),
        cell: CellId::new("madrid").unwrap(),
    };
    let err = j
        .write(
            Draft::new(action.clone()),
            Author::Controller(CellId::new("madrid").unwrap()),
            now,
        )
        .unwrap_err();
    assert!(matches!(err, WriteError::SplitConfirmationNeeded(_)));
    let mut draft = Draft::new(action);
    draft.split_confirmed = true;
    j.write(
        draft,
        Author::Controller(CellId::new("madrid").unwrap()),
        now,
    )
    .unwrap();
    let err = j
        .write(
            Draft::new(Action::Note { text: "x".into() }),
            Author::Admin(AdminId::new("nobody").unwrap()),
            now,
        )
        .unwrap_err();
    assert!(matches!(err, WriteError::Rejected(_)));
    j.set_clock_ok(false);
    assert!(matches!(
        j.write(Draft::new(Action::Note { text: "x".into() }), owner(), now),
        Err(WriteError::ClockOff)
    ));
}

#[test]
fn the_journal_survives_a_restart_on_disk() {
    let (f, mad, _) = comb();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("system.redb");
    let time = ManualTime::new(f.clock_ms + 1_000);
    let open = || {
        Journal::open(
            Store::open(&path).unwrap(),
            Arc::new(HlcClock::new(Arc::new(time.clone()))),
            JournalConfig::new(f.root.public_b64()),
            Some(Identity {
                server: mad[0].clone(),
                cell: CellId::new("madrid").unwrap(),
                key: f.keys[&mad[0]].clone(),
            }),
        )
        .unwrap()
    };
    let j = open();
    j.ingest(f.entries.clone(), time.now_ms()).unwrap();
    let a = j
        .write(
            Draft::new(Action::Note { text: "a".into() }),
            owner(),
            time.now_ms(),
        )
        .unwrap();
    j.store().meta_put("session/1", b"x").unwrap();
    let before = j.state();
    drop(j);
    let j = open();
    assert_eq!(j.state(), before);
    let b = j
        .write(
            Draft::new(Action::Note { text: "b".into() }),
            owner(),
            time.now_ms(),
        )
        .unwrap();
    assert_eq!(b.id.seq, a.id.seq + 1);
    assert_eq!(j.store().meta_scan("session/").unwrap().len(), 1);
}
