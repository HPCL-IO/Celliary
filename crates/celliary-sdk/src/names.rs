use crate::ids::{AppRef, UnitRef, journal_name, split_journal_name};
use celliary_core::{CellId, CombState};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub fn weight(name: &str, cell: &CellId) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"celliary-arbiter-v1\n");
    h.update(name.as_bytes());
    h.update(b"\n");
    h.update(cell.as_str().as_bytes());
    h.finalize().into()
}

pub fn arbiter_among<'a>(
    name: &str,
    cells: impl IntoIterator<Item = &'a CellId>,
) -> Option<CellId> {
    cells
        .into_iter()
        .max_by(|a, b| weight(name, a).cmp(&weight(name, b)).then_with(|| b.cmp(a)))
        .cloned()
}

pub fn arbiter(state: &CombState, name: &str) -> Option<CellId> {
    arbiter_among(name, state.cells.keys())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub kind: String,
    pub unit: String,
    pub cell: CellId,
}

pub fn holder_of(state: &CombState, journal: &str) -> Option<Holder> {
    let claim = state.names.get(journal)?;
    let unit = UnitRef::from_key(&claim.unit)?;
    Some(Holder {
        kind: unit.kind,
        unit: unit.unit,
        cell: claim.cell.clone(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    Grant,
    AlreadyYours,
    Taken { holder: Holder },
}

pub fn decide(state: &CombState, journal: &str, unit: &UnitRef) -> Decision {
    match holder_of(state, journal) {
        None => Decision::Grant,
        Some(h) if h.kind == unit.kind && h.unit == unit.unit => Decision::AlreadyYours,
        Some(holder) => Decision::Taken { holder },
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameView {
    pub space: String,
    pub name: String,
    pub holder: Holder,
    pub at_ms: u64,
    pub arbiter: Option<CellId>,
}

pub fn names_of<'a>(
    state: &'a CombState,
    app: Option<&'a AppRef>,
) -> impl Iterator<Item = (AppRef, NameView)> + 'a {
    state.names.iter().filter_map(move |(key, claim)| {
        let (a, space, name) = split_journal_name(key)?;
        if app.is_some_and(|want| want != &a) {
            return None;
        }
        let unit = UnitRef::from_key(&claim.unit)?;
        Some((
            a,
            NameView {
                space,
                name,
                holder: Holder {
                    kind: unit.kind,
                    unit: unit.unit,
                    cell: claim.cell.clone(),
                },
                at_ms: claim.at.wall_ms,
                arbiter: arbiter(state, key),
            },
        ))
    })
}

pub fn journal_of(app: &AppRef, space: &str, name: &str) -> String {
    journal_name(app, space, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn cells(n: usize) -> Vec<CellId> {
        (0..n)
            .map(|i| CellId::new(format!("cell-{i}")).unwrap())
            .collect()
    }

    #[test]
    fn the_arbiter_is_one_of_the_cells_and_stable() {
        let cs = cells(5);
        let a = arbiter_among("prod/chat/username/alice", &cs).unwrap();
        assert!(cs.contains(&a));
        let mut shuffled = cs.clone();
        shuffled.reverse();
        assert_eq!(
            arbiter_among("prod/chat/username/alice", &shuffled),
            Some(a)
        );
        assert_eq!(arbiter_among("x", &[]), None);
    }

    #[test]
    fn names_spread_over_cells() {
        let cs = cells(4);
        let mut counts = std::collections::BTreeMap::new();
        for i in 0..400 {
            *counts
                .entry(arbiter_among(&format!("name-{i}"), &cs).unwrap())
                .or_insert(0) += 1;
        }
        assert_eq!(counts.len(), 4);
        assert!(counts.values().all(|c| *c > 50), "{counts:?}");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]
        #[test]
        fn claims_made_on_both_sides_of_a_split_merge_to_the_later_claim(
            claims in proptest::collection::vec((0usize..3, 0usize..4, any::<bool>()), 1..12),
        ) {
            use celliary_core::action::Action;
            use celliary_core::fixture::Fixture;
            use celliary_core::Author;
            let mut f = Fixture::new("acme");
            let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
            let fra = f.standard_cell("frankfurt", "eu", "Frankfurt", 50.1, 8.7);
            let app = AppRef::parse("prod", "chat").unwrap();
            let mut last: std::collections::BTreeMap<String, (UnitRef, CellId)> = Default::default();
            let mut losers: Vec<(String, UnitRef)> = Vec::new();
            for (name, unit, west) in &claims {
                let journal = journal_of(&app, "user", &format!("n{name}"));
                let unit = UnitRef::new("account", format!("u{unit}")).unwrap();
                let (server, cell) = if *west { (&mad[0], "madrid") } else { (&fra[0], "frankfurt") };
                let cell = CellId::new(cell).unwrap();
                f.write(server, Author::Node(server.clone()), Action::NameClaim {
                    name: journal.clone(),
                    unit: unit.key(),
                    cell: cell.clone(),
                });
                if let Some((before, _)) = last.insert(journal.clone(), (unit.clone(), cell)) && before != unit {
                    losers.push((journal, before));
                }
            }
            let state = f.state();
            for (journal, (unit, cell)) in &last {
                let h = holder_of(&state, journal).unwrap();
                prop_assert_eq!((&h.unit, &h.cell), (&unit.unit, cell));
                prop_assert_eq!(decide(&state, journal, unit), Decision::AlreadyYours);
            }
            for (journal, loser) in &losers {
                let (winner, _) = &last[journal];
                if winner != loser {
                    let taken = matches!(decide(&state, journal, loser), Decision::Taken { ref holder } if holder.unit == winner.unit);
                    prop_assert!(taken);
                }
            }
        }

        #[test]
        fn adding_a_cell_moves_only_names_it_wins(name in "[a-z]{1,12}", n in 1usize..8) {
            let before = cells(n);
            let after = cells(n + 1);
            let a = arbiter_among(&name, &before).unwrap();
            let b = arbiter_among(&name, &after).unwrap();
            prop_assert!(b == a || b == after[n]);
        }
    }
}
