//! Cancellable shared byte-rate pacer for outbound game datagrams.
//!
//! # OpenWatch provenance
//! Adapted from `openwatch/internal/sendpace/sendpace.go` (`Pace`, `Wait`, `reserve`,
//! `Slice = 16 << 10`, `least = 5ms`; OpenWatch Snapshot License 1.0).
//!
//! ## Design differences from OpenWatch
//! - Uses an injectable `Instant` in [`SendPace::reserve`] and [`SendPace::wait_at`]
//!   so pacing math is deterministic under unit tests.
//! - Uses a `Condvar`-backed [`SendCancel`] token that wakes blocked senders immediately
//!   on cancellation and skips reserving bytes if already cancelled.
//! - Treats non-positive or non-finite rates as unpaced instead of dividing by zero,
//!   and clamps `Duration::try_from_secs_f64` to avoid panics on extreme bursts.

use std::{
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

/// Maximum recommended write slice per pacing turn (matches OpenWatch `sendpace.Slice`).
pub const DEFAULT_SLICE_BYTES: usize = 16 * 1024;

/// Shortest wait worth sleeping for; shorter delays are sent immediately and recovered
/// on the next reservation (matches OpenWatch `sendpace.least`).
pub const DEFAULT_MIN_WAIT: Duration = Duration::from_millis(5);

/// Result of calling [`SendPace::wait`] or [`SendPace::wait_at`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitOutcome {
    /// Reserved wait was below `min_wait` (or pacing is disabled), so no sleep occurred.
    Immediate,
    /// Waited for the full reserved interval without cancellation.
    Completed,
    /// Cancelled before or during the wait interval.
    Cancelled,
}

/// Thread-safe cancellation token that wakes waiting senders immediately.
#[derive(Clone, Debug, Default)]
pub struct SendCancel {
    state: Arc<(Mutex<bool>, Condvar)>,
}

impl SendCancel {
    /// Creates an active (non-cancelled) token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels all current and future waits sharing this token.
    pub fn cancel(&self) {
        let (lock, cvar) = &*self.state;
        let mut cancelled = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *cancelled = true;
        cvar.notify_all();
    }

    /// Returns `true` if [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        let (lock, _) = &*self.state;
        *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Blocks up to `duration` or until cancelled. Returns `true` if cancelled.
    #[must_use]
    pub fn wait_timeout(&self, duration: Duration) -> bool {
        let (lock, cvar) = &*self.state;
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if *guard {
            return true;
        }
        let (guard, _) = cvar
            .wait_timeout_while(guard, duration, |cancelled| !*cancelled)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard
    }
}

/// Shared token-bucket-style byte-rate pacer across concurrent outbound senders.
#[derive(Debug)]
pub struct SendPace {
    rate_bytes_per_sec: f64,
    min_wait: Duration,
    free_at: Mutex<Option<Instant>>,
}

impl SendPace {
    /// Creates a pacer targeting `rate_bytes_per_sec` with [`DEFAULT_MIN_WAIT`].
    ///
    /// Non-positive or non-finite rates disable pacing (all reservations return `Duration::ZERO`).
    #[must_use]
    pub fn new(rate_bytes_per_sec: f64) -> Self {
        Self::with_min_wait(rate_bytes_per_sec, DEFAULT_MIN_WAIT)
    }

    /// Creates a pacer with an explicit minimum sleep threshold.
    #[must_use]
    pub fn with_min_wait(rate_bytes_per_sec: f64, min_wait: Duration) -> Self {
        Self {
            rate_bytes_per_sec,
            min_wait,
            free_at: Mutex::new(None),
        }
    }

    /// Configured target throughput in bytes per second.
    #[must_use]
    pub fn rate_bytes_per_sec(&self) -> f64 {
        self.rate_bytes_per_sec
    }

    /// Minimum wait duration required before [`Self::wait`] sleeps.
    #[must_use]
    pub fn min_wait(&self) -> Duration {
        self.min_wait
    }

    /// Reserves `bytes` at `now` and returns how long the caller must wait before sending.
    pub fn reserve(&self, bytes: usize, now: Instant) -> Duration {
        if bytes == 0 || !self.rate_bytes_per_sec.is_finite() || self.rate_bytes_per_sec <= 0.0 {
            return Duration::ZERO;
        }
        let cost = duration_for_bytes(bytes, self.rate_bytes_per_sec);
        let mut free_at = self
            .free_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let base = free_at.filter(|&cursor| cursor > now).unwrap_or(now);
        let wait = base.saturating_duration_since(now);
        *free_at = Some(base.checked_add(cost).unwrap_or(base));
        wait
    }

    /// Reserves `bytes` at the current instant and waits until allowed or `cancel` fires.
    #[must_use]
    pub fn wait(&self, cancel: &SendCancel, bytes: usize) -> WaitOutcome {
        self.wait_at(cancel, bytes, Instant::now())
    }

    /// Reserves `bytes` at `now` and waits until allowed or `cancel` fires.
    ///
    /// If `cancel` is already triggered, returns [`WaitOutcome::Cancelled`] without
    /// consuming pacer budget.
    #[must_use]
    pub fn wait_at(&self, cancel: &SendCancel, bytes: usize, now: Instant) -> WaitOutcome {
        if cancel.is_cancelled() {
            return WaitOutcome::Cancelled;
        }
        let wait = self.reserve(bytes, now);
        if wait < self.min_wait {
            return WaitOutcome::Immediate;
        }
        if cancel.wait_timeout(wait) {
            WaitOutcome::Cancelled
        } else {
            WaitOutcome::Completed
        }
    }
}

fn duration_for_bytes(bytes: usize, rate_bytes_per_sec: f64) -> Duration {
    let secs = bytes as f64 / rate_bytes_per_sec;
    Duration::try_from_secs_f64(secs).unwrap_or(Duration::MAX)
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn reserve_paces_burst_sequentially() {
        let pace = SendPace::new(1000.0); // 1 byte / ms
        let t0 = Instant::now();

        // First sender gets an immediate slot and advances the cursor by 50ms.
        assert_eq!(pace.reserve(50, t0), Duration::ZERO);
        // Second sender at the same instant waits 50ms and advances by 30ms.
        assert_eq!(pace.reserve(30, t0), Duration::from_millis(50));
        // Third sender at t0 + 20ms waits 60ms (80ms - 20ms).
        assert_eq!(
            pace.reserve(20, t0 + Duration::from_millis(20)),
            Duration::from_millis(60)
        );
        // Once the cursor is in the past, the next burst starts immediately.
        assert_eq!(
            pace.reserve(10, t0 + Duration::from_millis(250)),
            Duration::ZERO
        );
    }

    #[test]
    fn reserve_handles_zero_bytes_and_disabled_rates() {
        let t0 = Instant::now();
        let active = SendPace::new(1024.0);
        assert_eq!(active.reserve(0, t0), Duration::ZERO);

        for rate in [0.0, -500.0, f64::NAN, f64::INFINITY] {
            let disabled = SendPace::new(rate);
            assert_eq!(disabled.reserve(DEFAULT_SLICE_BYTES, t0), Duration::ZERO);
            assert_eq!(disabled.reserve(DEFAULT_SLICE_BYTES, t0), Duration::ZERO);
        }
    }

    #[test]
    fn wait_returns_immediate_below_min_wait() {
        let pace = SendPace::with_min_wait(10_000.0, Duration::from_millis(5));
        let cancel = SendCancel::new();
        let t0 = Instant::now();

        // First call reserves 3ms (wait == 0ms < 5ms).
        assert_eq!(pace.wait_at(&cancel, 30, t0), WaitOutcome::Immediate);
        // Second call waits 3ms (< 5ms threshold), so it still returns immediately.
        assert_eq!(pace.wait_at(&cancel, 30, t0), WaitOutcome::Immediate);
        // Third call waits 6ms (>= 5ms threshold) and completes normally.
        assert_eq!(pace.wait_at(&cancel, 10, t0), WaitOutcome::Completed);
    }

    #[test]
    fn wait_returns_cancelled_immediately_when_pre_cancelled() {
        let pace = SendPace::new(100.0);
        let cancel = SendCancel::new();
        cancel.cancel();
        let t0 = Instant::now();

        assert_eq!(pace.wait_at(&cancel, 5000, t0), WaitOutcome::Cancelled);
        // Pre-cancelled call must not consume budget for active callers.
        let active = SendCancel::new();
        assert_eq!(pace.wait_at(&active, 100, t0), WaitOutcome::Immediate);
    }

    #[test]
    fn wait_wakes_promptly_on_cancel() {
        let pace = SendPace::with_min_wait(100.0, Duration::from_millis(1));
        let cancel = SendCancel::new();
        let t0 = Instant::now();

        // Advance cursor by 10 seconds so a blocking wait would stall without cancel.
        assert_eq!(pace.reserve(1000, t0), Duration::ZERO);

        let cancel_clone = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            cancel_clone.cancel();
        });

        let started = Instant::now();
        let outcome = pace.wait_at(&cancel, 100, t0);
        let elapsed = started.elapsed();

        assert!(canceller.join().is_ok());
        assert_eq!(outcome, WaitOutcome::Cancelled);
        assert!(
            elapsed < Duration::from_secs(1),
            "expected prompt cancellation wakeup, got {elapsed:?}"
        );
    }

    #[test]
    fn reserve_handles_large_burst_without_panic() {
        let pace = SendPace::new(f64::MIN_POSITIVE);
        let t0 = Instant::now();
        assert_eq!(pace.reserve(usize::MAX, t0), Duration::ZERO);
        assert_eq!(pace.reserve(1, t0), Duration::ZERO);
    }
}
