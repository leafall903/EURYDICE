//! Lobby route table with duplicate-opcode rejection and per-class flood limits.
//!
//! Provenance: route classification (`Standard`, `FanOut`, `Bulk`), fail-fast
//! duplicate `(crc, id)` registration rejection, and per-session token-bucket
//! flood limiting informed by OpenWatch `internal/lobby/router.go` and
//! `internal/lobby/floodlimits_test.go` (Copyright (C) 2026 OpenWatch Team,
//! LicenseRef-OpenWatch-Snapshot-1.0).

use std::{collections::BTreeMap, error::Error, fmt, time::Instant};

/// Default burst/rate policy for ordinary authenticated lobby requests.
pub const DEFAULT_STANDARD_BURST: u32 = 120;
pub const DEFAULT_STANDARD_RATE_PER_SEC: f64 = 50.0;

/// Default burst/rate policy for fan-out routes (chat, invites, party updates).
pub const DEFAULT_FAN_OUT_BURST: u32 = 30;
pub const DEFAULT_FAN_OUT_RATE_PER_SEC: f64 = 10.0;

/// Default burst/rate policy for bulk routes (e.g. Workshop rule tree uploads).
pub const DEFAULT_BULK_BURST: u32 = 3_000;
pub const DEFAULT_BULK_RATE_PER_SEC: f64 = 500.0;

/// Default dropped-request threshold before a session should be disconnected.
pub const DEFAULT_REQUEST_DROP_LIMIT: u32 = 200;

/// Unique lobby message identity: `(protocol_group_crc, message_id)`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Hash)]
pub struct RouteKey {
    pub crc: u32,
    pub id: u32,
}

impl RouteKey {
    pub const fn new(crc: u32, id: u32) -> Self {
        Self { crc, id }
    }
}

impl fmt::Display for RouteKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:08X}/{}", self.crc, self.id)
    }
}

/// Rate-limit class assigned when registering a lobby route.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum RouteClass {
    /// Ordinary client requests sharing the standard per-session bucket.
    Standard,
    /// Requests whose handlers broadcast to other players' sessions.
    FanOut,
    /// High-volume burst messages that use their own bucket so pastes never
    /// starve or disconnect standard requests.
    Bulk,
}

/// Error returned when a route table invariant is violated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouterError {
    DuplicateOpcode { crc: u32, id: u32 },
}

impl fmt::Display for RouterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateOpcode { crc, id } => {
                write!(f, "lobby route {crc:08X}/{id} is already registered")
            }
        }
    }
}

impl Error for RouterError {}

struct RouteEntry<H> {
    class: RouteClass,
    handler: H,
}

/// Generic `(crc, id)` lobby router that rejects duplicate opcode registrations.
pub struct LobbyRouter<H = ()> {
    routes: BTreeMap<RouteKey, RouteEntry<H>>,
}

impl<H> Default for LobbyRouter<H> {
    fn default() -> Self {
        Self {
            routes: BTreeMap::new(),
        }
    }
}

impl<H> LobbyRouter<H> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a standard route. Fails fast if `(crc, id)` is already present.
    pub fn register(&mut self, crc: u32, id: u32, handler: H) -> Result<(), RouterError> {
        self.insert(crc, id, RouteClass::Standard, handler)
    }

    /// Register a fan-out route (chat, invite, party change).
    pub fn register_fan_out(&mut self, crc: u32, id: u32, handler: H) -> Result<(), RouterError> {
        self.insert(crc, id, RouteClass::FanOut, handler)
    }

    /// Register a bulk route (e.g. Workshop rule tree fragments).
    pub fn register_bulk(&mut self, crc: u32, id: u32, handler: H) -> Result<(), RouterError> {
        self.insert(crc, id, RouteClass::Bulk, handler)
    }

    /// Register a cloneable handler for multiple message IDs under one group.
    pub fn on(&mut self, crc: u32, handler: H, ids: &[u32]) -> Result<(), RouterError>
    where
        H: Clone,
    {
        for &id in ids {
            self.register(crc, id, handler.clone())?;
        }
        Ok(())
    }

    fn insert(
        &mut self,
        crc: u32,
        id: u32,
        class: RouteClass,
        handler: H,
    ) -> Result<(), RouterError> {
        let key = RouteKey::new(crc, id);
        if self.routes.contains_key(&key) {
            return Err(RouterError::DuplicateOpcode { crc, id });
        }
        self.routes.insert(key, RouteEntry { class, handler });
        Ok(())
    }

    pub fn get(&self, crc: u32, id: u32) -> Option<&H> {
        self.routes
            .get(&RouteKey::new(crc, id))
            .map(|entry| &entry.handler)
    }

    pub fn route_class(&self, crc: u32, id: u32) -> Option<RouteClass> {
        self.routes
            .get(&RouteKey::new(crc, id))
            .map(|entry| entry.class)
    }

    pub fn is_fan_out(&self, crc: u32, id: u32) -> bool {
        self.route_class(crc, id) == Some(RouteClass::FanOut)
    }

    pub fn is_bulk(&self, crc: u32, id: u32) -> bool {
        self.route_class(crc, id) == Some(RouteClass::Bulk)
    }

    pub fn len(&self) -> usize {
        self.routes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    /// Return all registered `(crc, id)` keys in sorted order.
    pub fn registered(&self) -> Vec<RouteKey> {
        self.routes.keys().copied().collect()
    }
}

/// Token-bucket burst and refill rate configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BucketConfig {
    pub burst: u32,
    pub rate_per_sec: f64,
}

impl BucketConfig {
    pub const fn new(burst: u32, rate_per_sec: f64) -> Self {
        Self {
            burst,
            rate_per_sec,
        }
    }
}

/// Per-session flood-limiting thresholds across all lobby route classes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RouteLimits {
    pub standard: BucketConfig,
    pub fan_out: BucketConfig,
    pub bulk: BucketConfig,
    pub drop_limit: u32,
}

impl Default for RouteLimits {
    fn default() -> Self {
        Self {
            standard: BucketConfig::new(DEFAULT_STANDARD_BURST, DEFAULT_STANDARD_RATE_PER_SEC),
            fan_out: BucketConfig::new(DEFAULT_FAN_OUT_BURST, DEFAULT_FAN_OUT_RATE_PER_SEC),
            bulk: BucketConfig::new(DEFAULT_BULK_BURST, DEFAULT_BULK_RATE_PER_SEC),
            drop_limit: DEFAULT_REQUEST_DROP_LIMIT,
        }
    }
}

#[derive(Clone, Debug)]
struct TokenBucket {
    capacity: f64,
    rate_per_sec: f64,
    tokens: f64,
    last_refill: Option<Instant>,
}

impl TokenBucket {
    fn new(config: BucketConfig) -> Self {
        let capacity = f64::from(config.burst);
        let rate_per_sec = if config.rate_per_sec.is_finite() && config.rate_per_sec > 0.0 {
            config.rate_per_sec
        } else {
            0.0
        };
        Self {
            capacity,
            rate_per_sec,
            tokens: capacity,
            last_refill: None,
        }
    }

    fn take(&mut self, now: Instant) -> bool {
        if let Some(prev) = self.last_refill {
            let elapsed = now.saturating_duration_since(prev).as_secs_f64();
            if elapsed > 0.0 && self.rate_per_sec > 0.0 {
                self.tokens = (self.tokens + elapsed * self.rate_per_sec).min(self.capacity);
            }
        }
        self.last_refill = Some(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Admission decision returned by [`SessionFloodLimiter`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteDecision {
    Allow,
    Drop { dropped_total: u32 },
    Disconnect { dropped_total: u32 },
}

/// Per-session token-bucket limiter isolating standard, fan-out, and bulk routes.
#[derive(Clone, Debug)]
pub struct SessionFloodLimiter {
    limits: RouteLimits,
    standard: TokenBucket,
    fan_out: TokenBucket,
    bulk: TokenBucket,
    dropped_total: u32,
}

impl Default for SessionFloodLimiter {
    fn default() -> Self {
        Self::new(RouteLimits::default())
    }
}

impl SessionFloodLimiter {
    pub fn new(limits: RouteLimits) -> Self {
        Self {
            standard: TokenBucket::new(limits.standard),
            fan_out: TokenBucket::new(limits.fan_out),
            bulk: TokenBucket::new(limits.bulk),
            limits,
            dropped_total: 0,
        }
    }

    /// Check and consume one token for `class` at timestamp `now`.
    pub fn check(&mut self, class: RouteClass, now: Instant) -> RouteDecision {
        let allowed = match class {
            RouteClass::Standard => self.standard.take(now),
            RouteClass::FanOut => self.fan_out.take(now),
            RouteClass::Bulk => self.bulk.take(now),
        };
        if allowed {
            RouteDecision::Allow
        } else {
            self.record_drop()
        }
    }

    /// Check an incoming `(crc, id)` against the registered route class.
    /// Unregistered opcodes are charged against the standard bucket.
    pub fn check_for_route<H>(
        &mut self,
        router: &LobbyRouter<H>,
        crc: u32,
        id: u32,
        now: Instant,
    ) -> RouteDecision {
        let class = router.route_class(crc, id).unwrap_or(RouteClass::Standard);
        self.check(class, now)
    }

    /// Charge an unknown-wire or malformed frame against the standard bucket.
    pub fn check_unknown(&mut self, now: Instant) -> RouteDecision {
        self.check(RouteClass::Standard, now)
    }

    fn record_drop(&mut self) -> RouteDecision {
        self.dropped_total = self.dropped_total.saturating_add(1);
        if self.dropped_total >= self.limits.drop_limit {
            RouteDecision::Disconnect {
                dropped_total: self.dropped_total,
            }
        } else {
            RouteDecision::Drop {
                dropped_total: self.dropped_total,
            }
        }
    }

    pub fn dropped_count(&self) -> u32 {
        self.dropped_total
    }

    pub fn limits(&self) -> &RouteLimits {
        &self.limits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn router_rejects_duplicate_opcodes_across_all_classes() {
        let mut router = LobbyRouter::new();
        router.register(0x1000, 1, "std").unwrap();
        router.register_fan_out(0x1000, 2, "fanout").unwrap();
        router.register_bulk(0x1000, 3, "bulk").unwrap();

        assert_eq!(
            router.register(0x1000, 1, "dup"),
            Err(RouterError::DuplicateOpcode { crc: 0x1000, id: 1 })
        );
        assert_eq!(
            router.register_fan_out(0x1000, 1, "dup_fanout"),
            Err(RouterError::DuplicateOpcode { crc: 0x1000, id: 1 })
        );
        assert_eq!(
            router.register_bulk(0x1000, 2, "dup_bulk"),
            Err(RouterError::DuplicateOpcode { crc: 0x1000, id: 2 })
        );
        assert_eq!(
            router.on(0x1000, "batch", &[4, 3]),
            Err(RouterError::DuplicateOpcode { crc: 0x1000, id: 3 })
        );
        assert_eq!(router.len(), 4);
        assert_eq!(router.route_class(0x1000, 1), Some(RouteClass::Standard));
        assert!(router.is_fan_out(0x1000, 2));
        assert!(router.is_bulk(0x1000, 3));
        assert_eq!(router.route_class(0x1000, 99), None);
        assert_eq!(
            router.registered(),
            vec![
                RouteKey::new(0x1000, 1),
                RouteKey::new(0x1000, 2),
                RouteKey::new(0x1000, 3),
                RouteKey::new(0x1000, 4),
            ]
        );
    }

    #[test]
    fn steady_pace_is_allowed_and_flood_drops_then_disconnects() {
        let mut limiter = SessionFloodLimiter::default();
        let mut now = Instant::now();

        // 50 req/sec for 60 seconds matches the default steady rate.
        for i in 0..(50 * 60) {
            now += Duration::from_millis(20);
            assert_eq!(
                limiter.check(RouteClass::Standard, now),
                RouteDecision::Allow,
                "refused at steady-pace request {i}"
            );
        }

        // Instant burst passes at most DEFAULT_STANDARD_BURST, then drops and disconnects.
        let mut passed = 0u32;
        let mut disconnected = false;
        for _ in 0..(DEFAULT_STANDARD_BURST + DEFAULT_REQUEST_DROP_LIMIT + 10) {
            match limiter.check(RouteClass::Standard, now) {
                RouteDecision::Allow => passed += 1,
                RouteDecision::Drop { .. } => {}
                RouteDecision::Disconnect { dropped_total } => {
                    assert_eq!(dropped_total, DEFAULT_REQUEST_DROP_LIMIT);
                    disconnected = true;
                    break;
                }
            }
        }
        assert!(passed <= DEFAULT_STANDARD_BURST);
        assert!(disconnected);
    }

    #[test]
    fn bulk_and_fan_out_buckets_are_isolated_from_standard() {
        let limits = RouteLimits {
            standard: BucketConfig::new(2, 1.0),
            fan_out: BucketConfig::new(2, 1.0),
            bulk: BucketConfig::new(5, 1.0),
            drop_limit: 10,
        };
        let mut router = LobbyRouter::new();
        router.register(0xAAAA, 1, ()).unwrap();
        router.register_fan_out(0xAAAA, 2, ()).unwrap();
        router.register_bulk(0xAAAA, 3, ()).unwrap();

        let mut limiter = SessionFloodLimiter::new(limits);
        let now = Instant::now();

        // Exhaust bulk bucket completely.
        for _ in 0..5 {
            assert_eq!(
                limiter.check_for_route(&router, 0xAAAA, 3, now),
                RouteDecision::Allow
            );
        }
        assert!(matches!(
            limiter.check_for_route(&router, 0xAAAA, 3, now),
            RouteDecision::Drop { .. }
        ));

        // Standard and fan-out buckets remain full.
        assert_eq!(
            limiter.check_for_route(&router, 0xAAAA, 1, now),
            RouteDecision::Allow
        );
        assert_eq!(
            limiter.check_for_route(&router, 0xAAAA, 2, now),
            RouteDecision::Allow
        );

        // Unknown route charges standard bucket and eventually drops.
        assert_eq!(limiter.check_unknown(now), RouteDecision::Allow);
        assert!(matches!(
            limiter.check_unknown(now),
            RouteDecision::Drop { .. }
        ));
    }
}
