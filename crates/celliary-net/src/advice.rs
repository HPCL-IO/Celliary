use crate::face::PairLatency;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathClass {
    PostgresSync,
    Etcd,
    Iggy,
    Media,
}

impl PathClass {
    pub const ALL: [PathClass; 4] = [
        PathClass::PostgresSync,
        PathClass::Etcd,
        PathClass::Iggy,
        PathClass::Media,
    ];

    pub fn default_rule(self) -> TunnelRule {
        let (open_factor, close_factor, min_gain_ms) = match self {
            PathClass::PostgresSync => (1.3, 1.1, 0.5),
            PathClass::Etcd | PathClass::Iggy => (1.5, 1.2, 1.0),
            PathClass::Media => (1.25, 1.1, 5.0),
        };
        TunnelRule {
            open_factor,
            close_factor,
            min_gain_ms,
            min_samples: 60,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TunnelRule {
    pub open_factor: f64,
    pub close_factor: f64,
    pub min_gain_ms: f64,
    pub min_samples: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PathStats {
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub samples: u64,
}

impl From<&PairLatency> for PathStats {
    fn from(p: &PairLatency) -> Self {
        Self {
            p50_ms: p.p50_ms,
            p95_ms: p.p95_ms,
            samples: p.samples,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "advice", rename_all = "snake_case")]
pub enum TunnelAdvice {
    Measure,
    Ziti { ratio: f64 },
    Direct { ratio: f64, gain_ms: f64 },
}

impl TunnelAdvice {
    pub fn is_direct(&self) -> bool {
        matches!(self, TunnelAdvice::Direct { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TunnelPolicy {
    pub rules: BTreeMap<PathClass, TunnelRule>,
}

impl Default for TunnelPolicy {
    fn default() -> Self {
        Self {
            rules: PathClass::ALL
                .into_iter()
                .map(|c| (c, c.default_rule()))
                .collect(),
        }
    }
}

impl TunnelPolicy {
    pub fn rule(&self, class: PathClass) -> TunnelRule {
        self.rules
            .get(&class)
            .copied()
            .unwrap_or_else(|| class.default_rule())
    }

    pub fn advise(
        &self,
        class: PathClass,
        ziti: &PathStats,
        direct: &PathStats,
        active: bool,
    ) -> TunnelAdvice {
        advise_tunnel(&self.rule(class), ziti, direct, active)
    }
}

pub fn advise_tunnel(
    rule: &TunnelRule,
    ziti: &PathStats,
    direct: &PathStats,
    active: bool,
) -> TunnelAdvice {
    let usable =
        |s: &PathStats| s.samples >= rule.min_samples && s.p95_ms.is_finite() && s.p95_ms >= 0.0;
    if !usable(ziti) || !usable(direct) {
        return TunnelAdvice::Measure;
    }
    let gain_ms = ziti.p95_ms - direct.p95_ms;
    let ratio = ziti.p95_ms / direct.p95_ms.max(0.01);
    let factor = if active {
        rule.close_factor
    } else {
        rule.open_factor
    };
    if ratio > factor && gain_ms >= rule.min_gain_ms {
        TunnelAdvice::Direct { ratio, gain_ms }
    } else {
        TunnelAdvice::Ziti { ratio }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(p95_ms: f64) -> PathStats {
        PathStats {
            p50_ms: p95_ms / 2.0,
            p95_ms,
            samples: 100,
        }
    }

    #[test]
    fn needs_enough_samples_on_both_paths() {
        let policy = TunnelPolicy::default();
        let few = PathStats {
            samples: 10,
            ..stats(9.0)
        };
        assert_eq!(
            policy.advise(PathClass::Etcd, &few, &stats(1.0), false),
            TunnelAdvice::Measure
        );
        assert_eq!(
            policy.advise(PathClass::Etcd, &stats(9.0), &few, false),
            TunnelAdvice::Measure
        );
        let broken = stats(f64::NAN);
        assert_eq!(
            policy.advise(PathClass::Etcd, &broken, &stats(1.0), false),
            TunnelAdvice::Measure
        );
    }

    #[test]
    fn advises_a_tunnel_when_ziti_p95_exceeds_direct_by_the_factor() {
        let policy = TunnelPolicy::default();
        let advice = policy.advise(PathClass::PostgresSync, &stats(2.0), &stats(1.0), false);
        assert_eq!(
            advice,
            TunnelAdvice::Direct {
                ratio: 2.0,
                gain_ms: 1.0
            }
        );
        assert!(advice.is_direct());
        assert!(
            !policy
                .advise(PathClass::PostgresSync, &stats(1.2), &stats(1.0), false)
                .is_direct()
        );
        assert!(
            !policy
                .advise(PathClass::Etcd, &stats(1.4), &stats(1.0), false)
                .is_direct()
        );
    }

    #[test]
    fn an_open_tunnel_stays_until_the_close_factor() {
        let policy = TunnelPolicy::default();
        let (ziti, direct) = (stats(6.0), stats(5.0));
        assert!(
            !policy
                .advise(PathClass::PostgresSync, &ziti, &direct, false)
                .is_direct()
        );
        assert!(
            policy
                .advise(PathClass::PostgresSync, &ziti, &direct, true)
                .is_direct()
        );
        assert!(
            !policy
                .advise(PathClass::PostgresSync, &stats(5.2), &direct, true)
                .is_direct()
        );
    }

    #[test]
    fn small_absolute_gains_are_not_worth_a_tunnel() {
        let policy = TunnelPolicy::default();
        assert!(
            !policy
                .advise(PathClass::Media, &stats(2.0), &stats(1.0), false)
                .is_direct()
        );
        assert!(
            policy
                .advise(PathClass::Media, &stats(40.0), &stats(20.0), false)
                .is_direct()
        );
    }

    #[test]
    fn factors_are_configurable() {
        let mut policy = TunnelPolicy::default();
        policy.rules.insert(
            PathClass::Iggy,
            TunnelRule {
                open_factor: 3.0,
                ..PathClass::Iggy.default_rule()
            },
        );
        assert!(
            !policy
                .advise(PathClass::Iggy, &stats(20.0), &stats(10.0), false)
                .is_direct()
        );
        assert!(
            policy
                .advise(PathClass::Iggy, &stats(40.0), &stats(10.0), false)
                .is_direct()
        );
        policy.rules.clear();
        assert_eq!(policy.rule(PathClass::Iggy), PathClass::Iggy.default_rule());
        let json = serde_json::to_string(&TunnelPolicy::default()).unwrap();
        assert!(json.contains("postgres_sync"));
    }

    #[test]
    fn reads_face_statistics() {
        let p = PairLatency {
            a: "a".parse().unwrap(),
            b: "b".parse().unwrap(),
            ewma_ms: 3.0,
            p50_ms: 2.0,
            p95_ms: 4.0,
            samples: 70,
            last_ms: 0,
        };
        assert_eq!(
            PathStats::from(&p),
            PathStats {
                p50_ms: 2.0,
                p95_ms: 4.0,
                samples: 70
            }
        );
    }
}
