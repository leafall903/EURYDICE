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
            events,
            flagged,
            heroes,
            event_toasts,
            action_toasts,
        })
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
}
