//! Bounded local replay sharing store and lookup rate limiter.
//!
//! Strictly separate from Workshop/custom share codes (`accounts::share_codes`,
//! CMP-B08) and career statistics (CMP-R11).
//!
//! Provenance: share code alphabet, lookalike folding, lookup rate-limiter
//! windows, and key-table bounds are adapted from OpenWatch
//! `internal/replays/codes.go` and `internal/replays/store.go`
//! (`LicenseRef-OpenWatch-Snapshot-1.0`, commit `45b5c2ce`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fmt;
use std::io;

use serde::{Deserialize, Serialize};

/// Number of characters in a replay share code accepted by the Import UI box.
pub const SHARE_CODE_LENGTH: usize = 6;

/// Unambiguous share code alphabet (30 symbols).
///
/// Omits `0`/`O`, `1`/`I`/`L` (folded by client input normalization), and `Q`
/// (visually close to `G` in the client UI font) so lookalike folding cannot
/// cause two generated codes to collide.
pub const SHARE_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPRSTUVWXYZ23456789";

/// Default maximum number of active entries held by [`ReplayStore`].
pub const MAX_REPLAY_ENTRIES: usize = 4096;

/// Maximum share code lookups allowed per key in a one-minute window.
pub const MAX_LOOKUPS_PER_MINUTE: usize = 10;

/// Maximum unknown-code misses allowed per key in a one-hour window before blocking.
pub const MAX_MISSES_PER_HOUR: usize = 20;

/// Maximum distinct rate-limiter keys tracked simultaneously per table.
pub const MAX_LOOKUP_KEYS: usize = 4096;

/// Length of the per-minute lookup rate-limit window, in seconds.
pub const MINUTE_SECS: u64 = 60;

/// Length of the miss window and post-miss block duration, in seconds.
pub const HOUR_SECS: u64 = 3600;

const MAX_CODE_GENERATION_ATTEMPTS: usize = 100;

/// Normalize a typed share code to trimmed ASCII uppercase.
pub fn normalize_share_code(code: &str) -> String {
    code.trim().to_ascii_uppercase()
}

/// Compute the store lookup key by folding lookalike characters onto the
/// canonical symbols omitted from [`SHARE_CODE_ALPHABET`].
///
/// Folding matches OpenWatch `codeKey`: `Q -> G`, `O`/`0 -> D`, `I`/`1 -> L`.
pub fn share_code_key(code: &str) -> String {
    let normalized = normalize_share_code(code);
    let mut out = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        let mapped = match ch {
            'Q' => 'G',
            'O' | '0' => 'D',
            'I' | '1' => 'L',
            other => other,
        };
        out.push(mapped);
    }
    out
}

/// Return `true` when `key` has the expected length and only ASCII alphanumerics.
pub fn is_valid_share_code_key(key: &str) -> bool {
    key.len() == SHARE_CODE_LENGTH && key.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Generate a uniform random share code from [`SHARE_CODE_ALPHABET`] using
/// rejection sampling to avoid modulo bias.
pub fn generate_share_code() -> io::Result<String> {
    let alphabet_len = SHARE_CODE_ALPHABET.len();
    let limit = 256 - (256 % alphabet_len);
    let mut out = Vec::with_capacity(SHARE_CODE_LENGTH);
    let mut buf = [0u8; 16];
    while out.len() < SHARE_CODE_LENGTH {
        getrandom::fill(&mut buf)
            .map_err(|err| io::Error::other(format!("replay share code RNG failed: {err}")))?;
        for byte in buf {
            if usize::from(byte) < limit && out.len() < SHARE_CODE_LENGTH {
                out.push(SHARE_CODE_ALPHABET[usize::from(byte) % alphabet_len]);
            }
        }
    }
    String::from_utf8(out).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// Reason a lookup was throttled by [`ReplayLookupLimiter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThrottleReason {
    /// Key exceeded [`MAX_LOOKUPS_PER_MINUTE`] lookups in the current minute window.
    RateLimitExceeded { key: String },
    /// Key is blocked until `until_secs` after exceeding [`MAX_MISSES_PER_HOUR`].
    BlockedAfterMisses { key: String, until_secs: u64 },
    /// Rate-limiter key table is full of open windows; new keys are refused so
    /// a key flood cannot evict existing counts or blocks.
    TableFull,
}

impl fmt::Display for ThrottleReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimitExceeded { key } => {
                write!(f, "lookup rate limit exceeded for {key}")
            }
            Self::BlockedAfterMisses { key, until_secs } => {
                write!(f, "{key} blocked after too many misses until {until_secs}")
            }
            Self::TableFull => f.write_str("lookup rate-limiter table is full"),
        }
    }
}

impl Error for ThrottleReason {}

/// Errors returned by [`ReplayStore`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayError {
    NotFound,
    AlreadyExists,
    CodeCollision,
    InvalidCode,
    InvalidExpiry,
    Expired,
    Revoked,
    Unauthorized,
    StoreFull,
    Throttled(ThrottleReason),
    Io(String),
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("replay not found"),
            Self::AlreadyExists => f.write_str("replay already exists"),
            Self::CodeCollision => f.write_str("share code already assigned"),
            Self::InvalidCode => f.write_str("invalid replay share code"),
            Self::InvalidExpiry => f.write_str("replay expiry must be after creation time"),
            Self::Expired => f.write_str("replay share has expired"),
            Self::Revoked => f.write_str("replay share has been revoked"),
            Self::Unauthorized => f.write_str("caller is not authorized for this replay"),
            Self::StoreFull => f.write_str("replay store is at capacity"),
            Self::Throttled(reason) => write!(f, "{reason}"),
            Self::Io(message) => write!(f, "replay store I/O error: {message}"),
        }
    }
}

impl Error for ReplayError {}

impl From<ThrottleReason> for ReplayError {
    fn from(reason: ThrottleReason) -> Self {
        Self::Throttled(reason)
    }
}

#[derive(Debug, Clone, Copy)]
struct WindowCounter {
    start_secs: u64,
    count: usize,
}

/// Deterministic per-key lookup rate limiter and miss blocker.
#[derive(Debug, Clone)]
pub struct ReplayLookupLimiter {
    max_lookups_per_minute: usize,
    max_misses_per_hour: usize,
    max_keys: usize,
    tries: HashMap<String, WindowCounter>,
    misses: HashMap<String, WindowCounter>,
    blocked_until: HashMap<String, u64>,
}

impl Default for ReplayLookupLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayLookupLimiter {
    /// Construct a limiter using the default bounds (`10/min`, `20 misses/hr`, `4096` keys).
    pub fn new() -> Self {
        Self::with_limits(MAX_LOOKUPS_PER_MINUTE, MAX_MISSES_PER_HOUR, MAX_LOOKUP_KEYS)
    }

    /// Construct a limiter with explicit bounds.
    pub fn with_limits(
        max_lookups_per_minute: usize,
        max_misses_per_hour: usize,
        max_keys: usize,
    ) -> Self {
        Self {
            max_lookups_per_minute,
            max_misses_per_hour,
            max_keys,
            tries: HashMap::new(),
            misses: HashMap::new(),
            blocked_until: HashMap::new(),
        }
    }

    /// Check active blocks, count one lookup for each key in `keys`, and
    /// refuse deterministically if any key is blocked, rate-limited, or cannot
    /// fit in a full table.
    pub fn check_and_record_lookup(
        &mut self,
        keys: &[String],
        now_secs: u64,
    ) -> Result<(), ThrottleReason> {
        for key in keys {
            if let Some(&until_secs) = self.blocked_until.get(key) {
                if now_secs < until_secs {
                    return Err(ThrottleReason::BlockedAfterMisses {
                        key: key.clone(),
                        until_secs,
                    });
                }
                self.blocked_until.remove(key);
            }
        }

        let mut first_exceeded: Option<ThrottleReason> = None;
        for key in keys {
            match count_window(&mut self.tries, key, now_secs, MINUTE_SECS, self.max_keys) {
                None => {
                    if first_exceeded.is_none() {
                        first_exceeded = Some(ThrottleReason::TableFull);
                    }
                }
                Some(count) => {
                    if count > self.max_lookups_per_minute && first_exceeded.is_none() {
                        first_exceeded =
                            Some(ThrottleReason::RateLimitExceeded { key: key.clone() });
                    }
                }
            }
        }

        match first_exceeded {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    /// Record an unknown-code miss against each key in `keys`.
    ///
    /// A key whose misses exceed `max_misses_per_hour` within the current hour
    /// window is blocked for [`HOUR_SECS`]. Returns the keys newly blocked.
    pub fn record_miss(&mut self, keys: &[String], now_secs: u64) -> Vec<String> {
        let mut newly_blocked = Vec::new();
        for key in keys {
            let Some(count) =
                count_window(&mut self.misses, key, now_secs, HOUR_SECS, self.max_keys)
            else {
                continue;
            };
            if count > self.max_misses_per_hour {
                let already_blocked = self.blocked_until.contains_key(key);
                if !already_blocked && !self.room_for_block(now_secs) {
                    continue;
                }
                if !already_blocked {
                    newly_blocked.push(key.clone());
                }
                self.blocked_until
                    .insert(key.clone(), now_secs.saturating_add(HOUR_SECS));
            }
        }
        newly_blocked
    }

    /// Current table sizes `(tries, misses, blocked)`.
    pub fn table_sizes(&self) -> (usize, usize, usize) {
        (
            self.tries.len(),
            self.misses.len(),
            self.blocked_until.len(),
        )
    }

    fn room_for_block(&mut self, now_secs: u64) -> bool {
        if self.blocked_until.len() < self.max_keys {
            return true;
        }
        self.blocked_until.retain(|_, until| now_secs < *until);
        self.blocked_until.len() < self.max_keys
    }
}

/// Increment `key`'s window counter of length `window_secs`.
///
/// Returns `None` when the table is full of still-open windows so a flood of
/// new keys can never wipe existing counters.
fn count_window(
    table: &mut HashMap<String, WindowCounter>,
    key: &str,
    now_secs: u64,
    window_secs: u64,
    max_keys: usize,
) -> Option<usize> {
    if let Some(window) = table.get_mut(key) {
        if now_secs.saturating_sub(window.start_secs) >= window_secs {
            window.start_secs = now_secs;
            window.count = 1;
        } else {
            window.count = window.count.saturating_add(1);
        }
        return Some(window.count);
    }

    if table.len() >= max_keys {
        table.retain(|_, old| now_secs.saturating_sub(old.start_secs) < window_secs);
        if table.len() >= max_keys {
            return None;
        }
    }

    table.insert(
        key.to_owned(),
        WindowCounter {
            start_secs: now_secs,
            count: 1,
        },
    );
    Some(1)
}

/// A single replay share entry stored by [`ReplayStore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayEntry {
    pub replay_id: u64,
    pub owner_account_lo: u64,
    pub code: String,
    pub payload_locator: String,
    pub created_at_secs: u64,
    pub expires_at_secs: u64,
    pub revoked: bool,
    pub imported_by: BTreeSet<u64>,
}

impl ReplayEntry {
    /// Return `true` if the share has expired at `now_secs`.
    pub fn is_expired(&self, now_secs: u64) -> bool {
        now_secs >= self.expires_at_secs
    }

    /// Return `true` if `account_lo` owns the replay or imported it via share code.
    pub fn can_open(&self, account_lo: u64) -> bool {
        self.owner_account_lo == account_lo || self.imported_by.contains(&account_lo)
    }
}

/// Bounded in-memory local replay sharing store with owner checks, expiry,
/// revocation, lookalike-normalized share codes, and integrated lookup throttling.
#[derive(Debug, Clone)]
pub struct ReplayStore {
    max_entries: usize,
    entries: BTreeMap<u64, ReplayEntry>,
    codes: HashMap<String, u64>,
    limiter: ReplayLookupLimiter,
}

impl Default for ReplayStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayStore {
    /// Create a store capped at [`MAX_REPLAY_ENTRIES`] with default lookup limits.
    pub fn new() -> Self {
        Self::with_capacity(MAX_REPLAY_ENTRIES, ReplayLookupLimiter::new())
    }

    /// Create a store with an explicit entry cap and lookup limiter.
    pub fn with_capacity(max_entries: usize, limiter: ReplayLookupLimiter) -> Self {
        Self {
            max_entries,
            entries: BTreeMap::new(),
            codes: HashMap::new(),
            limiter,
        }
    }

    /// Number of currently stored entries (including not-yet-pruned expired entries).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return `true` if the store holds no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Configured maximum number of active entries.
    pub fn capacity(&self) -> usize {
        self.max_entries
    }

    /// Borrow the lookup rate limiter.
    pub fn limiter(&self) -> &ReplayLookupLimiter {
        &self.limiter
    }

    /// Publish a replay owned by `owner_account_lo` with a freshly generated
    /// unambiguous share code and a bounded expiry (`created_at_secs + ttl_secs`).
    pub fn publish(
        &mut self,
        replay_id: u64,
        owner_account_lo: u64,
        payload_locator: String,
        created_at_secs: u64,
        ttl_secs: u64,
    ) -> Result<ReplayEntry, ReplayError> {
        self.ensure_slot(replay_id, created_at_secs, ttl_secs)?;
        for _ in 0..MAX_CODE_GENERATION_ATTEMPTS {
            let code = generate_share_code().map_err(|err| ReplayError::Io(err.to_string()))?;
            let key = share_code_key(&code);
            if self.codes.contains_key(&key) {
                continue;
            }
            return Ok(self.insert_entry(
                replay_id,
                owner_account_lo,
                code,
                key,
                payload_locator,
                created_at_secs,
                ttl_secs,
            ));
        }
        Err(ReplayError::StoreFull)
    }

    /// Publish a replay using an explicit caller-supplied share code.
    ///
    /// The code is normalized via [`share_code_key`] and rejected if invalid or
    /// colliding with an existing entry's normalized key.
    pub fn publish_with_code(
        &mut self,
        replay_id: u64,
        owner_account_lo: u64,
        raw_code: &str,
        payload_locator: String,
        created_at_secs: u64,
        ttl_secs: u64,
    ) -> Result<ReplayEntry, ReplayError> {
        let code = normalize_share_code(raw_code);
        let key = share_code_key(&code);
        if !is_valid_share_code_key(&key) {
            return Err(ReplayError::InvalidCode);
        }
        self.ensure_slot(replay_id, created_at_secs, ttl_secs)?;
        if self.codes.contains_key(&key) {
            return Err(ReplayError::CodeCollision);
        }
        Ok(self.insert_entry(
            replay_id,
            owner_account_lo,
            code,
            key,
            payload_locator,
            created_at_secs,
            ttl_secs,
        ))
    }

    /// Resolve a replay by typed share code while enforcing lookup rate limits
    /// and miss blocking. On success, records `caller_account_lo` as an
    /// authorized viewer (importer).
    pub fn lookup_by_code(
        &mut self,
        raw_code: &str,
        caller_account_lo: u64,
        lookup_keys: &[String],
        now_secs: u64,
    ) -> Result<ReplayEntry, ReplayError> {
        self.limiter
            .check_and_record_lookup(lookup_keys, now_secs)?;
        let key = share_code_key(raw_code);
        if !is_valid_share_code_key(&key) {
            self.limiter.record_miss(lookup_keys, now_secs);
            return Err(ReplayError::NotFound);
        }
        let Some(&replay_id) = self.codes.get(&key) else {
            self.limiter.record_miss(lookup_keys, now_secs);
            return Err(ReplayError::NotFound);
        };
        let Some(entry) = self.entries.get_mut(&replay_id) else {
            self.codes.remove(&key);
            self.limiter.record_miss(lookup_keys, now_secs);
            return Err(ReplayError::NotFound);
        };
        if entry.revoked {
            return Err(ReplayError::Revoked);
        }
        if entry.is_expired(now_secs) {
            return Err(ReplayError::Expired);
        }
        entry.imported_by.insert(caller_account_lo);
        Ok(entry.clone())
    }

    /// Open a stored replay by ID for `caller_account_lo`.
    ///
    /// Fails explicitly if missing, revoked, expired, or if the caller is
    /// neither the owner nor an account that resolved the share code.
    pub fn open_replay(
        &self,
        replay_id: u64,
        caller_account_lo: u64,
        now_secs: u64,
    ) -> Result<&ReplayEntry, ReplayError> {
        let Some(entry) = self.entries.get(&replay_id) else {
            return Err(ReplayError::NotFound);
        };
        if entry.revoked {
            return Err(ReplayError::Revoked);
        }
        if entry.is_expired(now_secs) {
            return Err(ReplayError::Expired);
        }
        if !entry.can_open(caller_account_lo) {
            return Err(ReplayError::Unauthorized);
        }
        Ok(entry)
    }

    /// Revoke a replay share. Only the owning account may revoke.
    pub fn revoke(
        &mut self,
        replay_id: u64,
        caller_account_lo: u64,
        now_secs: u64,
    ) -> Result<(), ReplayError> {
        let Some(entry) = self.entries.get_mut(&replay_id) else {
            return Err(ReplayError::NotFound);
        };
        if entry.owner_account_lo != caller_account_lo {
            return Err(ReplayError::Unauthorized);
        }
        if entry.is_expired(now_secs) {
            return Err(ReplayError::Expired);
        }
        if entry.revoked {
            return Err(ReplayError::Revoked);
        }
        entry.revoked = true;
        Ok(())
    }

    /// Remove all expired entries as of `now_secs` and return how many were dropped.
    pub fn prune_expired(&mut self, now_secs: u64) -> usize {
        let expired: Vec<(u64, String)> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.is_expired(now_secs))
            .map(|(&id, entry)| (id, share_code_key(&entry.code)))
            .collect();
        for (id, key) in &expired {
            self.entries.remove(id);
            self.codes.remove(key);
        }
        expired.len()
    }

    fn ensure_slot(
        &mut self,
        replay_id: u64,
        created_at_secs: u64,
        ttl_secs: u64,
    ) -> Result<(), ReplayError> {
        if ttl_secs == 0 {
            return Err(ReplayError::InvalidExpiry);
        }
        if self.entries.contains_key(&replay_id) {
            return Err(ReplayError::AlreadyExists);
        }
        self.prune_expired(created_at_secs);
        if self.entries.len() >= self.max_entries {
            return Err(ReplayError::StoreFull);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_entry(
        &mut self,
        replay_id: u64,
        owner_account_lo: u64,
        code: String,
        key: String,
        payload_locator: String,
        created_at_secs: u64,
        ttl_secs: u64,
    ) -> ReplayEntry {
        let entry = ReplayEntry {
            replay_id,
            owner_account_lo,
            code,
            payload_locator,
            created_at_secs,
            expires_at_secs: created_at_secs.saturating_add(ttl_secs),
            revoked: false,
            imported_by: BTreeSet::new(),
        };
        self.codes.insert(key, replay_id);
        self.entries.insert(replay_id, entry.clone());
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_700_000_000;

    fn keys(account: u64, addr: &str) -> Vec<String> {
        vec![format!("account:{account}"), format!("address:{addr}")]
    }

    #[test]
    fn share_code_normalization_folds_lookalikes_without_collisions() {
        assert_eq!(normalize_share_code(" ab1o0q "), "AB1O0Q");
        assert_eq!(share_code_key("AB1O0Q"), share_code_key("ABLDDG"));
        assert_eq!(share_code_key("  abio0q "), "ABLDDG");

        // Every generated code uses only SHARE_CODE_ALPHABET and is unchanged by folding.
        for _ in 0..128 {
            let code = generate_share_code().unwrap();
            assert_eq!(code.len(), SHARE_CODE_LENGTH);
            assert!(code.bytes().all(|b| SHARE_CODE_ALPHABET.contains(&b)));
            assert_eq!(share_code_key(&code), code);
        }

        // Lookalike collisions are rejected when publishing explicitly.
        let mut store = ReplayStore::new();
        store
            .publish_with_code(1, 10, "AB1O0Q", "r1.bin".to_owned(), T0, 3600)
            .unwrap();
        assert_eq!(
            store.publish_with_code(2, 11, "ablddg", "r2.bin".to_owned(), T0, 3600),
            Err(ReplayError::CodeCollision)
        );
    }

    #[test]
    fn store_enforces_4096_cap_and_prunes_expired_entries() {
        let mut store = ReplayStore::new();
        assert_eq!(store.capacity(), MAX_REPLAY_ENTRIES);

        for i in 0..MAX_REPLAY_ENTRIES {
            store
                .publish(i as u64, 1, format!("r{i}.bin"), T0, 60)
                .unwrap();
        }
        assert_eq!(store.len(), MAX_REPLAY_ENTRIES);

        // At capacity with nothing expired, publishing fails explicitly.
        assert_eq!(
            store.publish(
                MAX_REPLAY_ENTRIES as u64,
                1,
                "overflow.bin".to_owned(),
                T0,
                60
            ),
            Err(ReplayError::StoreFull)
        );

        // Once previous entries expire, publishing prunes them and succeeds.
        let entry = store
            .publish(
                MAX_REPLAY_ENTRIES as u64,
                1,
                "after_expiry.bin".to_owned(),
                T0 + 60,
                120,
            )
            .unwrap();
        assert_eq!(entry.replay_id, MAX_REPLAY_ENTRIES as u64);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn lookups_exceeding_minute_and_hour_bounds_are_throttled() {
        let mut store = ReplayStore::new();
        let entry = store
            .publish(1, 10, "match_1.bin".to_owned(), T0, 86_400)
            .unwrap();
        let k = keys(20, "192.0.2.1");

        // 10 lookups within a minute succeed.
        for offset in 0..MAX_LOOKUPS_PER_MINUTE {
            let found = store
                .lookup_by_code(&entry.code, 20, &k, T0 + offset as u64)
                .unwrap();
            assert_eq!(found.replay_id, 1);
        }

        // 11th lookup in the same minute is rate-limited.
        assert_eq!(
            store.lookup_by_code(&entry.code, 20, &k, T0 + 20),
            Err(ReplayError::Throttled(ThrottleReason::RateLimitExceeded {
                key: "account:20".to_owned(),
            }))
        );

        // Next minute resets the per-minute window.
        assert!(
            store
                .lookup_by_code(&entry.code, 20, &k, T0 + MINUTE_SECS)
                .is_ok()
        );

        // Miss blocking: 20 misses allowed in an hour, 21st blocks for an hour.
        let mut limiter = ReplayLookupLimiter::new();
        for i in 0..MAX_MISSES_PER_HOUR {
            assert!(
                limiter
                    .record_miss(&k, T0 + i as u64 * MINUTE_SECS)
                    .is_empty()
            );
        }
        let blocked = limiter.record_miss(&k, T0 + 25 * MINUTE_SECS);
        assert_eq!(blocked, k);
        assert_eq!(
            limiter.check_and_record_lookup(&k, T0 + 30 * MINUTE_SECS),
            Err(ThrottleReason::BlockedAfterMisses {
                key: "account:20".to_owned(),
                until_secs: T0 + 25 * MINUTE_SECS + HOUR_SECS,
            })
        );

        // Block expires after one hour.
        assert!(
            limiter
                .check_and_record_lookup(&k, T0 + 25 * MINUTE_SECS + HOUR_SECS)
                .is_ok()
        );
    }

    #[test]
    fn key_flood_never_evicts_active_blocks() {
        let mut limiter = ReplayLookupLimiter::new();
        let target = vec!["address:192.0.2.9".to_owned()];
        for i in 0..=MAX_MISSES_PER_HOUR {
            limiter.record_miss(&target, T0 + i as u64);
        }
        for i in 0..(MAX_LOOKUP_KEYS + 10) {
            let k = vec![format!("flood:{i}")];
            if limiter.check_and_record_lookup(&k, T0 + 30).is_err() {
                assert!(i >= MAX_LOOKUP_KEYS - 1);
            }
            for _ in 0..=MAX_MISSES_PER_HOUR {
                limiter.record_miss(&k, T0 + 30);
            }
        }
        assert_eq!(
            limiter.check_and_record_lookup(&["flood:new".to_owned()], T0 + 31),
            Err(ThrottleReason::TableFull)
        );
        assert!(matches!(
            limiter.check_and_record_lookup(&target, T0 + 60),
            Err(ThrottleReason::BlockedAfterMisses { .. })
        ));
        let (tries, misses, blocked) = limiter.table_sizes();
        assert!(tries <= MAX_LOOKUP_KEYS);
        assert!(misses <= MAX_LOOKUP_KEYS);
        assert!(blocked <= MAX_LOOKUP_KEYS);
    }

    #[test]
    fn unauthorized_open_and_revoke_and_expiry_fail_explicitly() {
        let mut store = ReplayStore::new();
        let entry = store
            .publish(42, 100, "m42.bin".to_owned(), T0, 120)
            .unwrap();

        // Owner can open before expiry.
        assert!(store.open_replay(42, 100, T0 + 10).is_ok());

        // Stranger cannot open before importing via code.
        assert_eq!(
            store.open_replay(42, 200, T0 + 10),
            Err(ReplayError::Unauthorized)
        );

        // Stranger cannot revoke.
        assert_eq!(
            store.revoke(42, 200, T0 + 10),
            Err(ReplayError::Unauthorized)
        );

        // Lookup with lowercase/padded code authorizes account 200.
        let padded = format!("  {}  ", entry.code.to_ascii_lowercase());
        store
            .lookup_by_code(&padded, 200, &keys(200, "10.0.0.2"), T0 + 15)
            .unwrap();
        assert!(store.open_replay(42, 200, T0 + 20).is_ok());

        // Importer still cannot revoke.
        assert_eq!(
            store.revoke(42, 200, T0 + 20),
            Err(ReplayError::Unauthorized)
        );

        // Owner revokes; subsequent opens and lookups fail with Revoked.
        store.revoke(42, 100, T0 + 25).unwrap();
        assert_eq!(store.revoke(42, 100, T0 + 26), Err(ReplayError::Revoked));
        assert_eq!(
            store.open_replay(42, 100, T0 + 26),
            Err(ReplayError::Revoked)
        );
        assert_eq!(
            store.open_replay(42, 200, T0 + 26),
            Err(ReplayError::Revoked)
        );
        assert_eq!(
            store.lookup_by_code(&entry.code, 300, &keys(300, "10.0.0.3"), T0 + 26),
            Err(ReplayError::Revoked)
        );

        // Expired replay fails with Expired.
        let exp = store
            .publish(43, 100, "m43.bin".to_owned(), T0, 60)
            .unwrap();
        assert_eq!(
            store.open_replay(43, 100, T0 + 60),
            Err(ReplayError::Expired)
        );
        assert_eq!(
            store.lookup_by_code(&exp.code, 200, &keys(200, "10.0.0.4"), T0 + 60),
            Err(ReplayError::Expired)
        );
        assert_eq!(store.revoke(43, 100, T0 + 60), Err(ReplayError::Expired));
    }

    #[test]
    fn invalid_expiry_and_duplicate_id_are_rejected() {
        let mut store = ReplayStore::new();
        assert_eq!(
            store.publish(1, 10, "a.bin".to_owned(), T0, 0),
            Err(ReplayError::InvalidExpiry)
        );
        store.publish(1, 10, "a.bin".to_owned(), T0, 60).unwrap();
        assert_eq!(
            store.publish(1, 10, "b.bin".to_owned(), T0, 60),
            Err(ReplayError::AlreadyExists)
        );
        assert_eq!(
            store.publish_with_code(2, 10, "bad!", "c.bin".to_owned(), T0, 60),
            Err(ReplayError::InvalidCode)
        );
    }
}
