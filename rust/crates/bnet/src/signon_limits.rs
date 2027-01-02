//! Sliding-window rate limiting, in-flight caps, and exponential backoff for sign-on.
//!
//! Provenance: adapted from OpenWatch Snapshot License 1.0, commit `45b5c2ce`
//! (`internal/signon/limits.go`).
//!
//! Unknown account names are counted identically to known ones so refusal
//! behavior and backoff timings never leak account existence.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Maximum distinct counter keys held across starts, failures, and lockouts.
pub const MAX_KEYS: usize = 4096;

/// Worst-case keys a failed proof may add (failure + lockout for source and account).
const RESERVE: usize = 4;

/// Source lockout multiplier over account lockout threshold so NAT/tunnel peers
/// do not lock out unrelated players after one account's failures.
pub const SOURCE_FAILURE_SHARE: usize = 5;

pub const DEFAULT_WINDOW: Duration = Duration::from_secs(60);
pub const DEFAULT_STARTS_PER_SOURCE: usize = 10;
pub const DEFAULT_STARTS_PER_ACCOUNT: usize = 10;
pub const DEFAULT_IN_PROGRESS_PER_SOURCE: usize = 4;
pub const DEFAULT_FAILURES_TO_LOCK: usize = 5;
pub const DEFAULT_LOCKOUT: Duration = Duration::from_secs(5 * 60);
pub const BASE_FAILURE_DELAY: Duration = Duration::from_millis(250);
pub const MAX_FAILURE_DELAY: Duration = Duration::from_secs(4);

type ClockFn = Box<dyn Fn() -> Instant + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitsConfig {
    pub window: Duration,
    pub starts_per_source: usize,
    pub starts_per_account: usize,
    pub in_progress_per_source: usize,
    pub failures_to_lock: usize,
    pub lockout: Duration,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            window: DEFAULT_WINDOW,
            starts_per_source: DEFAULT_STARTS_PER_SOURCE,
            starts_per_account: DEFAULT_STARTS_PER_ACCOUNT,
            in_progress_per_source: DEFAULT_IN_PROGRESS_PER_SOURCE,
            failures_to_lock: DEFAULT_FAILURES_TO_LOCK,
            lockout: DEFAULT_LOCKOUT,
        }
    }
}

/// Internal reason a sign-on attempt was refused by the limiter.
///
/// Do not expose whether refusal was account-specific to unauthenticated clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalReason {
    SourceLocked,
    AccountLocked,
    TooManyInProgress,
    TooManySourceStarts,
    TooManyAccountStarts,
    CountersFull,
}

impl fmt::Display for RefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceLocked => f.write_str("source is locked out"),
            Self::AccountLocked => f.write_str("account is locked out"),
            Self::TooManyInProgress => f.write_str("too many sign-ins in progress from source"),
            Self::TooManySourceStarts => f.write_str("too many sign-ins from source"),
            Self::TooManyAccountStarts => f.write_str("too many sign-ins for account"),
            Self::CountersFull => f.write_str("sign-on rate-limit counters are full"),
        }
    }
}

/// RAII permit released when an in-flight sign-on exchange completes.
pub struct StartPermit<'a> {
    limits: &'a SignonLimits,
    source: String,
}

impl Drop for StartPermit<'_> {
    fn drop(&mut self) {
        self.limits.done(&self.source);
    }
}

struct State {
    starts: HashMap<String, Vec<Instant>>,
    failures: HashMap<String, Vec<Instant>>,
    locked: HashMap<String, Instant>,
    running: HashMap<String, usize>,
    in_flight: usize,
}

/// Thread-safe sliding-window rate limiter and lockout tracker for sign-on.
pub struct SignonLimits {
    cfg: LimitsConfig,
    clock: ClockFn,
    state: Mutex<State>,
}

impl Default for SignonLimits {
    fn default() -> Self {
        Self::new(LimitsConfig::default())
    }
}

impl fmt::Debug for SignonLimits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.lock_state();
        f.debug_struct("SignonLimits")
            .field("starts_keys", &state.starts.len())
            .field("failure_keys", &state.failures.len())
            .field("locked_keys", &state.locked.len())
            .field("in_flight", &state.in_flight)
            .finish()
    }
}

impl SignonLimits {
    pub fn new(cfg: LimitsConfig) -> Self {
        Self::with_clock(cfg, Box::new(Instant::now))
    }

    pub fn with_clock(cfg: LimitsConfig, clock: ClockFn) -> Self {
        let normalized = LimitsConfig {
            window: if cfg.window.is_zero() {
                DEFAULT_WINDOW
            } else {
                cfg.window
            },
            starts_per_source: cfg.starts_per_source.max(1),
            starts_per_account: cfg.starts_per_account.max(1),
            in_progress_per_source: cfg.in_progress_per_source.max(1),
            failures_to_lock: cfg.failures_to_lock.max(1),
            lockout: if cfg.lockout.is_zero() {
                DEFAULT_LOCKOUT
            } else {
                cfg.lockout
            },
        };
        Self {
            cfg: normalized,
            clock,
            state: Mutex::new(State {
                starts: HashMap::new(),
                failures: HashMap::new(),
                locked: HashMap::new(),
                running: HashMap::new(),
                in_flight: 0,
            }),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Admit one sign-on exchange for `(source, account)`.
    ///
    /// Source limits are checked before account limits so a flooded source
    /// cannot populate arbitrary account keys in the counter maps.
    pub fn try_start(&self, source: &str, account: &str) -> Result<StartPermit<'_>, RefusalReason> {
        let mut state = self.lock_state();
        let now = (self.clock)();
        sweep(&mut state, now, self.cfg.window);

        let source_key = format!("s {source}");
        let account_key = format!("a {account}");

        if is_locked(&mut state.locked, &source_key, now) {
            return Err(RefusalReason::SourceLocked);
        }
        if state.running.get(source).copied().unwrap_or(0) >= self.cfg.in_progress_per_source {
            return Err(RefusalReason::TooManyInProgress);
        }
        if !has_room(&state) {
            return Err(RefusalReason::CountersFull);
        }

        let source_recent_len =
            prune_and_count(&mut state.starts, &source_key, now, self.cfg.window);
        push_capped(
            &mut state.starts,
            source_key,
            now,
            self.cfg.starts_per_source + 1,
        );
        if source_recent_len >= self.cfg.starts_per_source {
            return Err(RefusalReason::TooManySourceStarts);
        }

        if is_locked(&mut state.locked, &account_key, now) {
            return Err(RefusalReason::AccountLocked);
        }
        let account_recent_len =
            prune_and_count(&mut state.starts, &account_key, now, self.cfg.window);
        push_capped(
            &mut state.starts,
            account_key,
            now,
            self.cfg.starts_per_account + 1,
        );
        if account_recent_len >= self.cfg.starts_per_account {
            return Err(RefusalReason::TooManyAccountStarts);
        }

        *state.running.entry(source.to_owned()).or_insert(0) += 1;
        state.in_flight += 1;
        Ok(StartPermit {
            limits: self,
            source: source.to_owned(),
        })
    }

    /// Release one in-flight exchange slot for `source`.
    pub fn done(&self, source: &str) {
        let mut state = self.lock_state();
        let Some(count) = state.running.get_mut(source) else {
            return;
        };
        if *count == 0 {
            state.running.remove(source);
            return;
        }
        *count -= 1;
        let remove = *count == 0;
        if remove {
            state.running.remove(source);
        }
        state.in_flight = state.in_flight.saturating_sub(1);
    }

    /// Record a failed proof or signup code for `(source, account)` and return
    /// the worst in-window failure count across the two keys.
    pub fn record_failure(&self, source: &str, account: &str) -> usize {
        let mut state = self.lock_state();
        let now = (self.clock)();
        let mut worst = 0usize;
        let targets = [
            (
                format!("s {source}"),
                self.cfg
                    .failures_to_lock
                    .saturating_mul(SOURCE_FAILURE_SHARE),
            ),
            (format!("a {account}"), self.cfg.failures_to_lock),
        ];
        for (key, limit) in targets {
            prune_and_count(&mut state.failures, &key, now, self.cfg.window);
            let len = push_capped(
                &mut state.failures,
                key.clone(),
                now,
                limit.saturating_add(1),
            );
            if len >= limit {
                state.locked.insert(key, now + self.cfg.lockout);
            }
            worst = worst.max(len);
        }
        worst
    }

    /// Clear recorded failures for `account` after a successful proof.
    pub fn record_success(&self, account: &str) {
        let mut state = self.lock_state();
        state.failures.remove(&format!("a {account}"));
    }
}

/// Exponential backoff delay for a failed sign-on proof.
///
/// Starts at 250 ms after the first failure, doubles on each subsequent
/// failure in the window, and caps at 4 s.
pub fn failure_delay(failures: usize) -> Duration {
    let mut delay = BASE_FAILURE_DELAY;
    let mut step = 1usize;
    while step < failures && delay < MAX_FAILURE_DELAY {
        delay = delay.saturating_mul(2).min(MAX_FAILURE_DELAY);
        step += 1;
    }
    delay.min(MAX_FAILURE_DELAY)
}

fn has_room(state: &State) -> bool {
    let total_keys = state.starts.len() + state.failures.len() + state.locked.len();
    let reserve_needed = 2 + RESERVE.saturating_mul(state.in_flight + 1);
    total_keys.saturating_add(reserve_needed) <= MAX_KEYS
}

fn is_locked(locked: &mut HashMap<String, Instant>, key: &str, now: Instant) -> bool {
    let Some(&until) = locked.get(key) else {
        return false;
    };
    if now >= until {
        locked.remove(key);
        return false;
    }
    true
}

fn prune_and_count(
    map: &mut HashMap<String, Vec<Instant>>,
    key: &str,
    now: Instant,
    window: Duration,
) -> usize {
    let Some(times) = map.get_mut(key) else {
        return 0;
    };
    times.retain(|&t| now.saturating_duration_since(t) < window);
    if times.is_empty() {
        map.remove(key);
        return 0;
    }
    times.len()
}

fn push_capped(
    map: &mut HashMap<String, Vec<Instant>>,
    key: String,
    now: Instant,
    cap: usize,
) -> usize {
    let times = map.entry(key).or_default();
    times.push(now);
    if times.len() > cap {
        let drop_count = times.len() - cap;
        times.drain(0..drop_count);
    }
    times.len()
}

fn sweep(state: &mut State, now: Instant, window: Duration) {
    if has_room(state) {
        return;
    }
    state.starts.retain(|_, times| {
        times.retain(|&t| now.saturating_duration_since(t) < window);
        !times.is_empty()
    });
    state.failures.retain(|_, times| {
        times.retain(|&t| now.saturating_duration_since(t) < window);
        !times.is_empty()
    });
    state.locked.retain(|_, &mut until| now < until);

    while !has_room(state) && !state.starts.is_empty() {
        evict_oldest(&mut state.starts);
    }
    while !has_room(state) && !state.failures.is_empty() {
        evict_oldest(&mut state.failures);
    }
    while !has_room(state) && state.locked.len() > MAX_KEYS / 2 {
        let soonest = state
            .locked
            .iter()
            .min_by_key(|&(_, until)| *until)
            .map(|(k, _)| k.clone());
        let Some(key) = soonest else {
            break;
        };
        state.locked.remove(&key);
    }
}

fn evict_oldest(map: &mut HashMap<String, Vec<Instant>>) {
    let oldest = map
        .iter()
        .min_by_key(|&(_, times)| times.last().copied())
        .map(|(k, _)| k.clone());
    if let Some(key) = oldest {
        map.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    fn fake_clock() -> (Arc<StdMutex<Instant>>, ClockFn) {
        let now = Arc::new(StdMutex::new(Instant::now()));
        let reader = Arc::clone(&now);
        let clock = Box::new(move || *reader.lock().unwrap());
        (now, clock)
    }

    #[test]
    fn failure_delay_doubles_and_caps() {
        assert_eq!(failure_delay(0), Duration::from_millis(250));
        assert_eq!(failure_delay(1), Duration::from_millis(250));
        assert_eq!(failure_delay(2), Duration::from_millis(500));
        assert_eq!(failure_delay(3), Duration::from_millis(1000));
        assert_eq!(failure_delay(4), Duration::from_millis(2000));
        assert_eq!(failure_delay(5), Duration::from_millis(4000));
        assert_eq!(failure_delay(10), Duration::from_millis(4000));
    }

    #[test]
    fn account_lockout_and_backoff_increment_and_expire() {
        let (now, clock) = fake_clock();
        let limits = SignonLimits::with_clock(
            LimitsConfig {
                window: Duration::from_secs(60),
                starts_per_source: 20,
                starts_per_account: 20,
                in_progress_per_source: 4,
                failures_to_lock: 3,
                lockout: Duration::from_secs(120),
            },
            clock,
        );

        assert_eq!(limits.record_failure("10.0.0.1", "ghost"), 1);
        assert_eq!(failure_delay(1), Duration::from_millis(250));
        assert_eq!(limits.record_failure("10.0.0.1", "ghost"), 2);
        assert_eq!(failure_delay(2), Duration::from_millis(500));
        assert_eq!(limits.record_failure("10.0.0.1", "ghost"), 3);
        assert_eq!(failure_delay(3), Duration::from_millis(1000));

        assert_eq!(
            limits.try_start("10.0.0.1", "ghost").err(),
            Some(RefusalReason::AccountLocked)
        );
        // Source is not locked yet (threshold is failures_to_lock * SOURCE_FAILURE_SHARE).
        let permit = limits.try_start("10.0.0.1", "other").unwrap();
        drop(permit);

        // Lockout expires after configured duration.
        *now.lock().unwrap() += Duration::from_secs(120);
        let permit = limits.try_start("10.0.0.1", "ghost").unwrap();
        drop(permit);
    }

    #[test]
    fn in_progress_cap_and_source_rate_limit_enforced() {
        let (_now, clock) = fake_clock();
        let limits = SignonLimits::with_clock(
            LimitsConfig {
                window: Duration::from_secs(60),
                starts_per_source: 3,
                starts_per_account: 10,
                in_progress_per_source: 2,
                failures_to_lock: 5,
                lockout: Duration::from_secs(60),
            },
            clock,
        );

        let p1 = limits.try_start("10.0.0.2", "alice").unwrap();
        let p2 = limits.try_start("10.0.0.2", "bob").unwrap();
        assert_eq!(
            limits.try_start("10.0.0.2", "carol").err(),
            Some(RefusalReason::TooManyInProgress)
        );
        drop(p1);
        let p3 = limits.try_start("10.0.0.2", "carol").unwrap();
        drop(p2);
        drop(p3);
        assert_eq!(
            limits.try_start("10.0.0.2", "dave").err(),
            Some(RefusalReason::TooManySourceStarts)
        );
    }

    #[test]
    fn success_clears_account_failures() {
        let (_now, clock) = fake_clock();
        let limits = SignonLimits::with_clock(
            LimitsConfig {
                failures_to_lock: 3,
                ..LimitsConfig::default()
            },
            clock,
        );
        assert_eq!(limits.record_failure("10.0.0.3", "alice"), 1);
        assert_eq!(limits.record_failure("10.0.0.3", "alice"), 2);
        limits.record_success("alice");
        // Source still holds its 2 previous failures, so worst is 3, while
        // the account bucket restarted from 1 and remains unlocked.
        assert_eq!(limits.record_failure("10.0.0.3", "alice"), 3);
        assert!(limits.try_start("10.0.0.3", "alice").is_ok());
    }
}
