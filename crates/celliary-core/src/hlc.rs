use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
pub struct Hlc {
    pub wall_ms: u64,
    pub counter: u32,
}

impl Hlc {
    pub const ZERO: Hlc = Hlc {
        wall_ms: 0,
        counter: 0,
    };

    pub fn new(wall_ms: u64, counter: u32) -> Self {
        Self { wall_ms, counter }
    }
}

impl fmt::Debug for Hlc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.wall_ms, self.counter)
    }
}

impl fmt::Display for Hlc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.wall_ms, self.counter)
    }
}

pub trait TimeSource: Send + Sync {
    fn now_ms(&self) -> u64;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTime;

impl TimeSource for SystemTime {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ManualTime(Arc<Mutex<u64>>);

impl ManualTime {
    pub fn new(ms: u64) -> Self {
        Self(Arc::new(Mutex::new(ms)))
    }

    pub fn set(&self, ms: u64) {
        *self.0.lock() = ms;
    }

    pub fn advance(&self, ms: u64) {
        *self.0.lock() += ms;
    }
}

impl TimeSource for ManualTime {
    fn now_ms(&self) -> u64 {
        *self.0.lock()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "remote clock {remote:?} is {ahead_ms} ms ahead of local time, more than the allowed {max_ms} ms"
)]
pub struct DriftError {
    pub remote: Hlc,
    pub ahead_ms: u64,
    pub max_ms: u64,
}

pub struct HlcClock {
    last: Mutex<Hlc>,
    source: Arc<dyn TimeSource>,
    max_drift_ms: u64,
}

impl HlcClock {
    pub const DEFAULT_MAX_DRIFT_MS: u64 = 1_000;

    pub fn new(source: Arc<dyn TimeSource>) -> Self {
        Self::with_max_drift(source, Self::DEFAULT_MAX_DRIFT_MS)
    }

    pub fn with_max_drift(source: Arc<dyn TimeSource>, max_drift_ms: u64) -> Self {
        Self {
            last: Mutex::new(Hlc::ZERO),
            source,
            max_drift_ms,
        }
    }

    pub fn system() -> Self {
        Self::new(Arc::new(SystemTime))
    }

    pub fn physical_ms(&self) -> u64 {
        self.source.now_ms()
    }

    pub fn max_drift_ms(&self) -> u64 {
        self.max_drift_ms
    }

    pub fn now(&self) -> Hlc {
        let pt = self.source.now_ms();
        let mut last = self.last.lock();
        if pt > last.wall_ms {
            *last = Hlc::new(pt, 0);
        } else {
            last.counter = last.counter.saturating_add(1);
        }
        *last
    }

    pub fn peek(&self) -> Hlc {
        *self.last.lock()
    }

    pub fn observe(&self, remote: Hlc) -> Result<Hlc, DriftError> {
        let pt = self.source.now_ms();
        if remote.wall_ms > pt.saturating_add(self.max_drift_ms) {
            return Err(DriftError {
                remote,
                ahead_ms: remote.wall_ms - pt,
                max_ms: self.max_drift_ms,
            });
        }
        let mut last = self.last.lock();
        let wall = pt.max(last.wall_ms).max(remote.wall_ms);
        let counter = if wall == last.wall_ms && wall == remote.wall_ms {
            last.counter.max(remote.counter).saturating_add(1)
        } else if wall == last.wall_ms {
            last.counter.saturating_add(1)
        } else if wall == remote.wall_ms {
            remote.counter.saturating_add(1)
        } else {
            0
        };
        *last = Hlc::new(wall, counter);
        Ok(*last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_even_when_time_stands_still_or_goes_back() {
        let t = ManualTime::new(1_000);
        let clock = HlcClock::new(Arc::new(t.clone()));
        let a = clock.now();
        let b = clock.now();
        assert!(b > a);
        t.set(500);
        let c = clock.now();
        assert!(c > b);
        t.set(2_000);
        let d = clock.now();
        assert_eq!(d, Hlc::new(2_000, 0));
    }

    #[test]
    fn observe_moves_past_remote() {
        let t = ManualTime::new(1_000);
        let clock = HlcClock::new(Arc::new(t.clone()));
        clock.now();
        let remote = Hlc::new(1_500, 7);
        let seen = clock.observe(remote).unwrap();
        assert!(seen > remote);
        assert!(clock.now() > seen);
    }

    #[test]
    fn observe_rejects_far_future() {
        let t = ManualTime::new(1_000);
        let clock = HlcClock::new(Arc::new(t));
        let err = clock.observe(Hlc::new(5_000, 0)).unwrap_err();
        assert_eq!(err.ahead_ms, 4_000);
        assert_eq!(clock.peek(), Hlc::ZERO);
    }
}
