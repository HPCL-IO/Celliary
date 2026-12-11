use celliary_core::action::Action;
use celliary_core::crypto::{KeyPair, verify_b64};
use celliary_core::{CellId, CombState, Entry, GeoPoint, Role, ServerId, ServerState, SiteId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

pub const SECTION_PERIOD_MS: u64 = 3_600_000;
pub const SECTION_VALID_MS: u64 = 7 * 24 * 3_600_000;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct VoterKey {
    pub server: ServerId,
    pub public_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EntryServer {
    pub server: ServerId,
    pub cell: CellId,
    pub site: SiteId,
    pub address: String,
    pub public_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub cell: CellId,
    pub issued_ms: u64,
    pub expires_ms: u64,
    pub voters: Vec<VoterKey>,
    pub entries: Vec<EntryServer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoterSig {
    pub server: ServerId,
    pub signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedSection {
    pub section: Section,
    pub signatures: Vec<VoterSig>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellCard {
    pub cell: CellId,
    pub name: String,
    pub zone: String,
    pub city: String,
    pub geo: GeoPoint,
    pub guardians: Vec<CellId>,
    pub proof: Option<Entry>,
    pub section: Option<SignedSection>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellMap {
    pub comb: String,
    pub root_public: String,
    pub issued_ms: u64,
    pub cells: Vec<CellCard>,
}

pub fn section_message(s: &Section) -> Vec<u8> {
    let mut out = b"celliary-cell-section-v1\n".to_vec();
    out.extend(serde_json::to_vec(s).expect("sections serialize"));
    out
}

pub fn section_of(state: &CombState, cell: &CellId, now_ms: u64) -> Section {
    let issued_ms = now_ms - now_ms % SECTION_PERIOD_MS;
    let live = |s: &&celliary_core::ServerInfo| s.state == ServerState::Active;
    let mut voters: Vec<VoterKey> = state
        .cell_servers(cell)
        .filter(live)
        .filter(|s| s.has(Role::Voter))
        .map(|s| VoterKey {
            server: s.id.clone(),
            public_key: s.public_key.clone(),
        })
        .collect();
    voters.sort();
    let mut entries: Vec<EntryServer> = state
        .cell_servers(cell)
        .filter(live)
        .filter(|s| s.has(Role::Entry))
        .map(|s| EntryServer {
            server: s.id.clone(),
            cell: s.cell.clone(),
            site: s.site.clone(),
            address: s.address.clone(),
            public_key: s.public_key.clone(),
        })
        .collect();
    entries.sort();
    Section {
        cell: cell.clone(),
        issued_ms,
        expires_ms: issued_ms + SECTION_VALID_MS,
        voters,
        entries,
    }
}

pub fn sign_section(key: &KeyPair, server: &ServerId, s: &Section) -> VoterSig {
    VoterSig {
        server: server.clone(),
        signature: key.sign_b64(&section_message(s)),
    }
}

pub fn quorum(voters: usize) -> usize {
    voters.clamp(1, 2)
}

pub fn valid_signers(s: &SignedSection) -> BTreeSet<ServerId> {
    let msg = section_message(&s.section);
    s.signatures
        .iter()
        .filter(|sig| {
            s.section.voters.iter().any(|v| {
                v.server == sig.server && verify_b64(&v.public_key, &msg, &sig.signature).is_ok()
            })
        })
        .map(|sig| sig.server.clone())
        .collect()
}

pub fn merge_signatures(into: &mut SignedSection, from: &SignedSection) {
    if into.section != from.section {
        return;
    }
    for sig in &from.signatures {
        if !into.signatures.iter().any(|s| s.server == sig.server) {
            into.signatures.push(sig.clone());
        }
    }
    into.signatures.sort_by(|a, b| a.server.cmp(&b.server));
}

pub fn card_of(state: &CombState, cell: &CellId) -> Option<CellCard> {
    let c = state.cells.get(cell)?;
    Some(CellCard {
        cell: c.id.clone(),
        name: c.name.clone(),
        zone: c.zone.to_string(),
        city: c.city.clone(),
        geo: c.geo,
        guardians: c.guardians.iter().map(|g| g.cell.clone()).collect(),
        proof: None,
        section: None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MapError {
    #[error("the map is for root {0}, not the comb this client trusts")]
    WrongRoot(String),
    #[error("cell {0} has no root proof")]
    NoProof(CellId),
    #[error("cell {0}: the root proof does not verify")]
    BadProof(CellId),
    #[error("cell {0}: the root proof creates another cell")]
    ProofMismatch(CellId),
}

pub fn check_proof(root_public: &str, cell: &CellId, proof: &Entry) -> Result<(), MapError> {
    let Action::CellCreate { cell: named, .. } = &proof.action else {
        return Err(MapError::ProofMismatch(cell.clone()));
    };
    if named != cell {
        return Err(MapError::ProofMismatch(cell.clone()));
    }
    let ok = if proof.is_genesis() {
        proof.verify(root_public).is_ok()
    } else {
        let msg = proof.root_message();
        proof
            .root_sigs
            .iter()
            .any(|s| verify_b64(root_public, &msg, s).is_ok())
    };
    if ok {
        Ok(())
    } else {
        Err(MapError::BadProof(cell.clone()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pins {
    pub voters: BTreeMap<CellId, BTreeSet<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrustedCell {
    pub cell: CellId,
    pub name: String,
    pub zone: String,
    pub city: String,
    pub geo: GeoPoint,
    pub guardians: Vec<CellId>,
    pub entries: Vec<EntryServer>,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrustedMap {
    pub comb: String,
    pub cells: Vec<TrustedCell>,
}

impl TrustedMap {
    pub fn entries(&self) -> impl Iterator<Item = &EntryServer> {
        self.cells.iter().flat_map(|c| c.entries.iter())
    }

    pub fn cell(&self, cell: &CellId) -> Option<&TrustedCell> {
        self.cells.iter().find(|c| &c.cell == cell)
    }
}

pub fn verify(
    map: &CellMap,
    root_public: &str,
    pins: &mut Pins,
    now_ms: u64,
) -> Result<TrustedMap, MapError> {
    if map.root_public != root_public {
        return Err(MapError::WrongRoot(map.root_public.clone()));
    }
    let mut cells = Vec::new();
    for card in &map.cells {
        let proof = card
            .proof
            .as_ref()
            .ok_or_else(|| MapError::NoProof(card.cell.clone()))?;
        check_proof(root_public, &card.cell, proof)?;
        let Action::CellCreate {
            name,
            zone,
            city,
            geo,
            guardians,
            ..
        } = &proof.action
        else {
            return Err(MapError::ProofMismatch(card.cell.clone()));
        };
        let mut trusted = TrustedCell {
            cell: card.cell.clone(),
            name: name.clone(),
            zone: zone.to_string(),
            city: city.clone(),
            geo: *geo,
            guardians: guardians.iter().map(|g| g.cell.clone()).collect(),
            entries: Vec::new(),
            problem: None,
        };
        match &card.section {
            None => trusted.problem = Some("no signed entry list".into()),
            Some(s) => match check_section(s, &card.cell, pins, now_ms) {
                Ok(()) => {
                    trusted.entries = s.section.entries.clone();
                    pins.voters.insert(
                        card.cell.clone(),
                        s.section
                            .voters
                            .iter()
                            .map(|v| v.public_key.clone())
                            .collect(),
                    );
                }
                Err(p) => trusted.problem = Some(p),
            },
        }
        cells.push(trusted);
    }
    Ok(TrustedMap {
        comb: map.comb.clone(),
        cells,
    })
}

fn check_section(s: &SignedSection, cell: &CellId, pins: &Pins, now_ms: u64) -> Result<(), String> {
    if &s.section.cell != cell {
        return Err("the entry list names another cell".into());
    }
    if s.section.expires_ms <= now_ms {
        return Err("the entry list has expired".into());
    }
    let signers = valid_signers(s);
    let need = quorum(s.section.voters.len());
    if signers.len() < need {
        return Err(format!(
            "the entry list has {} valid voter signatures, needs {need}",
            signers.len()
        ));
    }
    if let Some(pinned) = pins.voters.get(cell)
        && !pinned.is_empty()
    {
        let continuity = s
            .section
            .voters
            .iter()
            .filter(|v| signers.contains(&v.server))
            .any(|v| pinned.contains(&v.public_key));
        if !continuity {
            return Err("no signature by a voter this client already trusts".into());
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub struct EntryChooser {
    rtt: BTreeMap<String, f64>,
    failures: BTreeMap<String, (u32, u64)>,
    pub alpha: f64,
    pub cooldown_ms: u64,
}

impl EntryChooser {
    pub fn new() -> Self {
        Self {
            rtt: BTreeMap::new(),
            failures: BTreeMap::new(),
            alpha: 0.3,
            cooldown_ms: 30_000,
        }
    }

    pub fn observe(&mut self, address: &str, rtt: Duration) {
        let ms = rtt.as_secs_f64() * 1_000.0;
        let a = if self.alpha <= 0.0 { 0.3 } else { self.alpha };
        let v = self
            .rtt
            .get(address)
            .map(|old| old * (1.0 - a) + ms * a)
            .unwrap_or(ms);
        self.rtt.insert(address.to_string(), v);
        self.failures.remove(address);
    }

    pub fn fail(&mut self, address: &str, now_ms: u64) {
        let e = self.failures.entry(address.to_string()).or_insert((0, 0));
        e.0 += 1;
        e.1 = now_ms;
    }

    pub fn rtt_ms(&self, address: &str) -> Option<f64> {
        self.rtt.get(address).copied()
    }

    pub fn rank<'a>(
        &self,
        entries: impl IntoIterator<Item = &'a EntryServer>,
        now_ms: u64,
    ) -> Vec<&'a EntryServer> {
        let mut list: Vec<&EntryServer> = entries.into_iter().collect();
        let cooldown = if self.cooldown_ms == 0 {
            30_000
        } else {
            self.cooldown_ms
        };
        let key = |e: &EntryServer| {
            let ejected = self.failures.get(&e.address).is_some_and(|(n, at)| {
                *n > 0 && now_ms.saturating_sub(*at) < cooldown * u64::from((*n).min(10))
            });
            let rtt = self.rtt.get(&e.address).copied().unwrap_or(f64::INFINITY);
            (ejected, rtt)
        };
        list.sort_by(|a, b| {
            let (ea, ra) = key(a);
            let (eb, rb) = key(b);
            ea.cmp(&eb)
                .then(ra.total_cmp(&rb))
                .then_with(|| a.server.cmp(&b.server))
        });
        list
    }

    pub fn choose<'a>(&self, map: &'a TrustedMap, now_ms: u64) -> Option<&'a EntryServer> {
        self.rank(map.entries(), now_ms).into_iter().next()
    }

    pub async fn measure<F, Fut>(&mut self, map: &TrustedMap, now_ms: u64, mut probe: F)
    where
        F: FnMut(EntryServer) -> Fut,
        Fut: std::future::Future<Output = Option<Duration>>,
    {
        let list: Vec<EntryServer> = map.entries().cloned().collect();
        let results = futures::future::join_all(list.iter().cloned().map(&mut probe)).await;
        for (e, r) in list.iter().zip(results) {
            match r {
                Some(d) => self.observe(&e.address, d),
                None => self.fail(&e.address, now_ms),
            }
        }
    }
}

pub async fn probe_tcp(address: &str, port: u16, timeout: Duration) -> Option<Duration> {
    let target = if address.contains(':')
        && !address.starts_with('[')
        && address.parse::<std::net::SocketAddr>().is_ok()
    {
        address.to_string()
    } else if address.contains(':') && address.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{address}]:{port}")
    } else if address
        .rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
    {
        address.to_string()
    } else {
        format!("{address}:{port}")
    };
    let start = tokio::time::Instant::now();
    match tokio::time::timeout(timeout, tokio::net::TcpStream::connect(target)).await {
        Ok(Ok(_)) => Some(start.elapsed()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;

    fn comb() -> (Fixture, Vec<ServerId>) {
        let mut f = Fixture::new("acme");
        let mut ids = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        ids.extend(f.standard_cell("frankfurt", "eu", "Frankfurt", 50.1, 8.7));
        (f, ids)
    }

    fn signed(
        f: &Fixture,
        state: &CombState,
        cell: &str,
        signers: &[&str],
        now: u64,
    ) -> SignedSection {
        let cell = CellId::new(cell).unwrap();
        let section = section_of(state, &cell, now);
        let signatures = signers
            .iter()
            .map(|s| {
                let id = ServerId::new(*s).unwrap();
                sign_section(&f.keys[&id], &id, &section)
            })
            .collect();
        SignedSection {
            section,
            signatures,
        }
    }

    fn map(f: &Fixture, state: &CombState, now: u64, signers: &[(&str, &[&str])]) -> CellMap {
        let proofs: BTreeMap<CellId, Entry> = f
            .entries
            .iter()
            .filter_map(|e| match &e.action {
                Action::CellCreate { cell, .. } => Some((cell.clone(), e.clone())),
                _ => None,
            })
            .collect();
        CellMap {
            comb: "acme".into(),
            root_public: f.root.public_b64(),
            issued_ms: now,
            cells: state
                .cells
                .keys()
                .map(|c| {
                    let mut card = card_of(state, c).unwrap();
                    card.proof = proofs.get(c).cloned();
                    card.section = signers
                        .iter()
                        .find(|(cell, _)| *cell == c.as_str())
                        .map(|(cell, s)| signed(f, state, cell, s, now));
                    card
                })
                .collect(),
        }
    }

    #[test]
    fn a_map_signed_by_the_root_and_the_voters_verifies() {
        let (f, _) = comb();
        let state = f.state();
        let now = 10 * SECTION_PERIOD_MS + 5;
        let m = map(
            &f,
            &state,
            now,
            &[
                ("madrid", &["madrid-a-1", "madrid-b-1"]),
                (
                    "frankfurt",
                    &["frankfurt-c-1", "frankfurt-a-1", "frankfurt-a-2"],
                ),
            ],
        );
        let mut pins = Pins::default();
        let t = verify(&m, &f.root.public_b64(), &mut pins, now).unwrap();
        assert_eq!(t.cells.len(), 2);
        assert!(t.cells.iter().all(|c| c.problem.is_none()));
        assert_eq!(
            t.cell(&CellId::new("madrid").unwrap())
                .unwrap()
                .entries
                .len(),
            3
        );
        assert_eq!(pins.voters.len(), 2);
        let other = KeyPair::generate();
        assert!(matches!(
            verify(&m, &other.public_b64(), &mut Pins::default(), now),
            Err(MapError::WrongRoot(_))
        ));
    }

    #[test]
    fn weak_or_foreign_entry_lists_are_not_used() {
        let (f, _) = comb();
        let state = f.state();
        let now = 3 * SECTION_PERIOD_MS;
        let m = map(&f, &state, now, &[("madrid", &["madrid-a-1"])]);
        let t = verify(&m, &f.root.public_b64(), &mut Pins::default(), now).unwrap();
        let mad = t.cell(&CellId::new("madrid").unwrap()).unwrap();
        assert!(mad.entries.is_empty());
        assert!(mad.problem.as_deref().unwrap().contains("needs 2"));
        let m = map(
            &f,
            &state,
            now,
            &[("madrid", &["madrid-a-1", "madrid-b-1"])],
        );
        let late = now + SECTION_VALID_MS + 1;
        let t = verify(&m, &f.root.public_b64(), &mut Pins::default(), late).unwrap();
        let mad = t.cell(&CellId::new("madrid").unwrap()).unwrap();
        assert!(mad.entries.is_empty());
        assert!(mad.problem.as_deref().unwrap().contains("expired"));
        let mut pins = Pins::default();
        pins.voters.insert(
            CellId::new("madrid").unwrap(),
            [KeyPair::generate().public_b64()].into(),
        );
        let t = verify(&m, &f.root.public_b64(), &mut pins, now).unwrap();
        let mad = t.cell(&CellId::new("madrid").unwrap()).unwrap();
        assert!(mad.problem.as_deref().unwrap().contains("already trusts"));
    }

    #[test]
    fn a_tampered_proof_or_section_is_refused() {
        let (f, _) = comb();
        let state = f.state();
        let now = SECTION_PERIOD_MS;
        let mut m = map(
            &f,
            &state,
            now,
            &[("madrid", &["madrid-a-1", "madrid-b-1"])],
        );
        let mut bad = m.clone();
        if let Some(Entry {
            action: Action::CellCreate { city, .. },
            ..
        }) = bad.cells[0].proof.as_mut()
        {
            *city = "Elsewhere".into();
        }
        assert!(matches!(
            verify(&bad, &f.root.public_b64(), &mut Pins::default(), now),
            Err(MapError::BadProof(_))
        ));
        let i = m
            .cells
            .iter()
            .position(|c| c.cell.as_str() == "madrid")
            .unwrap();
        if let Some(s) = m.cells[i].section.as_mut() {
            s.section.entries[0].address = "203.0.113.66".into();
        }
        let t = verify(&m, &f.root.public_b64(), &mut Pins::default(), now).unwrap();
        assert!(t.cells[i].entries.is_empty());
        m.cells[i].proof = None;
        assert!(matches!(
            verify(&m, &f.root.public_b64(), &mut Pins::default(), now),
            Err(MapError::NoProof(_))
        ));
    }

    #[test]
    fn signatures_from_several_voters_merge() {
        let (f, _) = comb();
        let state = f.state();
        let mut a = signed(&f, &state, "madrid", &["madrid-a-1"], 7);
        let b = signed(&f, &state, "madrid", &["madrid-b-1"], 7);
        merge_signatures(&mut a, &b);
        merge_signatures(&mut a, &b);
        assert_eq!(valid_signers(&a).len(), 2);
    }

    #[test]
    fn the_chooser_prefers_the_fastest_live_entry() {
        let e = |s: &str, a: &str| EntryServer {
            server: ServerId::new(s).unwrap(),
            cell: CellId::new("madrid").unwrap(),
            site: SiteId::new("madrid-a").unwrap(),
            address: a.into(),
            public_key: String::new(),
        };
        let list = [e("a", "10.0.0.1"), e("b", "10.0.0.2"), e("c", "10.0.0.3")];
        let mut ch = EntryChooser::new();
        ch.observe("10.0.0.1", Duration::from_millis(80));
        ch.observe("10.0.0.2", Duration::from_millis(20));
        let ranked: Vec<&str> = ch
            .rank(&list, 0)
            .iter()
            .map(|e| e.server.as_str())
            .collect();
        assert_eq!(ranked, vec!["b", "a", "c"]);
        ch.fail("10.0.0.2", 1_000);
        let ranked: Vec<&str> = ch
            .rank(&list, 2_000)
            .iter()
            .map(|e| e.server.as_str())
            .collect();
        assert_eq!(ranked, vec!["a", "c", "b"]);
        let ranked: Vec<&str> = ch
            .rank(&list, 100_000)
            .iter()
            .map(|e| e.server.as_str())
            .collect();
        assert_eq!(ranked[0], "b");
        ch.observe("10.0.0.1", Duration::from_millis(10));
        ch.observe("10.0.0.1", Duration::from_millis(10));
        assert!(ch.rtt_ms("10.0.0.1").unwrap() < 80.0);
    }

    #[tokio::test]
    async fn tcp_probes_measure_a_listener_and_miss_a_closed_port() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(
            probe_tcp("127.0.0.1", port, Duration::from_secs(2))
                .await
                .is_some()
        );
        drop(l);
        assert!(
            probe_tcp(&format!("127.0.0.1:{port}"), 1, Duration::from_millis(500))
                .await
                .is_none()
        );
    }
}
