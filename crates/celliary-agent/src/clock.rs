use celliary_core::{ClockReport, ClockState};

pub struct Step {
    pub name: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
}

pub const STEPS: [Step; 5] = [
    Step {
        name: "restart chrony",
        program: "sh",
        args: &[
            "-c",
            "systemctl is-active --quiet chrony || systemctl restart chrony",
        ],
    },
    Step {
        name: "check time sources",
        program: "chronyc",
        args: &["-n", "sources"],
    },
    Step {
        name: "step the clock",
        program: "chronyc",
        args: &["makestep"],
    },
    Step {
        name: "write the hardware clock",
        program: "hwclock",
        args: &["--systohc"],
    },
    Step {
        name: "check the hypervisor time sync",
        program: "sh",
        args: &[
            "-c",
            "systemd-detect-virt --quiet && (chronyc -n sources | grep -q PHC || true) || true",
        ],
    },
];

#[derive(Clone, Copy, Debug)]
pub struct ClockPolicy {
    pub tolerance_ms: i64,
    pub max_drift_ms: i64,
    pub step_every_ms: u64,
    pub retry_after_ms: u64,
    pub good_for_ms: u64,
}

impl Default for ClockPolicy {
    fn default() -> Self {
        Self {
            tolerance_ms: 250,
            max_drift_ms: 1_000,
            step_every_ms: 10_000,
            retry_after_ms: 300_000,
            good_for_ms: 600_000,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ClockRepair {
    pub report: ClockReport,
    next_step: usize,
    last_step_ms: u64,
    failed_since: Option<u64>,
}

pub fn offset_from_peers(peer_offsets: &[i64]) -> Option<i64> {
    if peer_offsets.is_empty() {
        return None;
    }
    let mut all: Vec<i64> = peer_offsets.to_vec();
    all.push(0);
    all.sort_unstable();
    let n = all.len();
    let median = if n % 2 == 1 {
        all[n / 2]
    } else {
        (all[n / 2 - 1] + all[n / 2]) / 2
    };
    Some(-median)
}

pub fn median(values: &[i64]) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_unstable();
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2
    })
}

impl ClockRepair {
    pub fn writes_allowed(&self, policy: &ClockPolicy) -> bool {
        self.report.offset_ms.abs() <= policy.max_drift_ms
    }

    pub fn update(
        &mut self,
        offset_ms: Option<i64>,
        quarantined: bool,
        now_ms: u64,
        policy: &ClockPolicy,
    ) -> Option<&'static Step> {
        let offset = offset_ms?;
        self.report.offset_ms = offset;
        self.report.source = "cell".into();
        if offset.abs() <= policy.tolerance_ms {
            self.next_step = 0;
            self.report.state = match &self.report.state {
                ClockState::Good => ClockState::Good,
                ClockState::GoodSince { since_ms } => {
                    let wait = if self.failed_since.is_some() {
                        policy.good_for_ms
                    } else {
                        policy.good_for_ms.min(60_000)
                    };
                    if !quarantined && now_ms.saturating_sub(*since_ms) >= wait {
                        self.failed_since = None;
                        ClockState::Good
                    } else {
                        ClockState::GoodSince {
                            since_ms: *since_ms,
                        }
                    }
                }
                ClockState::Repairing { .. } | ClockState::Failed { .. } => {
                    ClockState::GoodSince { since_ms: now_ms }
                }
            };
            return None;
        }
        if now_ms.saturating_sub(self.last_step_ms) < policy.step_every_ms && self.last_step_ms != 0
        {
            return None;
        }
        if self.next_step >= STEPS.len() {
            let since = *self.failed_since.get_or_insert(now_ms);
            self.report.state = ClockState::Failed { since_ms: since };
            if now_ms.saturating_sub(self.last_step_ms) < policy.retry_after_ms {
                return None;
            }
            self.next_step = 0;
        }
        let step = &STEPS[self.next_step];
        self.next_step += 1;
        self.last_step_ms = now_ms;
        if self.failed_since.is_none() {
            self.report.state = ClockState::Repairing {
                step: step.name.to_string(),
            };
        }
        Some(step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn my_offset_is_against_the_cell_median() {
        assert_eq!(
            offset_from_peers(&[5000, 5000, 5000, 5000, 5000]),
            Some(-5000)
        );
        assert_eq!(offset_from_peers(&[0, 3, -2, 5000, 1]), Some(0));
        assert_eq!(offset_from_peers(&[4, 3, -2, 5000]), Some(-3));
        assert_eq!(offset_from_peers(&[]), None);
    }

    #[test]
    fn repair_walks_the_steps_then_fails_then_recovers() {
        let p = ClockPolicy::default();
        let mut c = ClockRepair::default();
        let mut now = 1_000_000;
        assert!(c.update(Some(10), false, now, &p).is_none());
        assert_eq!(c.report.state, ClockState::Good);
        let mut names = Vec::new();
        for _ in 0..STEPS.len() {
            now += p.step_every_ms;
            names.push(c.update(Some(4_000), false, now, &p).unwrap().name);
            assert!(matches!(c.report.state, ClockState::Repairing { .. }));
            assert!(!c.writes_allowed(&p));
        }
        assert_eq!(names[0], "restart chrony");
        assert_eq!(names[2], "step the clock");
        now += p.step_every_ms;
        assert!(c.update(Some(4_000), false, now, &p).is_none());
        let failed_at = now;
        assert_eq!(
            c.report.state,
            ClockState::Failed {
                since_ms: failed_at
            }
        );
        now += p.retry_after_ms;
        assert_eq!(
            c.update(Some(4_000), true, now, &p).unwrap().name,
            "restart chrony"
        );
        assert_eq!(
            c.report.state,
            ClockState::Failed {
                since_ms: failed_at
            }
        );
        now += 1_000;
        c.update(Some(20), true, now, &p);
        assert_eq!(c.report.state, ClockState::GoodSince { since_ms: now });
        assert!(c.writes_allowed(&p));
        let good_from = now;
        c.update(Some(20), true, good_from + p.good_for_ms * 2, &p);
        assert_eq!(
            c.report.state,
            ClockState::GoodSince {
                since_ms: good_from
            }
        );
        c.update(Some(20), false, good_from + p.good_for_ms * 2, &p);
        assert_eq!(c.report.state, ClockState::Good);
    }

    #[test]
    fn small_drift_repaired_without_quarantine_returns_quickly() {
        let p = ClockPolicy::default();
        let mut c = ClockRepair::default();
        let now = 1_000_000;
        assert_eq!(
            c.update(Some(600), false, now, &p).unwrap().name,
            "restart chrony"
        );
        assert!(c.writes_allowed(&p));
        c.update(Some(5), false, now + 10_000, &p);
        assert_eq!(
            c.report.state,
            ClockState::GoodSince {
                since_ms: now + 10_000
            }
        );
        c.update(Some(5), false, now + 80_000, &p);
        assert_eq!(c.report.state, ClockState::Good);
    }
}
