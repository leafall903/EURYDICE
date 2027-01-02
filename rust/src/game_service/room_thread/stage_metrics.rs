//! Bounded per-room stage metrics with an injectable deterministic clock.

use std::time::{Duration, Instant};

/// Monotonic clock source used to measure room stage durations without
/// coupling tests to wall-clock scheduling.
pub(super) trait StageClock: Send + Sync {
    fn now(&self) -> Instant;
}

pub(super) struct SystemStageClock;

impl StageClock for SystemStageClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct BoundedDurationMetric {
    pub samples: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl BoundedDurationMetric {
    pub fn record(&mut self, elapsed: Duration) {
        let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.samples = self.samples.saturating_add(1);
        self.total_us = self.total_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct RoomStageMetrics {
    pub queueing: BoundedDurationMetric,
    pub simulation: BoundedDurationMetric,
    pub delivery: BoundedDurationMetric,
    pub idle: BoundedDurationMetric,
    pub delivery_attempts: u64,
    pub delivery_successes: u64,
    pub delivery_failures: u64,
}

impl RoomStageMetrics {
    pub fn record_queue_wait(&mut self, elapsed: Duration) {
        self.queueing.record(elapsed);
    }

    pub fn record_simulation(&mut self, elapsed: Duration) {
        self.simulation.record(elapsed);
    }

    pub fn record_idle(&mut self, elapsed: Duration) {
        self.idle.record(elapsed);
    }

    pub fn record_delivery(&mut self, succeeded: bool, elapsed: Duration) {
        self.delivery_attempts = self.delivery_attempts.saturating_add(1);
        if succeeded {
            self.delivery_successes = self.delivery_successes.saturating_add(1);
            self.delivery.record(elapsed);
        } else {
            self.delivery_failures = self.delivery_failures.saturating_add(1);
        }
    }
}
