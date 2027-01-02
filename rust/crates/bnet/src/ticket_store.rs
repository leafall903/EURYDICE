//! Rotating login ticket store, session key verification, and strict
//! `ReferralInfo` attribute validation.
//!
//! Provenance: adapted from OpenWatch reference snapshot
//! (`LicenseRef-OpenWatch-Snapshot-1.0`):
//! - `internal/signin/signin.go` (TTL-bounded store, max capacity, per-account
//!   oldest-eviction, non-zero random CID retry, 4×64 referral keys + 64-byte
//!   session key, account revocation, stale cleanup, constant-time session key
//!   check)
//! - `internal/bnet/protocol/sanitize.go` (`ReadStrictReferral` exact 7-attr
//!   validation)
//!
//! Extended beyond OpenWatch with single-use replay tombstones (`AlreadyUsed`
//! until expiry), non-zero enforcement on all referral keys and session keys,
//! and strict `SocketAddrV4` validation for `hostv4`.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::io;
use std::net::SocketAddrV4;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const KEY_SIZE: usize = 64;
pub const REFERRAL_KEY_COUNT: usize = 4;
pub const DEFAULT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
pub const DEFAULT_MAX_TICKETS: usize = 16_384;
pub const DEFAULT_PER_ACCOUNT: usize = 8;
pub const MAX_REFERRAL_HOST_LEN: usize = 64;
pub const REFERRAL_ATTR_COUNT: usize = 7;
pub const REFERRAL_RESPONSE_TYPE: &str = "ReferralInfo";

const MAX_CID_ATTEMPTS: usize = 8;
const FRESH_FOR: Duration = Duration::from_secs(10 * 60);
const RAW_TICKET_BYTES: usize = 8 + REFERRAL_KEY_COUNT * KEY_SIZE + KEY_SIZE;
const LOCAL_EMAIL_DOMAIN: &str = "orpheus.local";

type ClockFn = Box<dyn Fn() -> Instant + Send + Sync>;
type RngFn = Box<dyn Fn(&mut [u8]) -> io::Result<()> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TicketError {
    EmptyAccount,
    StoreFull,
    RandomSource(String),
    RandomExhausted,
    UnknownTicket,
    Expired,
    AlreadyUsed,
    InvalidReferral(String),
}

impl fmt::Display for TicketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyAccount => f.write_str("ticket store: empty account name"),
            Self::StoreFull => f.write_str("ticket store: maximum live tickets reached"),
            Self::RandomSource(msg) => write!(f, "ticket store: random source error: {msg}"),
            Self::RandomExhausted => {
                f.write_str("ticket store: random source failed to produce unique non-zero ticket")
            }
            Self::UnknownTicket => f.write_str("ticket store: unknown ticket"),
            Self::Expired => f.write_str("ticket store: ticket expired"),
            Self::AlreadyUsed => f.write_str("ticket store: ticket already redeemed"),
            Self::InvalidReferral(msg) => write!(f, "invalid ReferralInfo: {msg}"),
        }
    }
}

impl Error for TicketError {}

#[derive(Debug, Clone, Copy)]
pub struct TicketConfig {
    pub ttl: Duration,
    pub max_tickets: usize,
    pub per_account: usize,
}

impl Default for TicketConfig {
    fn default() -> Self {
        Self {
            ttl: DEFAULT_TTL,
            max_tickets: DEFAULT_MAX_TICKETS,
            per_account: DEFAULT_PER_ACCOUNT,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedTicket {
    pub cid: u64,
    pub account: String,
    pub keys: [[u8; KEY_SIZE]; REFERRAL_KEY_COUNT],
    pub session_key: [u8; KEY_SIZE],
    pub referral_host: String,
    pub expires_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferralInfo {
    pub keys: [[u8; KEY_SIZE]; REFERRAL_KEY_COUNT],
    pub cid: u64,
    pub hostv4: SocketAddrV4,
}

impl ReferralInfo {
    pub fn from_ticket(
        ticket: &IssuedTicket,
        fallback_host: SocketAddrV4,
    ) -> Result<Self, TicketError> {
        let hostv4 = if ticket.referral_host.is_empty() {
            fallback_host
        } else {
            ticket.referral_host.parse::<SocketAddrV4>().map_err(|_| {
                TicketError::InvalidReferral("hostv4 is not a valid IPv4 socket address".into())
            })?
        };
        let info = Self {
            keys: ticket.keys,
            cid: ticket.cid,
            hostv4,
        };
        validate_referral_info(&info)?;
        Ok(info)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferralAttrValue<'a> {
    Text(&'a str),
    Blob(&'a [u8]),
    Uint(u64),
}

struct Entry {
    issued: IssuedTicket,
    order: u64,
    used: bool,
}

struct StoreState {
    entries: HashMap<u64, Entry>,
    next_order: u64,
}

pub struct TicketStore {
    ttl: Duration,
    max_tickets: usize,
    per_account: usize,
    clock: ClockFn,
    rng: RngFn,
    state: Mutex<StoreState>,
}

impl Default for TicketStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TicketStore {
    pub fn new() -> Self {
        Self::with_config(TicketConfig::default())
    }

    pub fn with_config(config: TicketConfig) -> Self {
        Self::with_clock_and_rng(
            config,
            Box::new(Instant::now),
            Box::new(|buf| getrandom::fill(buf).map_err(|e| io::Error::other(e.to_string()))),
        )
    }

    pub fn with_clock_and_rng(config: TicketConfig, clock: ClockFn, rng: RngFn) -> Self {
        let ttl = if config.ttl.is_zero() {
            DEFAULT_TTL
        } else {
            config.ttl
        };
        let max_tickets = if config.max_tickets == 0 {
            DEFAULT_MAX_TICKETS
        } else {
            config.max_tickets
        };
        let per_account = if config.per_account == 0 {
            DEFAULT_PER_ACCOUNT
        } else {
            config.per_account
        };
        Self {
            ttl,
            max_tickets,
            per_account,
            clock,
            rng,
            state: Mutex::new(StoreState {
                entries: HashMap::new(),
                next_order: 0,
            }),
        }
    }

    /// Issue a fresh rotating ticket with a unique non-zero CID, four non-zero
    /// 64-byte referral keys, and a non-zero 64-byte session key.
    pub fn issue(&self, account: &str, referral_host: &str) -> Result<IssuedTicket, TicketError> {
        let account = account.trim();
        if account.is_empty() {
            return Err(TicketError::EmptyAccount);
        }
        let mut state = self.lock_state();
        let now = (self.clock)();
        purge_expired(&mut state.entries, now);
        drop_oldest_for_account(&mut state.entries, account, self.per_account);
        if state.entries.len() >= self.max_tickets {
            return Err(TicketError::StoreFull);
        }

        let mut raw = [0u8; RAW_TICKET_BYTES];
        let mut cid = 0u64;
        let mut keys = [[0u8; KEY_SIZE]; REFERRAL_KEY_COUNT];
        let mut session_key = [0u8; KEY_SIZE];
        let mut generated = false;

        for _ in 0..MAX_CID_ATTEMPTS {
            (self.rng)(&mut raw).map_err(|e| TicketError::RandomSource(e.to_string()))?;
            let candidate_cid = u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            if candidate_cid == 0 || state.entries.contains_key(&candidate_cid) {
                continue;
            }
            let mut candidate_keys = [[0u8; KEY_SIZE]; REFERRAL_KEY_COUNT];
            let mut all_keys_nonzero = true;
            for (i, slot) in candidate_keys.iter_mut().enumerate() {
                let start = 8 + i * KEY_SIZE;
                slot.copy_from_slice(&raw[start..start + KEY_SIZE]);
                if is_all_zero(slot) {
                    all_keys_nonzero = false;
                }
            }
            let mut candidate_session = [0u8; KEY_SIZE];
            let session_start = 8 + REFERRAL_KEY_COUNT * KEY_SIZE;
            candidate_session.copy_from_slice(&raw[session_start..session_start + KEY_SIZE]);
            if !all_keys_nonzero || is_all_zero(&candidate_session) {
                continue;
            }
            cid = candidate_cid;
            keys = candidate_keys;
            session_key = candidate_session;
            generated = true;
            break;
        }
        raw.fill(0);
        if !generated {
            return Err(TicketError::RandomExhausted);
        }

        let issued = IssuedTicket {
            cid,
            account: account.to_owned(),
            keys,
            session_key,
            referral_host: referral_host.to_owned(),
            expires_at: now + self.ttl,
        };
        state.next_order = state.next_order.saturating_add(1);
        let order = state.next_order;
        state.entries.insert(
            cid,
            Entry {
                issued: issued.clone(),
                order,
                used: false,
            },
        );
        Ok(issued)
    }

    pub fn lookup(&self, cid: u64) -> Option<IssuedTicket> {
        let mut state = self.lock_state();
        let now = (self.clock)();
        let entry = state.entries.get(&cid)?;
        if now >= entry.issued.expires_at {
            state.entries.remove(&cid);
            return None;
        }
        if entry.used {
            return None;
        }
        Some(entry.issued.clone())
    }

    pub fn keys(&self, cid: u64) -> Result<[[u8; KEY_SIZE]; REFERRAL_KEY_COUNT], TicketError> {
        self.lookup(cid)
            .map(|ticket| ticket.keys)
            .ok_or(TicketError::UnknownTicket)
    }

    pub fn account(&self, cid: u64) -> Option<String> {
        self.lookup(cid).map(|ticket| ticket.account)
    }

    /// Constant-time check against every live, unexpired, unconsumed session key.
    pub fn verify_session_key(&self, key: &[u8]) -> Option<String> {
        let state = self.lock_state();
        let now = (self.clock)();
        let mut matched: Option<&str> = None;
        for entry in state.entries.values() {
            let eq = constant_time_eq(&entry.issued.session_key, key);
            if eq && !entry.used && now < entry.issued.expires_at {
                matched = Some(entry.issued.account.as_str());
            }
        }
        matched.map(str::to_owned)
    }

    /// Single-use redemption by connection id. Marks the ticket consumed until
    /// expiry so replays return `TicketError::AlreadyUsed`.
    pub fn redeem_ticket(&self, cid: u64) -> Result<IssuedTicket, TicketError> {
        let mut state = self.lock_state();
        let now = (self.clock)();
        let Some(entry) = state.entries.get_mut(&cid) else {
            return Err(TicketError::UnknownTicket);
        };
        if now >= entry.issued.expires_at {
            state.entries.remove(&cid);
            return Err(TicketError::Expired);
        }
        if entry.used {
            return Err(TicketError::AlreadyUsed);
        }
        entry.used = true;
        Ok(entry.issued.clone())
    }

    /// Single-use redemption by session key with constant-time comparison across
    /// all entries. Marks the ticket consumed until expiry so replays fail.
    pub fn redeem_session_key(&self, key: &[u8]) -> Result<IssuedTicket, TicketError> {
        let mut state = self.lock_state();
        let now = (self.clock)();
        let mut matched_cid: Option<u64> = None;
        for (&cid, entry) in &state.entries {
            if constant_time_eq(&entry.issued.session_key, key) {
                matched_cid = Some(cid);
            }
        }
        let Some(cid) = matched_cid else {
            return Err(TicketError::UnknownTicket);
        };
        let Some(entry) = state.entries.get_mut(&cid) else {
            return Err(TicketError::UnknownTicket);
        };
        if now >= entry.issued.expires_at {
            state.entries.remove(&cid);
            return Err(TicketError::Expired);
        }
        if entry.used {
            return Err(TicketError::AlreadyUsed);
        }
        entry.used = true;
        Ok(entry.issued.clone())
    }

    /// Revoke every ticket belonging to `account` (case-insensitive trimmed match).
    pub fn revoke_account(&self, account: &str) -> usize {
        let mut state = self.lock_state();
        let before = state.entries.len();
        state
            .entries
            .retain(|_, entry| !same_account_name(&entry.issued.account, account));
        before - state.entries.len()
    }

    pub fn revoke_cid(&self, cid: u64) -> bool {
        let mut state = self.lock_state();
        state.entries.remove(&cid).is_some()
    }

    /// Forget entries that are neither fresh (`FRESH_FOR`) nor actively in use.
    pub fn clear_stale(&self, mut in_use: impl FnMut(u64, &str) -> bool) -> (usize, usize) {
        let mut state = self.lock_state();
        let now = (self.clock)();
        let ttl = self.ttl;
        let before = state.entries.len();
        state.entries.retain(|&cid, entry| {
            let issued_at = entry.issued.expires_at.checked_sub(ttl);
            let is_fresh =
                issued_at.is_some_and(|at| now.saturating_duration_since(at) < FRESH_FOR);
            is_fresh || in_use(cid, &entry.issued.account)
        });
        let left = state.entries.len();
        (before - left, left)
    }

    pub fn len(&self) -> usize {
        let mut state = self.lock_state();
        purge_expired(&mut state.entries, (self.clock)());
        state.entries.values().filter(|entry| !entry.used).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, StoreState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn same_account_name(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

pub fn derive_local_email(account_name: &str) -> String {
    let mut local_part = String::with_capacity(account_name.len());
    for ch in account_name.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' || ch == '-' {
            local_part.push(ch.to_ascii_lowercase());
        } else {
            local_part.push('_');
        }
    }
    let trimmed = local_part.trim_matches('_');
    if trimmed.is_empty() {
        format!("account@{LOCAL_EMAIL_DOMAIN}")
    } else {
        format!("{trimmed}@{LOCAL_EMAIL_DOMAIN}")
    }
}

pub fn validate_referral_info(info: &ReferralInfo) -> Result<(), TicketError> {
    if info.cid == 0 {
        return Err(TicketError::InvalidReferral("cid must be non-zero".into()));
    }
    for (idx, key) in info.keys.iter().enumerate() {
        if is_all_zero(key) {
            return Err(TicketError::InvalidReferral(format!(
                "k{idx} must be non-zero"
            )));
        }
    }
    let host = info.hostv4.to_string();
    if host.is_empty() || host.len() > MAX_REFERRAL_HOST_LEN || host.contains('\0') {
        return Err(TicketError::InvalidReferral("invalid hostv4".into()));
    }
    Ok(())
}

/// Strictly validate that a `ProcessTaskResponse` carries ONLY the exact seven
/// `ReferralInfo` attributes with no duplicates, extras, zero CID, or zero/short keys.
pub fn validate_referral_attrs(
    attrs: &[(&str, ReferralAttrValue<'_>)],
) -> Result<ReferralInfo, TicketError> {
    if attrs.len() != REFERRAL_ATTR_COUNT {
        return Err(TicketError::InvalidReferral(format!(
            "expected {REFERRAL_ATTR_COUNT} attributes, got {}",
            attrs.len()
        )));
    }
    let mut seen = HashSet::with_capacity(REFERRAL_ATTR_COUNT);
    let mut keys = [[0u8; KEY_SIZE]; REFERRAL_KEY_COUNT];
    let mut cid: Option<u64> = None;
    let mut hostv4: Option<SocketAddrV4> = None;

    for (name, value) in attrs {
        if !seen.insert(*name) {
            return Err(TicketError::InvalidReferral(format!(
                "duplicate attribute {name}"
            )));
        }
        match (*name, value) {
            ("response_type", ReferralAttrValue::Text(REFERRAL_RESPONSE_TYPE)) => {}
            ("k0", ReferralAttrValue::Blob(bytes)) => keys[0] = parse_referral_key("k0", bytes)?,
            ("k1", ReferralAttrValue::Blob(bytes)) => keys[1] = parse_referral_key("k1", bytes)?,
            ("k2", ReferralAttrValue::Blob(bytes)) => keys[2] = parse_referral_key("k2", bytes)?,
            ("k3", ReferralAttrValue::Blob(bytes)) => keys[3] = parse_referral_key("k3", bytes)?,
            ("cid", ReferralAttrValue::Uint(value)) if *value != 0 => cid = Some(*value),
            ("hostv4", ReferralAttrValue::Text(text)) => {
                if text.is_empty() || text.len() > MAX_REFERRAL_HOST_LEN || text.contains('\0') {
                    return Err(TicketError::InvalidReferral("invalid hostv4 length".into()));
                }
                let parsed = text.parse::<SocketAddrV4>().map_err(|_| {
                    TicketError::InvalidReferral("hostv4 is not a valid IPv4 socket address".into())
                })?;
                hostv4 = Some(parsed);
            }
            (other, _) => {
                return Err(TicketError::InvalidReferral(format!(
                    "unexpected or malformed attribute {other}"
                )));
            }
        }
    }

    let info = ReferralInfo {
        keys,
        cid: cid.ok_or_else(|| TicketError::InvalidReferral("missing cid".into()))?,
        hostv4: hostv4.ok_or_else(|| TicketError::InvalidReferral("missing hostv4".into()))?,
    };
    validate_referral_info(&info)?;
    Ok(info)
}

fn parse_referral_key(name: &str, bytes: &[u8]) -> Result<[u8; KEY_SIZE], TicketError> {
    let key: [u8; KEY_SIZE] = bytes.try_into().map_err(|_| {
        TicketError::InvalidReferral(format!("{name} must be exactly {KEY_SIZE} bytes"))
    })?;
    if is_all_zero(&key) {
        return Err(TicketError::InvalidReferral(format!(
            "{name} must be non-zero"
        )));
    }
    Ok(key)
}

fn is_all_zero(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == 0)
}

fn purge_expired(entries: &mut HashMap<u64, Entry>, now: Instant) {
    entries.retain(|_, entry| now < entry.issued.expires_at);
}

fn drop_oldest_for_account(entries: &mut HashMap<u64, Entry>, account: &str, per_account: usize) {
    let mut held = 0usize;
    let mut oldest: Option<(u64, u64)> = None;
    for (&cid, entry) in entries.iter() {
        if !same_account_name(&entry.issued.account, account) {
            continue;
        }
        held += 1;
        if oldest.is_none_or(|(best_order, _)| entry.order < best_order) {
            oldest = Some((entry.order, cid));
        }
    }
    if held >= per_account {
        if let Some((_, oldest_cid)) = oldest {
            entries.remove(&oldest_cid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn seq_rng(seed: u8) -> RngFn {
        let counter = Arc::new(AtomicU64::new(u64::from(seed)));
        Box::new(move |buf: &mut [u8]| {
            let n = counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            for (i, byte) in buf.iter_mut().enumerate() {
                *byte = (n.wrapping_mul(31).wrapping_add(i as u64) | 1) as u8;
            }
            Ok(())
        })
    }

    fn test_clock() -> (Arc<Mutex<Instant>>, ClockFn) {
        let now = Arc::new(Mutex::new(Instant::now()));
        let reader = Arc::clone(&now);
        let clock = Box::new(move || *reader.lock().unwrap());
        (now, clock)
    }

    fn valid_attrs<'a>(
        keys: &'a [[u8; KEY_SIZE]; REFERRAL_KEY_COUNT],
        cid: u64,
        host: &'a str,
    ) -> [(&'a str, ReferralAttrValue<'a>); REFERRAL_ATTR_COUNT] {
        [
            (
                "response_type",
                ReferralAttrValue::Text(REFERRAL_RESPONSE_TYPE),
            ),
            ("k0", ReferralAttrValue::Blob(&keys[0])),
            ("k1", ReferralAttrValue::Blob(&keys[1])),
            ("k2", ReferralAttrValue::Blob(&keys[2])),
            ("k3", ReferralAttrValue::Blob(&keys[3])),
            ("cid", ReferralAttrValue::Uint(cid)),
            ("hostv4", ReferralAttrValue::Text(host)),
        ]
    }

    #[test]
    fn issues_unique_nonzero_cids_keys_and_session_keys() {
        let store = TicketStore::new();
        let a = store.issue("Alice", "127.0.0.1:3724").unwrap();
        let b = store.issue("Alice", "127.0.0.1:3724").unwrap();
        assert_ne!(a.cid, 0);
        assert_ne!(b.cid, 0);
        assert_ne!(a.cid, b.cid);
        assert_ne!(a.session_key, b.session_key);
        assert!(!is_all_zero(&a.session_key));
        assert!(!is_all_zero(&b.session_key));
        for i in 0..REFERRAL_KEY_COUNT {
            assert!(!is_all_zero(&a.keys[i]));
            assert!(!is_all_zero(&b.keys[i]));
            assert_ne!(a.keys[i], b.keys[i]);
        }
        assert_eq!(store.len(), 2);
        assert_eq!(store.account(a.cid).as_deref(), Some("Alice"));
        assert_eq!(store.keys(a.cid).unwrap(), a.keys);
    }

    #[test]
    fn rejects_empty_account_and_zero_random_source() {
        let store = TicketStore::new();
        assert_eq!(
            store.issue("   ", "127.0.0.1:3724").unwrap_err(),
            TicketError::EmptyAccount
        );

        let zero_store = TicketStore::with_clock_and_rng(
            TicketConfig::default(),
            Box::new(Instant::now),
            Box::new(|buf| {
                buf.fill(0);
                Ok(())
            }),
        );
        assert_eq!(
            zero_store.issue("Alice", "127.0.0.1:3724").unwrap_err(),
            TicketError::RandomExhausted
        );
    }

    #[test]
    fn rejects_expired_revoked_and_replayed_tickets() {
        let (now, clock) = test_clock();
        let config = TicketConfig {
            ttl: Duration::from_secs(60),
            max_tickets: 16,
            per_account: 4,
        };
        let store = TicketStore::with_clock_and_rng(config, clock, seq_rng(1));

        let t1 = store.issue("Alice", "127.0.0.1:3724").unwrap();
        assert_eq!(
            store.verify_session_key(&t1.session_key).as_deref(),
            Some("Alice")
        );
        // Single-use redemption succeeds once and rejects replay.
        let redeemed = store.redeem_session_key(&t1.session_key).unwrap();
        assert_eq!(redeemed.cid, t1.cid);
        assert_eq!(
            store.redeem_session_key(&t1.session_key).unwrap_err(),
            TicketError::AlreadyUsed
        );
        assert_eq!(
            store.redeem_ticket(t1.cid).unwrap_err(),
            TicketError::AlreadyUsed
        );
        assert!(store.verify_session_key(&t1.session_key).is_none());

        // Revocation removes remaining tickets for the account.
        let t2 = store.issue("alice", "127.0.0.1:3724").unwrap();
        assert_eq!(store.revoke_account("ALICE"), 2);
        assert_eq!(
            store.redeem_ticket(t2.cid).unwrap_err(),
            TicketError::UnknownTicket
        );

        // Expiry rejects ticket after TTL elapses.
        let t3 = store.issue("Bob", "127.0.0.1:3724").unwrap();
        *now.lock().unwrap() += Duration::from_secs(61);
        assert_eq!(
            store.redeem_ticket(t3.cid).unwrap_err(),
            TicketError::Expired
        );
        assert!(store.lookup(t3.cid).is_none());
    }

    #[test]
    fn enforces_per_account_eviction_and_global_max_capacity() {
        let (_, clock) = test_clock();
        let config = TicketConfig {
            ttl: Duration::from_secs(60),
            max_tickets: 2,
            per_account: 2,
        };
        let store = TicketStore::with_clock_and_rng(config, clock, seq_rng(5));
        let a1 = store.issue("Alice", "127.0.0.1:3724").unwrap();
        let a2 = store.issue("Alice", "127.0.0.1:3724").unwrap();
        // Store is full for a different account.
        assert_eq!(
            store.issue("Bob", "127.0.0.1:3724").unwrap_err(),
            TicketError::StoreFull
        );
        // Issuing a third ticket for Alice drops her oldest (a1) instead of failing.
        let a3 = store.issue("Alice", "127.0.0.1:3724").unwrap();
        assert!(store.lookup(a1.cid).is_none());
        assert!(store.lookup(a2.cid).is_some());
        assert!(store.lookup(a3.cid).is_some());
    }

    #[test]
    fn validates_exact_seven_referral_attributes() {
        let keys = [[7u8; KEY_SIZE]; REFERRAL_KEY_COUNT];
        let attrs = valid_attrs(&keys, 0x1234, "127.0.0.1:3724");
        let info = validate_referral_attrs(&attrs).unwrap();
        assert_eq!(info.cid, 0x1234);
        assert_eq!(info.hostv4, "127.0.0.1:3724".parse().unwrap());
        assert_eq!(info.keys, keys);

        // Missing attribute (6 instead of 7).
        assert!(matches!(
            validate_referral_attrs(&attrs[..6]),
            Err(TicketError::InvalidReferral(_))
        ));

        // Duplicate attribute.
        let mut dup = attrs.clone();
        dup[6] = ("cid", ReferralAttrValue::Uint(0x1234));
        assert!(matches!(
            validate_referral_attrs(&dup),
            Err(TicketError::InvalidReferral(_))
        ));

        // Zero CID.
        let zero_cid = valid_attrs(&keys, 0, "127.0.0.1:3724");
        assert!(matches!(
            validate_referral_attrs(&zero_cid),
            Err(TicketError::InvalidReferral(_))
        ));

        // All-zero key.
        let mut zero_keys = keys;
        zero_keys[2] = [0u8; KEY_SIZE];
        let bad_key = valid_attrs(&zero_keys, 0x1234, "127.0.0.1:3724");
        assert!(matches!(
            validate_referral_attrs(&bad_key),
            Err(TicketError::InvalidReferral(_))
        ));

        // Wrong response_type.
        let mut bad_type = attrs;
        bad_type[0] = ("response_type", ReferralAttrValue::Text("Other"));
        assert!(matches!(
            validate_referral_attrs(&bad_type),
            Err(TicketError::InvalidReferral(_))
        ));

        // Malformed hostv4.
        let bad_host = valid_attrs(&keys, 0x1234, "not-an-addr");
        assert!(matches!(
            validate_referral_attrs(&bad_host),
            Err(TicketError::InvalidReferral(_))
        ));
    }

    #[test]
    fn derives_local_email_without_static_player_localhost() {
        assert_eq!(derive_local_email("Alice"), "alice@orpheus.local");
        assert_eq!(
            derive_local_email("My Player#1"),
            "my_player_1@orpheus.local"
        );
        assert_eq!(derive_local_email("   "), "account@orpheus.local");
        assert_ne!(derive_local_email("Alice"), "player@localhost");
    }

    #[test]
    fn constant_time_eq_handles_equal_diff_and_length_mismatch() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }
}
