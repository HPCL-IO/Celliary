use crate::client::Change;
use crate::epoch::Home;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeSet;

pub trait MergeRule: Send + Sync {
    type State;
    type Change: Serialize + DeserializeOwned;

    fn op(&self, change: &Self::Change) -> String;

    fn divergent(&self, state: &Self::State, lost_epoch: u64) -> Vec<Self::Change>;

    fn merge(&self, state: &mut Self::State, change: Self::Change);
}

pub fn changes<R: MergeRule>(rule: &R, state: &R::State, lost_epoch: u64) -> Vec<Change> {
    rule.divergent(state, lost_epoch)
        .into_iter()
        .filter_map(|c| {
            let op = rule.op(&c);
            serde_json::to_value(&c)
                .ok()
                .map(|body| Change { op, body })
        })
        .collect()
}

pub fn apply<R: MergeRule>(rule: &R, state: &mut R::State, body: &Value) -> Result<(), String> {
    let change: R::Change = serde_json::from_value(body.clone()).map_err(|e| e.to_string())?;
    rule.merge(state, change);
    Ok(())
}

pub fn unite_by_id<T, K: Ord>(
    into: &mut Vec<T>,
    other: impl IntoIterator<Item = T>,
    key: impl Fn(&T) -> K,
) -> usize {
    let mut seen: BTreeSet<K> = into.iter().map(&key).collect();
    let mut added = 0;
    for x in other {
        if seen.insert(key(&x)) {
            into.push(x);
            added += 1;
        }
    }
    added
}

pub fn later_wins<'a>(a: &'a Home, b: &'a Home) -> &'a Home {
    if (b.epoch, &b.cell) > (a.epoch, &a.cell) {
        b
    } else {
        a
    }
}

pub fn rejoin<K: Ord + Clone>(
    winner_followers: &BTreeSet<K>,
    loser_followers: &BTreeSet<K>,
) -> Vec<K> {
    loser_followers
        .difference(winner_followers)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::CellId;
    use proptest::prelude::*;
    use serde::Deserialize;

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    struct Msg {
        id: String,
        epoch: u64,
        text: String,
    }

    struct Messages;

    impl MergeRule for Messages {
        type State = Vec<Msg>;
        type Change = Msg;

        fn op(&self, m: &Msg) -> String {
            format!("msg/{}", m.id)
        }

        fn divergent(&self, state: &Vec<Msg>, lost_epoch: u64) -> Vec<Msg> {
            state
                .iter()
                .filter(|m| m.epoch >= lost_epoch)
                .cloned()
                .collect()
        }

        fn merge(&self, state: &mut Vec<Msg>, m: Msg) {
            unite_by_id(state, [m], |m| m.id.clone());
        }
    }

    fn msg(id: &str, epoch: u64) -> Msg {
        Msg {
            id: id.into(),
            epoch,
            text: format!("text {id}"),
        }
    }

    #[test]
    fn messages_are_united_by_id() {
        let mut winner = vec![msg("a", 1), msg("b", 5)];
        let loser = vec![msg("a", 1), msg("c", 5), msg("b", 5)];
        for c in changes(&Messages, &loser, 5) {
            apply(&Messages, &mut winner, &c.body).unwrap();
        }
        let ids: Vec<_> = winner.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
    }

    #[test]
    fn the_later_home_wins_and_the_other_branch_rejoins() {
        let a = Home {
            cell: CellId::new("madrid").unwrap(),
            epoch: 10,
        };
        let b = Home {
            cell: CellId::new("frankfurt").unwrap(),
            epoch: 12,
        };
        assert_eq!(later_wins(&a, &b), &b);
        assert_eq!(later_wins(&b, &a), &b);
        let w: BTreeSet<&str> = ["ann", "bob"].into();
        let l: BTreeSet<&str> = ["bob", "cid"].into();
        assert_eq!(rejoin(&w, &l), ["cid"]);
    }

    proptest! {
        #[test]
        fn uniting_is_order_free_and_idempotent(
            a in proptest::collection::vec(0u8..20, 0..20),
            b in proptest::collection::vec(0u8..20, 0..20),
        ) {
            let to = |v: &Vec<u8>| v.iter().map(|i| msg(&i.to_string(), 1)).collect::<Vec<_>>();
            let mut ab = Vec::new();
            unite_by_id(&mut ab, to(&a), |m| m.id.clone());
            unite_by_id(&mut ab, to(&b), |m| m.id.clone());
            let mut ba = Vec::new();
            unite_by_id(&mut ba, to(&b), |m| m.id.clone());
            unite_by_id(&mut ba, to(&a), |m| m.id.clone());
            let ids = |v: &Vec<Msg>| v.iter().map(|m| m.id.clone()).collect::<BTreeSet<_>>();
            prop_assert_eq!(ids(&ab), ids(&ba));
            prop_assert_eq!(ab.len(), ids(&ab).len());
            let before = ab.clone();
            unite_by_id(&mut ab, to(&b), |m| m.id.clone());
            prop_assert_eq!(ab, before);
        }
    }
}
