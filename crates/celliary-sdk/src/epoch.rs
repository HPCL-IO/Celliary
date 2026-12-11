use crate::ids::{AppRef, UnitRef, journal_unit_key, split_journal_kind};
use celliary_core::{CellId, CombState};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Home {
    pub cell: CellId,
    pub epoch: u64,
}

pub fn first_epoch(now_ms: u64) -> u64 {
    now_ms.max(1)
}

pub fn next_epoch(prev: u64, now_ms: u64) -> u64 {
    prev.saturating_add(1).max(now_ms)
}

pub fn home_of(state: &CombState, app: &AppRef, unit: &UnitRef) -> Option<Home> {
    state.units.get(&journal_unit_key(app, unit)).map(|u| Home {
        cell: u.cell.clone(),
        epoch: u.epoch,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitView {
    pub kind: String,
    pub unit: String,
    pub home: CellId,
    pub epoch: u64,
}

pub fn units_of<'a>(
    state: &'a CombState,
    app: Option<&'a AppRef>,
) -> impl Iterator<Item = (AppRef, UnitView)> + 'a {
    state.units.values().filter_map(move |u| {
        let (a, kind) = split_journal_kind(&u.kind)?;
        if app.is_some_and(|want| want != &a) {
            return None;
        }
        Some((
            a,
            UnitView {
                kind,
                unit: u.unit.clone(),
                home: u.cell.clone(),
                epoch: u.epoch,
            },
        ))
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "place", rename_all = "snake_case")]
pub enum Place {
    Here { epoch: u64 },
    Fenced { epoch: u64, relocation: String },
    Elsewhere { home: Home },
    Unknown,
}

pub fn place(home: Option<&Home>, mine: &CellId, fence: Option<(u64, &str)>) -> Place {
    match home {
        None => Place::Unknown,
        Some(h) if &h.cell != mine => Place::Elsewhere { home: h.clone() },
        Some(h) => match fence {
            Some((epoch, relocation)) if epoch == h.epoch => Place::Fenced {
                epoch: h.epoch,
                relocation: relocation.to_string(),
            },
            _ => Place::Here { epoch: h.epoch },
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Guard {
    Ok { epoch: u64 },
    Moved { home: Home },
    Fenced { epoch: u64, relocation: String },
    Behind { known: u64 },
    Unknown,
}

pub fn guard(home: Option<&Home>, mine: &CellId, asked: u64, fence: Option<(u64, &str)>) -> Guard {
    let Some(h) = home else {
        return Guard::Unknown;
    };
    if asked > h.epoch {
        return Guard::Behind { known: h.epoch };
    }
    if asked < h.epoch || &h.cell != mine {
        return Guard::Moved { home: h.clone() };
    }
    match fence {
        Some((epoch, relocation)) if epoch == h.epoch => Guard::Fenced {
            epoch,
            relocation: relocation.to_string(),
        },
        _ => Guard::Ok { epoch: h.epoch },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn cell(s: &str) -> CellId {
        CellId::new(s).unwrap()
    }

    #[test]
    fn epochs_grow_with_time_and_never_repeat() {
        assert_eq!(first_epoch(0), 1);
        assert_eq!(next_epoch(5, 3), 6);
        assert_eq!(next_epoch(5, 1_000), 1_000);
        assert_eq!(next_epoch(u64::MAX, 0), u64::MAX);
    }

    #[test]
    fn guard_answers_every_case() {
        let mad = cell("madrid");
        let fra = cell("frankfurt");
        let h = Home {
            cell: mad.clone(),
            epoch: 10,
        };
        assert_eq!(guard(None, &mad, 1, None), Guard::Unknown);
        assert_eq!(guard(Some(&h), &mad, 10, None), Guard::Ok { epoch: 10 });
        assert_eq!(
            guard(Some(&h), &mad, 9, None),
            Guard::Moved { home: h.clone() }
        );
        assert_eq!(guard(Some(&h), &mad, 11, None), Guard::Behind { known: 10 });
        assert_eq!(
            guard(Some(&h), &fra, 10, None),
            Guard::Moved { home: h.clone() }
        );
        assert_eq!(
            guard(Some(&h), &mad, 10, Some((10, "r1"))),
            Guard::Fenced {
                epoch: 10,
                relocation: "r1".into()
            }
        );
        assert_eq!(
            guard(Some(&h), &mad, 10, Some((9, "old"))),
            Guard::Ok { epoch: 10 }
        );
        assert_eq!(
            place(Some(&h), &fra, None),
            Place::Elsewhere { home: h.clone() }
        );
        assert_eq!(place(Some(&h), &mad, None), Place::Here { epoch: 10 });
        assert_eq!(place(None, &mad, None), Place::Unknown);
    }

    proptest! {
        #[test]
        fn only_the_current_epoch_at_home_passes(home_epoch in 1u64..1_000, asked in 0u64..1_100, here in any::<bool>(), fenced in any::<bool>()) {
            let mad = cell("madrid");
            let fra = cell("frankfurt");
            let h = Home { cell: if here { mad.clone() } else { fra }, epoch: home_epoch };
            let fence = fenced.then_some((home_epoch, "r"));
            let g = guard(Some(&h), &mad, asked, fence);
            let ok = matches!(g, Guard::Ok { .. });
            prop_assert_eq!(ok, here && !fenced && asked == home_epoch);
            if asked < home_epoch {
                let moved = matches!(g, Guard::Moved { .. });
                prop_assert!(moved);
            }
        }

        #[test]
        fn the_next_epoch_beats_the_previous_one(prev in 0u64..u64::MAX, now in any::<u64>()) {
            prop_assert!(next_epoch(prev, now) > prev);
            prop_assert!(next_epoch(prev, now) >= now);
        }
    }
}
