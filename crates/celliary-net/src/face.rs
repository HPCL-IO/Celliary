use celliary_core::CellId;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FaceConfig {
    pub max_faces: usize,
    pub ewma_alpha: f64,
    pub window_ms: u64,
    pub window_samples: usize,
    pub closer_by: f64,
    pub sustain_ms: u64,
    pub recompute_ms: u64,
    pub silence_ms: u64,
}

impl Default for FaceConfig {
    fn default() -> Self {
        Self {
            max_faces: 3,
            ewma_alpha: 0.2,
            window_ms: 300_000,
            window_samples: 512,
            closer_by: 0.2,
            sustain_ms: 300_000,
            recompute_ms: 60_000,
            silence_ms: 180_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Face {
    pub cell: CellId,
    pub rtt_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairLatency {
    pub a: CellId,
    pub b: CellId,
    pub ewma_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub samples: u64,
    pub last_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LatencyMatrix {
    pub cells: Vec<CellId>,
    pub ewma_ms: Vec<Vec<Option<f64>>>,
}

impl LatencyMatrix {
    pub fn get(&self, a: &CellId, b: &CellId) -> Option<f64> {
        let i = self.cells.binary_search(a).ok()?;
        let j = self.cells.binary_search(b).ok()?;
        self.ewma_ms[i][j]
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum FaceChange {
    Added { cell: CellId, face: CellId },
    Dropped { cell: CellId, face: CellId },
}

impl FaceChange {
    pub fn cell(&self) -> &CellId {
        match self {
            FaceChange::Added { cell, .. } | FaceChange::Dropped { cell, .. } => cell,
        }
    }

    pub fn face(&self) -> &CellId {
        match self {
            FaceChange::Added { face, .. } | FaceChange::Dropped { face, .. } => face,
        }
    }
}

#[derive(Clone, Debug)]
struct Pair {
    ewma: f64,
    samples: u64,
    last_ms: u64,
    window: VecDeque<(u64, f64)>,
}

impl Pair {
    fn summary(&self, (a, b): &(CellId, CellId)) -> PairLatency {
        let mut sorted: Vec<f64> = self.window.iter().map(|&(_, rtt)| rtt).collect();
        sorted.sort_by(f64::total_cmp);
        let pick = |q: f64| percentile(&sorted, q).unwrap_or(self.ewma);
        PairLatency {
            a: a.clone(),
            b: b.clone(),
            ewma_ms: self.ewma,
            p50_ms: pick(0.5),
            p95_ms: pick(0.95),
            samples: self.samples,
            last_ms: self.last_ms,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Streak {
    since: u64,
    last: u64,
}

#[derive(Clone, Debug, Default)]
pub struct FaceTracker {
    config: FaceConfig,
    pairs: BTreeMap<(CellId, CellId), Pair>,
    faces: BTreeMap<CellId, Vec<Face>>,
    streaks: BTreeMap<CellId, BTreeMap<CellId, Streak>>,
}

impl FaceTracker {
    pub fn new(config: FaceConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    pub fn config(&self) -> &FaceConfig {
        &self.config
    }

    pub fn observe(&mut self, from: &CellId, to: &CellId, rtt_ms: f64, at_ms: u64) {
        if from == to || !rtt_ms.is_finite() || rtt_ms < 0.0 {
            return;
        }
        let config = &self.config;
        let pair = self.pairs.entry(key(from, to)).or_insert_with(|| Pair {
            ewma: rtt_ms,
            samples: 0,
            last_ms: at_ms,
            window: VecDeque::new(),
        });
        pair.ewma += config.ewma_alpha * (rtt_ms - pair.ewma);
        pair.samples += 1;
        pair.last_ms = pair.last_ms.max(at_ms);
        pair.window.push_back((at_ms, rtt_ms));
        let horizon = pair.last_ms.saturating_sub(config.window_ms);
        pair.window.retain(|&(at, _)| at >= horizon);
        let excess = pair
            .window
            .len()
            .saturating_sub(config.window_samples.max(1));
        pair.window.drain(..excess);
    }

    pub fn recompute(&mut self, at_ms: u64) -> Vec<FaceChange> {
        let silence = self.config.silence_ms;
        self.pairs
            .retain(|_, p| at_ms.saturating_sub(p.last_ms) <= silence);
        let mut near: BTreeMap<CellId, Vec<Face>> = BTreeMap::new();
        for ((a, b), p) in &self.pairs {
            near.entry(a.clone()).or_default().push(Face {
                cell: b.clone(),
                rtt_ms: p.ewma,
            });
            near.entry(b.clone()).or_default().push(Face {
                cell: a.clone(),
                rtt_ms: p.ewma,
            });
        }
        let cells: BTreeSet<CellId> = near.keys().chain(self.faces.keys()).cloned().collect();
        let mut changes = Vec::new();
        for cell in cells {
            let mut candidates = near.remove(&cell).unwrap_or_default();
            candidates.sort_by(rank);
            let current = self.faces.remove(&cell).unwrap_or_default();
            let old = self.streaks.remove(&cell).unwrap_or_default();
            let (faces, streaks) = select(
                &self.config,
                &cell,
                current,
                candidates,
                &old,
                at_ms,
                &mut changes,
            );
            if !faces.is_empty() {
                self.faces.insert(cell.clone(), faces);
            }
            if !streaks.is_empty() {
                self.streaks.insert(cell, streaks);
            }
        }
        changes
    }

    pub fn faces(&self, cell: &CellId) -> Vec<Face> {
        self.faces.get(cell).cloned().unwrap_or_default()
    }

    pub fn links(&self) -> BTreeSet<(CellId, CellId)> {
        self.faces
            .iter()
            .flat_map(|(cell, faces)| faces.iter().map(move |f| key(cell, &f.cell)))
            .collect()
    }

    pub fn pair(&self, a: &CellId, b: &CellId) -> Option<PairLatency> {
        let (k, pair) = self.pairs.get_key_value(&key(a, b))?;
        Some(pair.summary(k))
    }

    pub fn pairs(&self) -> Vec<PairLatency> {
        self.pairs.iter().map(|(k, p)| p.summary(k)).collect()
    }

    pub fn matrix(&self) -> LatencyMatrix {
        let cells: Vec<CellId> = self
            .pairs
            .keys()
            .flat_map(|(a, b)| [a, b])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .cloned()
            .collect();
        let index: BTreeMap<&CellId, usize> =
            cells.iter().enumerate().map(|(i, c)| (c, i)).collect();
        let mut ewma_ms = vec![vec![None; cells.len()]; cells.len()];
        for ((a, b), p) in &self.pairs {
            let (i, j) = (index[a], index[b]);
            ewma_ms[i][j] = Some(p.ewma);
            ewma_ms[j][i] = Some(p.ewma);
        }
        LatencyMatrix { cells, ewma_ms }
    }
}

fn select(
    config: &FaceConfig,
    cell: &CellId,
    current: Vec<Face>,
    candidates: Vec<Face>,
    old: &BTreeMap<CellId, Streak>,
    at_ms: u64,
    changes: &mut Vec<FaceChange>,
) -> (Vec<Face>, BTreeMap<CellId, Streak>) {
    let added = |face: &CellId| FaceChange::Added {
        cell: cell.clone(),
        face: face.clone(),
    };
    let dropped = |face: &CellId| FaceChange::Dropped {
        cell: cell.clone(),
        face: face.clone(),
    };
    let mut faces = Vec::new();
    for face in current {
        match candidates.iter().find(|c| c.cell == face.cell) {
            Some(fresh) => faces.push(fresh.clone()),
            None => changes.push(dropped(&face.cell)),
        }
    }
    faces.sort_by(rank);
    for face in faces.split_off(config.max_faces.min(faces.len())) {
        changes.push(dropped(&face.cell));
    }
    let gap = config.recompute_ms + config.recompute_ms / 2;
    let mut streaks = BTreeMap::new();
    for candidate in candidates {
        if faces.iter().any(|f| f.cell == candidate.cell) {
            continue;
        }
        if faces.len() < config.max_faces {
            changes.push(added(&candidate.cell));
            faces.push(candidate);
            faces.sort_by(rank);
            continue;
        }
        let Some(worst) = faces.last() else { continue };
        if candidate.rtt_ms > worst.rtt_ms * (1.0 - config.closer_by) {
            continue;
        }
        let since = match old.get(&candidate.cell) {
            Some(s) if s.last <= at_ms && at_ms - s.last <= gap => s.since,
            _ => at_ms,
        };
        if at_ms - since >= config.sustain_ms {
            if let Some(out) = faces.pop() {
                changes.push(dropped(&out.cell));
            }
            changes.push(added(&candidate.cell));
            faces.push(candidate);
            faces.sort_by(rank);
        } else {
            streaks.insert(candidate.cell, Streak { since, last: at_ms });
        }
    }
    (faces, streaks)
}

fn rank(a: &Face, b: &Face) -> Ordering {
    a.rtt_ms
        .total_cmp(&b.rtt_ms)
        .then_with(|| a.cell.cmp(&b.cell))
}

fn key(a: &CellId, b: &CellId) -> (CellId, CellId) {
    if a <= b {
        (a.clone(), b.clone())
    } else {
        (b.clone(), a.clone())
    }
}

fn percentile(sorted: &[f64], q: f64) -> Option<f64> {
    let rank = ((q * sorted.len() as f64).ceil() as usize).max(1);
    sorted
        .get(rank.min(sorted.len()).saturating_sub(1))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: u64 = 60_000;
    const BASE: [(&str, f64); 3] = [("b", 10.0), ("c", 20.0), ("d", 30.0)];

    fn c(s: &str) -> CellId {
        CellId::new(s).unwrap()
    }

    fn feed(t: &mut FaceTracker, from: &str, rtts: &[(&str, f64)], at: u64) {
        for (to, rtt) in rtts {
            t.observe(&c(from), &c(to), *rtt, at);
        }
    }

    fn names(t: &FaceTracker, cell: &str) -> Vec<String> {
        t.faces(&c(cell))
            .into_iter()
            .map(|f| f.cell.to_string())
            .collect()
    }

    fn settled(extra: &[(&str, f64)]) -> FaceTracker {
        let mut t = FaceTracker::new(FaceConfig {
            ewma_alpha: 1.0,
            ..FaceConfig::default()
        });
        feed(&mut t, "a", &BASE, 0);
        feed(&mut t, "a", extra, 0);
        t.recompute(0);
        t
    }

    fn minute(t: &mut FaceTracker, minute: u64, rtts: &[(&str, f64)]) -> Vec<FaceChange> {
        let at = minute * MIN;
        feed(t, "a", rtts, at);
        t.recompute(at)
            .into_iter()
            .filter(|ch| ch.cell().as_str() == "a")
            .collect()
    }

    fn with_e(e: f64) -> [(&'static str, f64); 4] {
        [BASE[0], BASE[1], BASE[2], ("e", e)]
    }

    #[test]
    fn smooths_and_measures_percentiles() {
        let mut t = FaceTracker::default();
        for i in 0..100u64 {
            t.observe(&c("mad"), &c("lis"), (i + 1) as f64, i * 1000);
        }
        let p = t.pair(&c("lis"), &c("mad")).unwrap();
        assert_eq!((p.a.as_str(), p.b.as_str()), ("lis", "mad"));
        assert_eq!(p.samples, 100);
        assert_eq!(p.p50_ms, 50.0);
        assert_eq!(p.p95_ms, 95.0);
        assert!(p.ewma_ms > 90.0 && p.ewma_ms < 100.0, "{}", p.ewma_ms);
        t.observe(&c("mad"), &c("mad"), 1.0, 0);
        t.observe(&c("mad"), &c("par"), f64::NAN, 0);
        t.observe(&c("mad"), &c("par"), -1.0, 0);
        assert_eq!(t.pairs().len(), 1);
    }

    #[test]
    fn window_forgets_old_samples() {
        let mut t = FaceTracker::default();
        t.observe(&c("a"), &c("b"), 1000.0, 0);
        t.observe(&c("a"), &c("b"), 10.0, 400_000);
        let p = t.pair(&c("a"), &c("b")).unwrap();
        assert_eq!((p.p50_ms, p.p95_ms, p.samples), (10.0, 10.0, 2));
        let mut capped = FaceTracker::new(FaceConfig {
            window_samples: 4,
            ..FaceConfig::default()
        });
        for i in 0..10u64 {
            capped.observe(&c("a"), &c("b"), i as f64, i);
        }
        assert_eq!(capped.pair(&c("a"), &c("b")).unwrap().p50_ms, 7.0);
    }

    #[test]
    fn matrix_is_symmetric() {
        let t = settled(&[]);
        let m = t.matrix();
        assert_eq!(m.cells, [c("a"), c("b"), c("c"), c("d")]);
        assert_eq!(m.get(&c("a"), &c("b")), Some(10.0));
        assert_eq!(m.get(&c("b"), &c("a")), Some(10.0));
        assert_eq!(m.get(&c("b"), &c("c")), None);
        assert_eq!(m.get(&c("a"), &c("z")), None);
        assert!(serde_json::to_string(&m).unwrap().contains("ewma_ms"));
    }

    #[test]
    fn free_slots_fill_at_once_with_the_nearest() {
        let mut t = settled(&[("e", 40.0)]);
        assert_eq!(names(&t, "a"), ["b", "c", "d"]);
        assert_eq!(t.faces(&c("a"))[0].rtt_ms, 10.0);
        assert_eq!(names(&t, "e"), ["a"]);
        assert!(t.links().contains(&(c("a"), c("e"))));
        assert!(t.links().contains(&(c("a"), c("b"))));
        assert!(minute(&mut t, 1, &with_e(40.0)).is_empty());
    }

    #[test]
    fn a_closer_neighbour_replaces_a_face_after_five_minutes() {
        let mut t = settled(&[]);
        for m in 1..=5 {
            assert!(minute(&mut t, m, &with_e(20.0)).is_empty(), "minute {m}");
            assert_eq!(names(&t, "a"), ["b", "c", "d"]);
        }
        assert_eq!(
            minute(&mut t, 6, &with_e(20.0)),
            [
                FaceChange::Dropped {
                    cell: c("a"),
                    face: c("d")
                },
                FaceChange::Added {
                    cell: c("a"),
                    face: c("e")
                },
            ]
        );
        assert_eq!(names(&t, "a"), ["b", "c", "e"]);
    }

    #[test]
    fn one_minute_that_is_not_closer_restarts_the_count() {
        let mut t = settled(&[]);
        let swapped: Vec<u64> = (1..=12)
            .filter(|&m| !minute(&mut t, m, &with_e(if m == 5 { 29.0 } else { 20.0 })).is_empty())
            .collect();
        assert_eq!(swapped, [11]);
    }

    #[test]
    fn missed_recomputes_restart_the_count() {
        let mut t = settled(&[]);
        assert!(minute(&mut t, 1, &with_e(20.0)).is_empty());
        for m in 6..=10 {
            assert!(minute(&mut t, m, &with_e(20.0)).is_empty(), "minute {m}");
        }
        assert_eq!(minute(&mut t, 11, &with_e(20.0)).len(), 2);
    }

    #[test]
    fn less_than_twenty_percent_closer_never_replaces() {
        let mut t = settled(&[]);
        for m in 1..=30 {
            assert!(minute(&mut t, m, &with_e(25.0)).is_empty());
        }
        assert_eq!(names(&t, "a"), ["b", "c", "d"]);
    }

    #[test]
    fn a_silent_cell_drops_out() {
        let mut t = settled(&[("e", 40.0)]);
        let alive = [("b", 10.0), ("c", 20.0), ("e", 40.0)];
        for m in 1..=3 {
            assert!(minute(&mut t, m, &alive).is_empty(), "minute {m}");
        }
        feed(&mut t, "a", &alive, 4 * MIN);
        let changes = t.recompute(4 * MIN);
        assert!(changes.contains(&FaceChange::Dropped {
            cell: c("a"),
            face: c("d")
        }));
        assert!(changes.contains(&FaceChange::Added {
            cell: c("a"),
            face: c("e")
        }));
        assert!(changes.contains(&FaceChange::Dropped {
            cell: c("d"),
            face: c("a")
        }));
        assert_eq!(names(&t, "a"), ["b", "c", "e"]);
        assert!(t.faces(&c("d")).is_empty());
        assert!(t.pair(&c("a"), &c("d")).is_none());
        assert!(!t.matrix().cells.contains(&c("d")));
    }
}
