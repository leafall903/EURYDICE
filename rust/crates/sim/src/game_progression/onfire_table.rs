//! Runtime loader for the derived `data/game_onfire_174.json` On-Fire scoring table.
//!
//! Consumed by [`super::MatchScoreboard`] so event weights, per-hero overrides,
//! flagged events, and toast batching parameters come from retail 1.74 STU data
//! (`003F.054` + per-hero `0x075` overrides) rather than hardcoded constants.
//!
//! Provenance: JSON schema matches OpenWatch snapshot
//! (`internal/game/onfire/rules.go`, `internal/game/onfire/toast.go`;
//! LicenseRef-OpenWatch-Snapshot-1.0). Derived in pure Rust by
//! `orpheus-assets::onfire`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, BufReader},
    path::Path,
};

use orpheus_core::parse_guid;
use serde::Deserialize;

pub const GAME_ONFIRE_FILE: &str = "game_onfire_174.json";
pub const GAME_ONFIRE_VERSION: u32 = 1;

pub const ON_FIRE_THRESHOLD: f32 = 250.0;
pub const ON_FIRE_EXIT_THRESHOLD: f32 = 200.0;
pub const ON_FIRE_MAX_SCORE: f32 = 350.0;
pub const ON_FIRE_DECAY_PER_SEC: f32 = 5.0;
pub const ON_FIRE_IDLE_DELAY_SECS: f64 = 3.0;
/// Minimum seconds a player stays On-Fire after igniting before score can decay below threshold.
///
/// Provenance: minimum burn hold semantics informed by OpenWatch
/// `internal/game/onfire/tracker.go` (Copyright (C) 2026 OpenWatch Team,
/// LicenseRef-OpenWatch-Snapshot-1.0), combined with EURYDICE's exit hysteresis band.
pub const ON_FIRE_MIN_BURN_SECS: f64 = 5.0;

/// Tunable On-Fire hysteresis and burn-hold parameters loaded from `game_onfire_174.json`
/// or supplied by callers.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct OnFireConfig {
    pub threshold: f32,
    pub exit_threshold: f32,
    pub max_score: f32,
    pub decay_per_sec: f32,
    pub idle_delay_secs: f64,
    pub min_burn_secs: f64,
}

impl Default for OnFireConfig {
    fn default() -> Self {
        Self {
            threshold: ON_FIRE_THRESHOLD,
            exit_threshold: ON_FIRE_EXIT_THRESHOLD,
            max_score: ON_FIRE_MAX_SCORE,
            decay_per_sec: ON_FIRE_DECAY_PER_SEC,
            idle_delay_secs: ON_FIRE_IDLE_DELAY_SECS,
            min_burn_secs: ON_FIRE_MIN_BURN_SECS,
        }
    }
}

impl OnFireConfig {
    /// Validate finiteness and hysteresis ordering (`0 <= exit_threshold <= threshold <= max_score`).
    pub fn validate(self) -> io::Result<Self> {
        if !self.threshold.is_finite() || self.threshold <= 0.0 {
            return Err(invalid_data(
                "onfire config threshold must be finite and > 0",
            ));
        }
        if !self.exit_threshold.is_finite()
            || self.exit_threshold < 0.0
            || self.exit_threshold > self.threshold
        {
            return Err(invalid_data(
                "onfire config exit_threshold must be in [0, threshold]",
            ));
        }
        if !self.max_score.is_finite() || self.max_score < self.threshold {
            return Err(invalid_data(
                "onfire config max_score must be finite and >= threshold",
            ));
        }
        if !self.decay_per_sec.is_finite() || self.decay_per_sec < 0.0 {
            return Err(invalid_data(
                "onfire config decay_per_sec must be finite and >= 0",
            ));
        }
        if !self.idle_delay_secs.is_finite() || self.idle_delay_secs < 0.0 {
            return Err(invalid_data(
                "onfire config idle_delay_secs must be finite and >= 0",
            ));
        }
        if !self.min_burn_secs.is_finite() || self.min_burn_secs < 0.0 {
            return Err(invalid_data(
                "onfire config min_burn_secs must be finite and >= 0",
            ));
        }
        Ok(self)
    }
}

/// Per-player On-Fire score state with minimum burn hold and exit hysteresis.
#[derive(Clone, Debug)]
pub struct OnFireState {
    pub score: f32,
    pub threshold: f32,
    pub exit_threshold: f32,
    pub max_score: f32,
    pub decay_per_sec: f32,
    pub idle_delay_secs: f64,
    pub min_burn_secs: f64,
    pub burn_hold_remaining: f64,
    pub on_fire: bool,
    pub last_gain_secs: f64,
    pub total_on_fire_secs: f64,
    pub last_published_score: f32,
    pub last_published_on_fire: bool,
}

impl Default for OnFireState {
    fn default() -> Self {
        Self::from_config(OnFireConfig::default())
    }
}

impl OnFireState {
    pub fn from_config(config: OnFireConfig) -> Self {
        Self {
            score: 0.0,
            threshold: config.threshold,
            exit_threshold: config.exit_threshold,
            max_score: config.max_score,
            decay_per_sec: config.decay_per_sec,
            idle_delay_secs: config.idle_delay_secs,
            min_burn_secs: config.min_burn_secs,
            burn_hold_remaining: 0.0,
            on_fire: false,
            last_gain_secs: 0.0,
            total_on_fire_secs: 0.0,
            last_published_score: 0.0,
            last_published_on_fire: false,
        }
    }

    /// Update thresholds and decay parameters without resetting accumulated score.
    pub fn apply_config(&mut self, config: OnFireConfig) {
        self.threshold = config.threshold;
        self.exit_threshold = config.exit_threshold;
        self.max_score = config.max_score;
        self.decay_per_sec = config.decay_per_sec;
        self.idle_delay_secs = config.idle_delay_secs;
        self.min_burn_secs = config.min_burn_secs;
        self.score = self.score.min(self.max_score);
        self.burn_hold_remaining = self.burn_hold_remaining.min(self.min_burn_secs);
    }

    /// Add fire points and return `true` if the player just transitioned into On-Fire.
    pub fn add_score(&mut self, points: f32, now_secs: f64) -> bool {
        if !points.is_finite() || points <= 0.0 {
            return false;
        }
        let was_on_fire = self.on_fire;
        self.score = (self.score + points).min(self.max_score);
        self.last_gain_secs = now_secs;
        if !was_on_fire && self.score >= self.threshold {
            self.on_fire = true;
            self.burn_hold_remaining = self.min_burn_secs;
        }
        !was_on_fire && self.on_fire
    }

    /// Advance burn-hold and idle decay timers.
    ///
    /// While `burn_hold_remaining > 0`, score decay cannot drop below `threshold`.
    /// After the hold expires, the player remains On-Fire until score falls strictly
    /// below `exit_threshold` (hysteresis band).
    pub fn tick(&mut self, dt_secs: f64, now_secs: f64) -> bool {
        if dt_secs <= 0.0 || !dt_secs.is_finite() {
            return false;
        }
        if self.on_fire {
            self.total_on_fire_secs += dt_secs;
        }
        let idle = self.score > 0.0 && now_secs - self.last_gain_secs >= self.idle_delay_secs;
        if self.burn_hold_remaining > 0.0 {
            let held = dt_secs.min(self.burn_hold_remaining);
            self.burn_hold_remaining = (self.burn_hold_remaining - held).max(0.0);
            if idle {
                self.score = (self.score - self.decay_per_sec * held as f32).max(self.threshold);
            }
            let after_hold = dt_secs - held;
            if after_hold > 0.0 && idle {
                self.score = (self.score - self.decay_per_sec * after_hold as f32).max(0.0);
                if self.on_fire && self.score < self.exit_threshold {
                    self.on_fire = false;
                }
            }
        } else if idle {
            self.score = (self.score - self.decay_per_sec * dt_secs as f32).max(0.0);
            if self.on_fire && self.score < self.exit_threshold {
                self.on_fire = false;
            }
        }
        self.on_fire != self.last_published_on_fire
            || (self.score - self.last_published_score).abs() >= 1.0
            || (self.score == 0.0 && self.last_published_score > 0.0)
    }

    pub fn mark_published(&mut self) {
        self.last_published_score = self.score;
        self.last_published_on_fire = self.on_fire;
    }

    /// Clear fire state and any remaining minimum burn hold (e.g. death or reset).
    pub fn reset(&mut self) {
        self.score = 0.0;
        self.burn_hold_remaining = 0.0;
        self.on_fire = false;
    }
}

/// Retail 1.74 `STUStatEvent` numeric IDs weighed in `003F.054`.
pub const STAT_EVENT_ELIMINATION: i32 = 1;
pub const STAT_EVENT_HEALING_DONE: i32 = 7;
pub const STAT_EVENT_CAPTURE_POINT: i32 = 17;
pub const STAT_EVENT_KILL_SHARE: i32 = 19;
pub const STAT_EVENT_PAYLOAD: i32 = 22;
pub const STAT_EVENT_PET_ELIMINATION: i32 = 27;
pub const STAT_EVENT_PET_KILL_SHARE: i32 = 28;
pub const STAT_EVENT_OBJECTIVE_DEFENSE: i32 = 36;
pub const STAT_EVENT_OFFENSIVE_ASSIST: i32 = 47;
pub const STAT_EVENT_DEFENSIVE_ASSIST: i32 = 48;
pub const STAT_EVENT_ASSIST_SHARE_A: i32 = 54;
pub const STAT_EVENT_ASSIST_SHARE_B: i32 = 55;

/// Toast batching rule from `003F.054` (`STU_E2C36BB8`). A zero `batch` sends immediately.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OnFireToast {
    pub text: u64,
    pub batch: f32,
    pub seconds: f64,
    pub minimum: f32,
}

impl OnFireToast {
    /// Minimum score threshold to pass to `PopupBucket::accumulate`.
    pub fn min_score(self) -> f32 {
        if self.batch > 0.0 {
            self.batch
        } else {
            self.minimum
        }
    }

    /// Cooldown duration (seconds) to pass to `PopupBucket::accumulate`.
    pub fn cooldown_secs(self) -> f64 {
        if self.batch > 0.0 { self.seconds } else { 0.0 }
    }
}

#[derive(Deserialize)]
struct RawOnFireFile {
    version: u32,
    #[serde(default)]
    config: Option<OnFireConfig>,
    #[serde(default)]
    events: BTreeMap<String, f32>,
    #[serde(default)]
    flagged: Vec<i32>,
    #[serde(default)]
    heroes: BTreeMap<String, BTreeMap<String, f32>>,
    #[serde(default)]
    toasts: Vec<RawToastRow>,
}

#[derive(Deserialize)]
struct RawToastRow {
    text: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    events: Vec<i32>,
    #[serde(default)]
    batch: f32,
    #[serde(default)]
    seconds: f64,
    #[serde(default)]
    minimum: f32,
}

/// Indexed retail 1.74 On-Fire scoring table loaded from `game_onfire_174.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OnFireTable {
    config: Option<OnFireConfig>,
    events: BTreeMap<i32, f32>,
    flagged: BTreeSet<i32>,
    heroes: BTreeMap<u64, BTreeMap<i32, f32>>,
    event_toasts: BTreeMap<i32, OnFireToast>,
    action_toasts: BTreeMap<u64, OnFireToast>,
}

impl OnFireTable {
    /// Load `game_onfire_174.json` from `path`. Returns an explicit error when missing or invalid.
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = File::open(path.as_ref())?;
        Self::from_reader(BufReader::new(file))
    }

    /// Load an optional `game_onfire_174.json`.
    ///
    /// Returns `Ok(None)` and emits a structured warning when the file does not exist;
    /// returns `Err` for I/O failures, malformed JSON, unsupported versions, or invalid rows.
    pub fn load_optional(path: impl AsRef<Path>) -> io::Result<Option<Self>> {
        let path = path.as_ref();
        match File::open(path) {
            Ok(file) => Self::from_reader(BufReader::new(file)).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                orpheus_core::log_warn!(
                    "onfire_table",
                    "optional On-Fire table not found at {}; using built-in defaults",
                    path.display()
                );
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub fn from_json(raw: &str) -> io::Result<Self> {
        Self::from_reader(raw.as_bytes())
    }

    fn from_reader(reader: impl io::Read) -> io::Result<Self> {
        let raw: RawOnFireFile = serde_json::from_reader(reader).map_err(invalid_data)?;
        if raw.version != GAME_ONFIRE_VERSION {
            return Err(invalid_data(format!(
                "unsupported {GAME_ONFIRE_FILE} version {} (expected {GAME_ONFIRE_VERSION})",
                raw.version
            )));
        }

        let config = match raw.config {
            Some(cfg) => Some(cfg.validate()?),
            None => None,
        };
        let events = parse_weights(raw.events, "base")?;
        let flagged: BTreeSet<i32> = raw.flagged.into_iter().collect();

        let mut heroes = BTreeMap::new();
        for (hero_key, raw_weights) in raw.heroes {
            let hero = parse_guid(&hero_key)
                .filter(|&g| g != 0)
                .ok_or_else(|| invalid_data(format!("invalid hero GUID {hero_key:?}")))?;
            let own = parse_weights(raw_weights, &hero_key)?;
            heroes.insert(hero, own);
        }

        let mut event_toasts = BTreeMap::new();
        let mut action_toasts = BTreeMap::new();
        for row in raw.toasts {
            let text = parse_guid(&row.text)
                .filter(|&g| g != 0)
                .ok_or_else(|| invalid_data(format!("invalid toast text GUID {:?}", row.text)))?;
            if !row.batch.is_finite()
                || row.batch < 0.0
                || !row.seconds.is_finite()
                || row.seconds < 0.0
                || !row.minimum.is_finite()
                || row.minimum < 0.0
            {
                return Err(invalid_data(format!(
                    "invalid toast timing/bounds for text {:?}",
                    row.text
                )));
            }
            let toast = OnFireToast {
                text,
                batch: row.batch,
                seconds: row.seconds,
                minimum: row.minimum,
            };
            for event in row.events {
                event_toasts.insert(event, toast);
            }
            if !row.action.is_empty() {
                let action = parse_guid(&row.action).filter(|&g| g != 0).ok_or_else(|| {
                    invalid_data(format!("invalid toast action GUID {:?}", row.action))
                })?;
                action_toasts.insert(action, toast);
            }
        }

        Ok(Self {
            config,
            events,
            flagged,
            heroes,
            event_toasts,
            action_toasts,
        })
    }

    /// Optional hysteresis/burn-hold config bundled with the table.
    pub fn config(&self) -> Option<OnFireConfig> {
        self.config
    }

    /// Return a copy of this table with an explicit [`OnFireConfig`].
    pub fn with_config(mut self, config: OnFireConfig) -> io::Result<Self> {
        self.config = Some(config.validate()?);
        Ok(self)
    }

    /// Return the per-unit weight for `(hero, event)`: hero override if present,
    /// else base table weight, else `0.0`.
    pub fn weight(&self, hero: u64, event: i32) -> f32 {
        if let Some(own) = self.heroes.get(&hero).and_then(|m| m.get(&event)) {
            return *own;
        }
        self.events.get(&event).copied().unwrap_or(0.0)
    }

    pub fn is_flagged(&self, event: i32) -> bool {
        self.flagged.contains(&event)
    }

    pub fn event_toast(&self, event: i32) -> Option<&OnFireToast> {
        self.event_toasts.get(&event)
    }

    pub fn action_toast(&self, action: u64) -> Option<&OnFireToast> {
        self.action_toasts.get(&action)
    }

    /// Compute elimination On-Fire points (`event 1 + share * event 19`), clamped to `0..=100`.
    pub fn elimination_fire(&self, hero: u64, share: f64) -> u8 {
        let clamped_share = if share.is_finite() {
            share.clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let raw = self.weight(hero, STAT_EVENT_ELIMINATION)
            + clamped_share * self.weight(hero, STAT_EVENT_KILL_SHARE);
        if !raw.is_finite() || raw <= 0.0 {
            return 0;
        }
        raw.round().clamp(1.0, 100.0) as u8
    }

    /// Compute assist On-Fire points for an offensive/defensive supporter.
    pub fn assist_fire(&self, hero: u64, is_offensive: bool, is_defensive: bool) -> f32 {
        let base = if is_offensive {
            self.weight(hero, STAT_EVENT_OFFENSIVE_ASSIST)
        } else if is_defensive {
            self.weight(hero, STAT_EVENT_DEFENSIVE_ASSIST)
        } else {
            return 0.0;
        };
        let share = self.weight(hero, STAT_EVENT_ASSIST_SHARE_A);
        (base + share).max(0.0)
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
            && self.flagged.is_empty()
            && self.heroes.is_empty()
            && self.event_toasts.is_empty()
            && self.action_toasts.is_empty()
    }

    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    pub fn hero_override_count(&self) -> usize {
        self.heroes.len()
    }

    pub fn toast_count(&self) -> usize {
        self.event_toasts.len() + self.action_toasts.len()
    }
}

fn parse_weights(raw: BTreeMap<String, f32>, scope: &str) -> io::Result<BTreeMap<i32, f32>> {
    let mut out = BTreeMap::new();
    for (event_key, weight) in raw {
        let event = event_key
            .parse::<i32>()
            .map_err(|_| invalid_data(format!("invalid stat event {event_key:?} in {scope}")))?;
        if !weight.is_finite() {
            return Err(invalid_data(format!(
                "non-finite weight for stat event {event} in {scope}"
            )));
        }
        out.insert(event, weight);
    }
    Ok(out)
}

fn invalid_data(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_JSON: &str = r#"{
        "version": 1,
        "events": {
            "1": 10,
            "7": 0.04,
            "17": 10,
            "19": 90,
            "22": 2,
            "36": 10,
            "47": 5,
            "48": 5,
            "54": 20
        },
        "flagged": [17, 22, 36],
        "heroes": {
            "0x02E0000000000004": { "7": 0.06, "54": 30 },
            "0x02E0000000000006": { "7": 0 },
            "0x02E0000000000007": { "47": 0, "48": 0, "54": 0 }
        },
        "toasts": [
            {
                "text": "0x0DE0000000001C5B",
                "events": [7],
                "batch": 25,
                "seconds": 3.5,
                "minimum": 5
            },
            {
                "text": "0x0DE0000000001C5C",
                "action": "0x0D80000000002068",
                "batch": 0,
                "seconds": 0,
                "minimum": 5
            }
        ]
    }"#;

    #[test]
    fn parses_table_weights_overrides_flags_and_toasts() {
        let table = OnFireTable::from_json(SAMPLE_JSON).unwrap();
        assert_eq!(table.event_count(), 9);
        assert_eq!(table.hero_override_count(), 3);
        assert_eq!(table.toast_count(), 2);
        assert!(table.is_flagged(STAT_EVENT_CAPTURE_POINT));
        assert!(!table.is_flagged(STAT_EVENT_ELIMINATION));

        // Base fallback vs hero override vs explicit zero override.
        assert_eq!(table.weight(0x9999, STAT_EVENT_HEALING_DONE), 0.04);
        assert_eq!(
            table.weight(0x02E0_0000_0000_0004, STAT_EVENT_HEALING_DONE),
            0.06
        );
        assert_eq!(
            table.weight(0x02E0_0000_0000_0006, STAT_EVENT_HEALING_DONE),
            0.0
        );
        assert_eq!(table.weight(0x9999, 999), 0.0);

        // Elimination share & boundary clamping.
        assert_eq!(table.elimination_fire(0x9999, 1.0), 100);
        assert_eq!(table.elimination_fire(0x9999, 0.5), 55);
        assert_eq!(table.elimination_fire(0x9999, 0.0), 10);
        assert_eq!(table.elimination_fire(0x9999, -2.0), 10);
        assert_eq!(table.elimination_fire(0x9999, 5.0), 100);
        assert_eq!(table.elimination_fire(0x9999, f64::NAN), 10);

        // Assists use hero overrides when present.
        assert_eq!(table.assist_fire(0x9999, true, false), 25.0);
        assert_eq!(table.assist_fire(0x02E0_0000_0000_0004, true, false), 35.0);
        assert_eq!(table.assist_fire(0x02E0_0000_0000_0007, true, false), 0.0);

        // Toasts map both event IDs and action IDs.
        let heal_toast = table.event_toast(STAT_EVENT_HEALING_DONE).unwrap();
        assert_eq!(heal_toast.text, 0x0DE0_0000_0000_1C5B);
        assert_eq!(heal_toast.min_score(), 25.0);
        assert_eq!(heal_toast.cooldown_secs(), 3.5);
        let action_toast = table.action_toast(0x0D80_0000_0000_2068).unwrap();
        assert_eq!(action_toast.min_score(), 5.0);
        assert_eq!(action_toast.cooldown_secs(), 0.0);
    }

    #[test]
    fn rejects_wrong_version_bad_guids_and_negative_toast_bounds() {
        let wrong_version = r#"{"version": 2, "events": {}}"#;
        assert!(OnFireTable::from_json(wrong_version).is_err());

        let bad_hero = r#"{"version": 1, "heroes": {"not-a-guid": {"1": 10}}}"#;
        assert!(OnFireTable::from_json(bad_hero).is_err());

        let bad_event = r#"{"version": 1, "events": {"abc": 10}}"#;
        assert!(OnFireTable::from_json(bad_event).is_err());

        let neg_batch =
            r#"{"version": 1, "toasts": [{"text": "0x0DE0000000001C5B", "batch": -1}]}"#;
        assert!(OnFireTable::from_json(neg_batch).is_err());

        let zero_text = r#"{"version": 1, "toasts": [{"text": "0x0", "batch": 0}]}"#;
        assert!(OnFireTable::from_json(zero_text).is_err());
    }

    #[test]
    fn load_optional_returns_none_when_missing() {
        let missing = std::env::temp_dir().join("orpheus_definitely_missing_onfire_174.json");
        if missing.exists() {
            std::fs::remove_file(&missing).unwrap();
        }
        assert_eq!(OnFireTable::load_optional(&missing).unwrap(), None);
        assert!(OnFireTable::load(&missing).is_err());
    }

    #[test]
    fn on_fire_min_burn_hold_clamps_to_threshold_then_uses_hysteresis() {
        let cfg = OnFireConfig {
            threshold: 250.0,
            exit_threshold: 200.0,
            max_score: 350.0,
            decay_per_sec: 50.0,
            idle_delay_secs: 0.0,
            min_burn_secs: 4.0,
        };
        let mut fire = OnFireState::from_config(cfg);
        assert!(fire.add_score(270.0, 0.0));
        assert!(fire.on_fire);
        assert_eq!(fire.burn_hold_remaining, 4.0);

        // During the 4s minimum burn hold, even steep decay clamps score at threshold (250).
        fire.tick(2.0, 2.0);
        assert_eq!(fire.score, 250.0);
        assert!(fire.on_fire);
        assert_eq!(fire.burn_hold_remaining, 2.0);

        // After the hold expires, 0.8s * 50 = 40 -> score 210 stays On-Fire (above exit_threshold 200).
        fire.tick(2.8, 4.8);
        assert!((fire.score - 210.0).abs() < 1e-3);
        assert!(fire.on_fire);

        // Dropping strictly below exit_threshold extinguishes On-Fire.
        fire.tick(0.3, 5.1);
        assert!(fire.score < 200.0);
        assert!(!fire.on_fire);

        // Reset clears both score and burn hold.
        fire.add_score(300.0, 6.0);
        assert!(fire.on_fire);
        fire.reset();
        assert_eq!(fire.score, 0.0);
        assert_eq!(fire.burn_hold_remaining, 0.0);
        assert!(!fire.on_fire);
    }

    #[test]
    fn on_fire_table_validates_optional_config_bounds() {
        let valid = r#"{
            "version": 1,
            "config": {
                "threshold": 240.0,
                "exit_threshold": 180.0,
                "max_score": 320.0,
                "decay_per_sec": 10.0,
                "idle_delay_secs": 2.0,
                "min_burn_secs": 6.0
            },
            "events": { "1": 10 }
        }"#;
        let table = OnFireTable::from_json(valid).unwrap();
        let cfg = table.config().unwrap();
        assert_eq!(cfg.threshold, 240.0);
        assert_eq!(cfg.exit_threshold, 180.0);
        assert_eq!(cfg.min_burn_secs, 6.0);

        // exit_threshold > threshold rejected.
        let bad_hysteresis = r#"{
            "version": 1,
            "config": { "threshold": 200.0, "exit_threshold": 250.0 }
        }"#;
        assert!(OnFireTable::from_json(bad_hysteresis).is_err());

        // Negative min_burn_secs rejected.
        let bad_hold = r#"{
            "version": 1,
            "config": { "min_burn_secs": -1.0 }
        }"#;
        assert!(OnFireTable::from_json(bad_hold).is_err());
    }
}
