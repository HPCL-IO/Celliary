use crate::firewall::server_ip;
use celliary_core::{CellId, CombState, Role, ServerId, ServerInfo, ServerState};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControllerSeat {
    pub cell: CellId,
    pub server: ServerId,
    pub node: String,
    pub host: String,
}

pub fn controller_count(eligible_cells: usize) -> usize {
    match eligible_cells {
        0 => 0,
        1 | 2 => 1,
        3 | 4 => 3,
        _ => 5,
    }
}

pub fn controller_node(server: &ServerId) -> String {
    format!("ctrl-{server}")
}

fn score(parts: &[&str]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"celliary-ziti-controller");
    for p in parts {
        h.update([0u8]);
        h.update(p.as_bytes());
    }
    h.finalize().into()
}

fn eligible(server: &ServerInfo) -> bool {
    server.has(Role::Voter)
        && matches!(
            server.state,
            ServerState::Active | ServerState::Quarantined { .. }
        )
        && server_ip(server).is_ok()
}

pub fn controller_seats(state: &CombState) -> Vec<ControllerSeat> {
    let comb = state
        .comb
        .as_ref()
        .map(|c| c.id.to_string())
        .unwrap_or_default();
    let mut by_cell: BTreeMap<&CellId, Vec<&ServerInfo>> = BTreeMap::new();
    for server in state.servers.values().filter(|s| eligible(s)) {
        if state.cells.contains_key(&server.cell) {
            by_cell.entry(&server.cell).or_default().push(server);
        }
    }
    let mut cells: Vec<(&CellId, [u8; 32])> = by_cell
        .keys()
        .map(|c| (*c, score(&[&comb, c.as_str()])))
        .collect();
    cells.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    cells.truncate(controller_count(cells.len()));
    cells
        .into_iter()
        .filter_map(|(cell, _)| {
            let voters = &by_cell[cell];
            let entry: Vec<&&ServerInfo> = voters.iter().filter(|s| s.has(Role::Entry)).collect();
            let pool: Vec<&&ServerInfo> = if entry.is_empty() {
                voters.iter().collect()
            } else {
                entry
            };
            let chosen = pool.into_iter().max_by(|a, b| {
                score(&[&comb, cell.as_str(), a.id.as_str()])
                    .cmp(&score(&[&comb, cell.as_str(), b.id.as_str()]))
                    .then_with(|| b.id.cmp(&a.id))
            })?;
            Some(ControllerSeat {
                cell: cell.clone(),
                server: chosen.id.clone(),
                node: controller_node(&chosen.id),
                host: server_ip(chosen).ok()?.to_string(),
            })
        })
        .collect()
}

pub fn is_controller(state: &CombState, server: &ServerId) -> bool {
    controller_seats(state).iter().any(|s| &s.server == server)
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::ServerState;
    use celliary_core::fixture::Fixture;
    use std::collections::BTreeSet;

    fn comb(cells: usize) -> CombState {
        let mut f = Fixture::new("acme");
        for i in 0..cells {
            f.standard_cell(&format!("c{i:02}"), "eu", "City", 40.0, 0.0);
        }
        f.state()
    }

    fn seats(state: &CombState) -> BTreeSet<CellId> {
        controller_seats(state)
            .into_iter()
            .map(|s| s.cell)
            .collect()
    }

    #[test]
    fn counts_follow_the_number_of_cells() {
        for (cells, want) in [(0, 0), (1, 1), (2, 1), (3, 3), (4, 3), (5, 5), (9, 5)] {
            assert_eq!(controller_seats(&comb(cells)).len(), want, "{cells} cells");
        }
    }

    #[test]
    fn one_seat_per_cell_on_an_entry_voter() {
        let state = comb(7);
        let all = controller_seats(&state);
        let cells: BTreeSet<&CellId> = all.iter().map(|s| &s.cell).collect();
        assert_eq!(cells.len(), all.len());
        for seat in &all {
            let server = &state.servers[&seat.server];
            assert!(server.has(Role::Voter) && server.has(Role::Entry));
            assert_eq!(server.cell, seat.cell);
            assert_eq!(seat.node, format!("ctrl-{}", seat.server));
            assert_eq!(seat.host, server.address);
        }
        assert_eq!(controller_seats(&state), all);
    }

    #[test]
    fn a_new_cell_moves_at_most_one_seat() {
        let mut f = Fixture::new("acme");
        let mut before = BTreeSet::new();
        for i in 0..12 {
            f.standard_cell(&format!("c{i:02}"), "eu", "City", 40.0, 0.0);
            let now = seats(&f.state());
            if i >= 5 {
                assert!(
                    before.difference(&now).count() <= 1,
                    "{before:?} -> {now:?}"
                );
            }
            if i == 4 || i == 2 {
                assert!(before.is_subset(&now), "{before:?} -> {now:?}");
            }
            before = now;
        }
    }

    #[test]
    fn losing_a_cell_without_a_seat_changes_nothing_and_with_a_seat_one_seat() {
        let state = comb(8);
        let chosen = seats(&state);
        for cell in state.cells.keys() {
            let mut lost = state.clone();
            for s in lost.servers.values_mut().filter(|s| &s.cell == cell) {
                s.state = ServerState::Removed;
            }
            let now = seats(&lost);
            if chosen.contains(cell) {
                assert_eq!(chosen.difference(&now).count(), 1);
                assert!(!now.contains(cell));
            } else {
                assert_eq!(now, chosen);
            }
        }
    }

    #[test]
    fn a_dead_controller_moves_within_its_cell() {
        let state = comb(3);
        let first = controller_seats(&state);
        let mut dead = state.clone();
        let target = first[0].server.clone();
        dead.servers.get_mut(&target).unwrap().state = ServerState::Dead {
            since: celliary_core::hlc::Hlc::new(1, 0),
        };
        let next = controller_seats(&dead);
        assert_eq!(next.len(), 3);
        assert_eq!(next[0].cell, first[0].cell);
        assert_ne!(next[0].server, target);
        assert_eq!(next[1..], first[1..]);
    }

    #[test]
    fn randomized_churn_keeps_rendezvous_stability() {
        let mut f = Fixture::new("churn");
        for i in 0..20 {
            f.standard_cell(&format!("k{i:02}"), "eu", "City", 0.0, 0.0);
        }
        let full = f.state();
        let mut seed: u64 = 0x5eed;
        for _ in 0..200 {
            let mut state = full.clone();
            let mut gone = Vec::new();
            for cell in full.cells.keys() {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                if seed >> 61 == 0 {
                    gone.push(cell.clone());
                }
            }
            for s in state
                .servers
                .values_mut()
                .filter(|s| gone.contains(&s.cell))
            {
                s.state = ServerState::Removed;
            }
            let base = seats(&state);
            for cell in &gone {
                let mut back = state.clone();
                for s in back.servers.values_mut().filter(|s| &s.cell == cell) {
                    s.state = ServerState::Active;
                }
                let grown = seats(&back);
                if base.len() == grown.len() {
                    assert!(base.difference(&grown).count() <= 1);
                }
            }
        }
    }
}
