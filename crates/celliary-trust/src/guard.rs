use crate::totp::Totp;
use crate::{Result, TrustError};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptPolicy {
    pub max_failures: u32,
    pub lockout_secs: u64,
}

impl Default for AttemptPolicy {
    fn default() -> Self {
        Self {
            max_failures: 5,
            lockout_secs: 15 * 60,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptGuard {
    pub failures: u32,
    pub locked_until: u64,
    pub last_step: Option<u64>,
}

impl AttemptGuard {
    pub fn locked(&self, now: u64) -> Option<u64> {
        (now < self.locked_until).then_some(self.locked_until)
    }

    pub fn attempt<T>(
        &mut self,
        policy: &AttemptPolicy,
        now: u64,
        check: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if let Some(until) = self.locked(now) {
            return Err(TrustError::Locked { until });
        }
        match check() {
            Ok(value) => {
                self.failures = 0;
                Ok(value)
            }
            Err(error) if error.is_auth_failure() => {
                self.failures += 1;
                if self.failures >= policy.max_failures.max(1) {
                    self.failures = 0;
                    self.locked_until = now.saturating_add(policy.lockout_secs);
                    return Err(TrustError::Locked {
                        until: self.locked_until,
                    });
                }
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    pub fn verify_totp(
        &mut self,
        policy: &AttemptPolicy,
        totp: &Totp,
        code: &str,
        now: u64,
    ) -> Result<()> {
        let last = self.last_step;
        let step = self.attempt(policy, now, || totp.verify(code, now, last))?;
        self.last_step = Some(step);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::totp::TotpSecret;

    #[test]
    fn lockout_after_five_failures() {
        let policy = AttemptPolicy::default();
        let mut guard = AttemptGuard::default();
        let now = 1_000;
        for _ in 0..4 {
            assert_eq!(
                guard.attempt(&policy, now, || Err::<(), _>(TrustError::BadCode)),
                Err(TrustError::BadCode)
            );
        }
        assert_eq!(
            guard.attempt(&policy, now, || Err::<(), _>(TrustError::BadCode)),
            Err(TrustError::Locked { until: now + 900 })
        );
        assert_eq!(
            guard.attempt(&policy, now + 899, || Ok(())),
            Err(TrustError::Locked { until: now + 900 })
        );
        assert_eq!(guard.attempt(&policy, now + 900, || Ok(())), Ok(()));
        assert_eq!(
            guard.attempt(&policy, now + 901, || Err::<(), _>(TrustError::Challenge)),
            Err(TrustError::Challenge)
        );
        assert_eq!(guard.failures, 0);
    }

    #[test]
    fn totp_records_last_step() {
        let totp = Totp::new(TotpSecret::generate());
        let policy = AttemptPolicy::default();
        let mut guard = AttemptGuard::default();
        let now = 1_700_000_000;
        let code = totp.code_at(now);
        guard.verify_totp(&policy, &totp, &code, now).unwrap();
        assert_eq!(guard.last_step, Some(totp.step(now)));
        assert_eq!(
            guard.verify_totp(&policy, &totp, &code, now + 5),
            Err(TrustError::CodeReused)
        );
        assert_eq!(guard.failures, 1);
    }
}
