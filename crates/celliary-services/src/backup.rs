use crate::config::BackupPolicy;
use celliary_core::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoHistory {
    pub last_full_ms: Option<u64>,
    pub last_diff_ms: Option<u64>,
    pub last_any_ms: Option<u64>,
    pub last_label: Option<String>,
    pub last_size: u64,
    pub count: u32,
}

impl RepoHistory {
    pub fn record(&mut self, kind: BackupKind, at_ms: u64, label: Option<String>, size: u64) {
        let newer = |x: Option<u64>| Some(x.map_or(at_ms, |v| v.max(at_ms)));
        match kind {
            BackupKind::Full => {
                self.last_full_ms = newer(self.last_full_ms);
                self.last_diff_ms = newer(self.last_diff_ms);
            }
            BackupKind::Diff => self.last_diff_ms = newer(self.last_diff_ms),
            BackupKind::Incr | BackupKind::Sync => {}
        }
        if self.last_any_ms.is_none_or(|t| at_ms >= t) {
            self.last_label = label;
            self.last_size = size;
        }
        self.last_any_ms = newer(self.last_any_ms);
        self.count += 1;
    }
}

pub fn due(now_ms: u64, h: &RepoHistory, p: &BackupPolicy) -> Option<BackupKind> {
    let older = |t: Option<u64>, every: u64| t.is_none_or(|t| now_ms.saturating_sub(t) >= every);
    if older(h.last_full_ms, p.full_every_ms) {
        Some(BackupKind::Full)
    } else if older(h.last_diff_ms, p.diff_every_ms) {
        Some(BackupKind::Diff)
    } else if older(h.last_any_ms, p.incr_every_ms) {
        Some(BackupKind::Incr)
    } else {
        None
    }
}

pub fn restore_due(now_ms: u64, last: Option<&RestoreRecord>, p: &BackupPolicy) -> bool {
    last.is_none_or(|r| now_ms.saturating_sub(r.at.wall_ms) >= p.restore_check_every_ms)
}

pub fn kind_arg(kind: BackupKind) -> &'static str {
    match kind {
        BackupKind::Full => "full",
        BackupKind::Diff => "diff",
        BackupKind::Incr | BackupKind::Sync => "incr",
    }
}

pub fn parse_info(json: &str, stanza: &str) -> Result<BTreeMap<u64, RepoHistory>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("pgbackrest info: {e}"))?;
    let mut out: BTreeMap<u64, RepoHistory> = BTreeMap::new();
    let Some(list) = v.as_array() else {
        return Err("pgbackrest info: not a list".into());
    };
    for st in list.iter().filter(|s| s["name"] == stanza) {
        for b in st["backup"].as_array().into_iter().flatten() {
            let repo = b["database"]["repo-key"].as_u64().unwrap_or(1);
            let kind = match b["type"].as_str() {
                Some("full") => BackupKind::Full,
                Some("diff") => BackupKind::Diff,
                _ => BackupKind::Incr,
            };
            let at = b["timestamp"]["stop"].as_u64().unwrap_or(0) * 1000;
            let size = b["info"]["repository"]["delta"]
                .as_u64()
                .or_else(|| b["info"]["repository"]["size"].as_u64())
                .unwrap_or(0);
            out.entry(repo).or_default().record(
                kind,
                at,
                b["label"].as_str().map(String::from),
                size,
            );
        }
    }
    Ok(out)
}

pub fn history_from_state(
    state: &CombState,
    cell: &CellId,
    service: &str,
    repo: &str,
) -> RepoHistory {
    let mut h = RepoHistory::default();
    if let Some(r) = state.backups_ok.get(&backup_key(cell, service, repo)) {
        h.record(r.kind, r.at.wall_ms, None, r.size_bytes);
    }
    h
}

pub fn pg_service(level: &LevelId) -> String {
    format!("postgresql/{level}")
}

pub const S3_SERVICE: &str = "s3";
pub const LOGS_SERVICE: &str = "logs";

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 3_600_000;

    #[test]
    fn the_schedule_is_full_then_diff_then_incr() {
        let p = BackupPolicy::default();
        let mut h = RepoHistory::default();
        assert_eq!(due(1_000 * H, &h, &p), Some(BackupKind::Full));
        h.record(BackupKind::Full, 1_000 * H, None, 10);
        assert_eq!(due(1_000 * H, &h, &p), None);
        assert_eq!(due(1_001 * H, &h, &p), Some(BackupKind::Incr));
        h.record(BackupKind::Incr, 1_001 * H, None, 1);
        assert_eq!(due(1_024 * H, &h, &p), Some(BackupKind::Diff));
        h.record(BackupKind::Diff, 1_024 * H, None, 2);
        assert_eq!(due(1_168 * H, &h, &p), Some(BackupKind::Full));
    }

    #[test]
    fn schedules_never_skip_a_full_backup_for_random_histories() {
        let p = BackupPolicy::default();
        let mut seed: u64 = 99;
        for _ in 0..500 {
            let mut h = RepoHistory::default();
            let mut now = 0u64;
            let mut last_full = None;
            for _ in 0..200 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                now += (seed >> 40) % (6 * H);
                if let Some(k) = due(now, &h, &p) {
                    if k == BackupKind::Full {
                        last_full = Some(now);
                    }
                    h.record(k, now, None, 1);
                }
                let f = last_full.unwrap();
                assert!(now - f < p.full_every_ms + 6 * H);
                assert!(h.last_diff_ms.unwrap() >= f);
            }
        }
    }

    #[test]
    fn pgbackrest_info_is_read_per_repository() {
        let json = r#"[{"name":"madrid-prod","backup":[
          {"label":"20261201-000000F","type":"full","timestamp":{"start":1764547200,"stop":1764547300},"info":{"repository":{"size":100,"delta":100}},"database":{"id":1,"repo-key":1}},
          {"label":"20261201-000000F_20261202-000000I","type":"incr","timestamp":{"start":1764633600,"stop":1764633700},"info":{"repository":{"size":120,"delta":20}},"database":{"id":1,"repo-key":1}},
          {"label":"20261203-000000F","type":"full","timestamp":{"start":1764720000,"stop":1764720100},"info":{"repository":{"size":90,"delta":90}},"database":{"id":1,"repo-key":2}}
        ]},{"name":"other","backup":[]}]"#;
        let m = parse_info(json, "madrid-prod").unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[&1].last_full_ms, Some(1_764_547_300_000));
        assert_eq!(m[&1].last_any_ms, Some(1_764_633_700_000));
        assert_eq!(
            m[&1].last_label.as_deref(),
            Some("20261201-000000F_20261202-000000I")
        );
        assert_eq!(m[&2].count, 1);
        assert!(parse_info("{}", "x").is_err());
    }
}
