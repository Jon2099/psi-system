//! Model availability and recovery decisions with caller-supplied time and jitter.

use super::Failure;
use serde::{Deserialize, Serialize};
use std::{
    num::NonZeroU8,
    time::{Duration, Instant},
};

/// A separate gate for one request shape. It does not affect model health.
#[derive(Default)]
pub struct RejectionCooldown {
    consecutive: u8,
    until: Option<Instant>,
}

impl RejectionCooldown {
    pub fn active(&self, now: Instant) -> bool {
        self.remaining(now).is_some()
    }

    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.until?
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())
    }

    /// Returns true when the gate starts a cooldown. In-flight responses received
    /// during an active cooldown leave its deadline in place.
    pub fn observe(
        &mut self,
        rejected: bool,
        now: Instant,
        threshold: NonZeroU8,
        delay: Duration,
    ) -> bool {
        if self.active(now) {
            return false;
        }
        if !rejected {
            *self = Self::default();
            return false;
        }
        self.consecutive = self.consecutive.saturating_add(1);
        if self.consecutive < threshold.get() {
            return false;
        }
        self.until = now.checked_add(delay);
        self.until.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeSchedule {
    since: Instant,
    pub due: Instant,
    pub retry_not_before: Option<Instant>,
    generation: u64,
}

#[derive(Default)]
pub struct Health {
    probe: Option<ProbeSchedule>,
    failure_since: Option<Instant>,
    unhealthy_since: Option<Instant>,
    failures: u32,
    probe_failures: u32,
    recovered: u8,
    verified: bool,
    isolated: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HealthPolicy {
    pub failure_threshold: u32,
    pub failure_window_ms: u64,
    pub probe_interval_ms: u64,
    pub probe_timeout_ms: u64,
    pub recovery_successes: u8,
    pub recovery_min_age_ms: u64,
    pub max_backoff_ms: u64,
}
impl Default for HealthPolicy {
    fn default() -> Self {
        Self {
            failure_threshold: 2,
            failure_window_ms: 30_000,
            probe_interval_ms: 15_000,
            probe_timeout_ms: 4_000,
            recovery_successes: 2,
            recovery_min_age_ms: 30_000,
            max_backoff_ms: 120_000,
        }
    }
}
impl HealthPolicy {
    pub fn valid(self) -> bool {
        (1..=32).contains(&self.failure_threshold)
            && (1..=16).contains(&self.recovery_successes)
            && (100..=3_600_000).contains(&self.failure_window_ms)
            && (100..=3_600_000).contains(&self.probe_interval_ms)
            && (1..self.probe_interval_ms).contains(&self.probe_timeout_ms)
            && (1..=3_600_000).contains(&self.recovery_min_age_ms)
            && (self.probe_interval_ms..=7_200_000).contains(&self.max_backoff_ms)
    }
}

impl Health {
    fn isolate(&mut self) {
        self.isolated = true;
        self.probe = None;
    }

    fn schedule(
        &mut self,
        now: Instant,
        policy: HealthPolicy,
        retry_after: Option<u64>,
        jitter: impl FnOnce(u64) -> Duration,
    ) {
        let prior = self.probe;
        let retry_not_before = prior
            .and_then(|probe| probe.retry_not_before)
            .filter(|deadline| *deadline > now)
            .max(retry_after.map(|seconds| now + Duration::from_secs(seconds)));
        let due = self.probe_due(now, policy, retry_not_before, jitter);
        self.probe = Some(ProbeSchedule {
            since: now,
            due: prior.map_or(due, |probe| due.max(probe.due)),
            retry_not_before,
            generation: prior.map_or(0, |probe| probe.generation + 1),
        });
    }

    pub fn reschedule(&mut self, policy: HealthPolicy, jitter: impl FnOnce(u64) -> Duration) {
        if let Some(probe) = self.probe {
            self.probe = Some(ProbeSchedule {
                due: self.probe_due(probe.since, policy, probe.retry_not_before, jitter),
                generation: probe.generation + 1,
                ..probe
            });
        }
    }

    fn probe_due(
        &self,
        since: Instant,
        policy: HealthPolicy,
        retry_not_before: Option<Instant>,
        jitter: impl FnOnce(u64) -> Duration,
    ) -> Instant {
        let backoff_ms = policy
            .probe_interval_ms
            .saturating_mul(1u64 << self.probe_failures.min(16))
            .min(policy.max_backoff_ms);
        let jitter = jitter((backoff_ms / 8).min(1000));
        let local = since
            + (Duration::from_millis(backoff_ms) + jitter)
                .min(Duration::from_millis(policy.max_backoff_ms));
        retry_not_before.map_or(local, |deadline| local.max(deadline + jitter))
    }

    pub fn probe(&self) -> Option<ProbeSchedule> {
        self.probe
    }

    pub fn available(&self) -> bool {
        self.probe.is_none() && !self.isolated
    }

    pub fn verified(&self) -> bool {
        self.verified
    }

    pub fn record_success(&mut self) {
        if self.available() {
            self.verified = true;
            self.failures = 0;
            self.failure_since = None;
        }
    }

    /// Returns true if this failure newly isolated the model.
    pub fn record_failure(
        &mut self,
        error: Failure,
        now: Instant,
        policy: HealthPolicy,
        jitter: impl FnOnce(u64) -> Duration,
    ) -> bool {
        if self.isolated || error.is_rejection() {
            return false;
        }
        if matches!(error, Failure::Configuration) {
            self.isolate();
            return true;
        }
        if self.failure_since.is_none_or(|start| {
            now.duration_since(start) > Duration::from_millis(policy.failure_window_ms)
        }) {
            self.failure_since = Some(now);
            self.failures = 0;
        }
        self.failures = self.failures.saturating_add(1);
        let retry_after = match error {
            Failure::Throttled(seconds) => Some(seconds),
            _ if !self.verified || self.failures >= policy.failure_threshold => None,
            _ => return false,
        };
        self.unhealthy_since.get_or_insert(now);
        self.recovered = 0;
        self.schedule(now, policy, retry_after, jitter);
        false
    }

    /// Applies the latest probe result. Returns true when the model recovers.
    pub fn complete_probe(
        &mut self,
        probe: ProbeSchedule,
        result: Result<(), Failure>,
        now: Instant,
        policy: HealthPolicy,
        jitter: impl FnOnce(u64) -> Duration,
    ) -> bool {
        if self.probe != Some(probe) || self.isolated {
            return false;
        }
        match result {
            Ok(()) => {
                self.recovered = self.recovered.saturating_add(1);
                self.probe_failures = 0;
                if self.recovered >= policy.recovery_successes
                    && self.unhealthy_since.is_some_and(|start| {
                        now.duration_since(start)
                            >= Duration::from_millis(policy.recovery_min_age_ms)
                    })
                {
                    *self = Self {
                        verified: true,
                        ..Self::default()
                    };
                    return true;
                }
                self.schedule(now, policy, None, jitter);
            }
            Err(Failure::Configuration) => self.isolate(),
            // Leave existing health evidence alone. Move the next probe forward
            // so a rejected request cannot cause a probe on every scheduler tick.
            Err(error) if error.is_rejection() => self.schedule(now, policy, None, jitter),
            Err(error) => {
                self.recovered = 0;
                self.probe_failures = self.probe_failures.saturating_add(1);
                let retry_after = match error {
                    Failure::Throttled(seconds) => Some(seconds),
                    _ => None,
                };
                self.schedule(now, policy, retry_after, jitter);
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_rejections_skip_requests_until_cooldown_and_can_recover() {
        let mut gate = RejectionCooldown::default();
        let now = Instant::now();
        let threshold = NonZeroU8::new(2).unwrap();
        let delay = Duration::from_secs(300);
        assert!(!gate.observe(true, now, threshold, delay));
        assert!(!gate.observe(false, now, threshold, delay));
        assert!(!gate.observe(true, now, threshold, delay));
        assert!(gate.observe(true, now, threshold, delay));

        let before_expiry = now + Duration::from_secs(1);
        assert!(gate.active(before_expiry));
        assert!(!gate.observe(false, before_expiry, threshold, delay));
        assert!(!gate.observe(true, before_expiry, threshold, delay));
        let expiry = now + delay;
        assert!(!gate.active(expiry));
        assert!(gate.observe(true, expiry, threshold, delay));
        assert!(!gate.observe(false, expiry + delay, threshold, delay));
        assert!(!gate.observe(true, expiry + delay, threshold, delay));
    }

    #[test]
    fn rejection_neither_counts_as_a_failure_nor_increases_probe_backoff() {
        let mut health = Health::default();
        let now = Instant::now();
        let policy = HealthPolicy::default();
        let no_jitter = |_| Duration::ZERO;
        health.record_failure(Failure::Rejected, now, policy, no_jitter);
        assert!(health.available());
        health.record_success();
        for failure in [Failure::Temporary, Failure::Rejected] {
            health.record_failure(failure, now, policy, no_jitter);
            assert!(health.available());
        }
        health.record_failure(Failure::Temporary, now, policy, no_jitter);
        let probe = health.probe().unwrap();
        let interval = Duration::from_millis(policy.probe_interval_ms);
        assert_eq!(probe.due, now + interval);
        assert!(!health.complete_probe(
            probe,
            Err(Failure::Rejected),
            probe.due,
            policy,
            no_jitter
        ));
        assert_eq!(health.probe().unwrap().due, probe.due + interval);
        assert!(!health.available());
    }

    #[test]
    fn throttled_target_ignores_a_stale_probe_and_requires_recovery() {
        let mut health = Health::default();
        let now = Instant::now();
        let policy = HealthPolicy::default();
        let no_jitter = |_| Duration::ZERO;
        health.record_success();
        health.record_failure(Failure::Throttled(60), now, policy, no_jitter);
        let stale = health.probe().unwrap();
        assert_eq!(stale.due, now + Duration::from_secs(60));
        health.reschedule(policy, no_jitter);
        assert!(!health.complete_probe(stale, Ok(()), stale.due, policy, no_jitter));
        assert!(!health.available());

        let first = health.probe().unwrap();
        assert!(!health.complete_probe(first, Ok(()), first.due, policy, no_jitter));
        let second = health.probe().unwrap();
        assert!(health.complete_probe(second, Ok(()), second.due, policy, no_jitter));
        assert!(health.available());
    }
}
