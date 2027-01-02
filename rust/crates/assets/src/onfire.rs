//! Pure-Rust derivation of `data/game_onfire_174.json`.
//!
//! Reads the retail 1.74 On-Fire scoring table (`003F.054`, class
//! `STU_A1BCAB6E`) and per-hero `0x075` `STUHero` override scalers
//! (`m_418F797D: StatEventScoreScaler[]`) directly through `orpheus-stu`.
//!
//! Schema matches OpenWatch's `game_onfire_174.json` (version 1):
//! - `events`: map of `STUStatEvent` numeric key -> base weight per unit
//! - `flagged`: sorted list of `STUStatEvent` values with the flag byte set
//! - `heroes`: map of playable `0x075` hero GUID hex -> override event weights
//! - `toasts`: array of `STU_E2C36BB8` popup batching groups
//!
//! Provenance: schema compatible with OpenWatch snapshot
//! (`internal/game/onfire/rules.go`, `internal/game/onfire/toast.go`,
//! `data/game_onfire_174.json`; LicenseRef-OpenWatch-Snapshot-1.0).
//! Derivation is pure Rust via `orpheus-assets` + `orpheus-stu` (no Python).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use orpheus_stu::{Asset, Value};
use serde::Serialize;

use crate::{Install, Output, Result, asset_error, guid_from_parts, guid_hex, guid_type};

pub const GAME_ONFIRE: &str = "data/game_onfire_174.json";

const GENERIC_SETTINGS_TYPE: u16 = 0x054;
const ONFIRE_SETTINGS_INDEX: u64 = 0x3F;
const HERO_TYPE: u16 = 0x075;
const ENTITY_TYPE: u16 = 0x003;

const STU_ONFIRE_SETTINGS: u32 = 0xA1BC_AB6E;
const STU_HERO: u32 = 0x7C34_57DC;

/// Field names from `orpheus-stu/data/types.txt` for `STU_A1BCAB6E`,
/// `StatEventScoreScaler` (`0x33752503`), `STU_E2C36BB8`, and `STUHero`.
const FIELD_TOASTS: &str = "m_3ED74851";
const FIELD_SCALERS: &str = "m_AFED546B";
const FIELD_HERO_SCALERS: &str = "m_418F797D";
const FIELD_PLAYABLE_FLAG: &str = "m_62746D34";
const FIELD_GAMEPLAY_ENTITY: &str = "m_gameplayEntity";

const FIELD_SCALER_EVENT: &str = "m_B44A42A0";
const FIELD_SCALER_WEIGHT: &str = "m_9A97C666";
const FIELD_SCALER_FLAGGED: &str = "m_20100AF4";

const FIELD_TOAST_EVENTS: &str = "m_34A798D4";
const FIELD_TOAST_ACTION: &str = "m_identifier";
const FIELD_TOAST_TEXT: &str = "m_text";
const FIELD_TOAST_BATCH: &str = "m_0385849C";
const FIELD_TOAST_SECONDS: &str = "m_C68DDECA";
const FIELD_TOAST_MINIMUM: &str = "m_06CD1888";

#[derive(Debug, Serialize)]
struct GameOnFireFile {
    version: u32,
    events: BTreeMap<String, f32>,
    flagged: Vec<i64>,
    heroes: BTreeMap<String, BTreeMap<String, f32>>,
    toasts: Vec<ToastRow>,
}

#[derive(Debug, Serialize)]
struct ToastRow {
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    events: Vec<i64>,
    batch: f32,
    seconds: f32,
    minimum: f32,
}

fn extract_scalers(
    asset: &Asset,
    value: Option<&Value>,
    flagged_out: Option<&mut BTreeSet<i64>>,
) -> BTreeMap<String, f32> {
    let mut weights = BTreeMap::new();
    let Some(Value::Array(items)) = value else {
        return weights;
    };
    let mut flagged = flagged_out;
    for item in items {
        let Some(entry) = asset.resolve(item) else {
            continue;
        };
        let Some(event) = entry.i64(FIELD_SCALER_EVENT) else {
            continue;
        };
        let Some(weight) = entry.f32(FIELD_SCALER_WEIGHT) else {
            continue;
        };
        if !weight.is_finite() {
            continue;
        }
        weights.insert(event.to_string(), weight);
        if let Some(ref mut set) = flagged {
            let is_flagged = entry
                .u64(FIELD_SCALER_FLAGGED)
                .or_else(|| entry.i64(FIELD_SCALER_FLAGGED).map(|v| v as u64))
                .unwrap_or(0)
                != 0;
            if is_flagged {
                set.insert(event);
            }
        }
    }
    weights
}

fn extract_toasts(asset: &Asset, value: Option<&Value>) -> Vec<ToastRow> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(entry) = asset.resolve(item) else {
            continue;
        };
        let text = entry.guid(FIELD_TOAST_TEXT);
        if text == 0 {
            continue;
        }
        let action_guid = entry.guid(FIELD_TOAST_ACTION);
        let action = (action_guid != 0).then(|| guid_hex(action_guid));
        let mut events = Vec::new();
        if let Some(Value::Array(event_items)) = entry.get(FIELD_TOAST_EVENTS) {
            for event_val in event_items {
                match event_val {
                    Value::Int(v) => events.push(*v),
                    Value::UInt(v) => {
                        if let Ok(signed) = i64::try_from(*v) {
                            events.push(signed);
                        }
                    }
                    _ => {}
                }
            }
        }
        let batch = entry.f32(FIELD_TOAST_BATCH).unwrap_or(0.0).max(0.0);
        let seconds = entry.f32(FIELD_TOAST_SECONDS).unwrap_or(0.0).max(0.0);
        let minimum = entry.f32(FIELD_TOAST_MINIMUM).unwrap_or(0.0).max(0.0);
        out.push(ToastRow {
            text: guid_hex(text),
            action,
            events,
            batch,
            seconds,
            minimum,
        });
    }
    out
}

pub fn derive(install: &Install, _out: &Path) -> Result<Vec<Output>> {
    let settings_guid = guid_from_parts(GENERIC_SETTINGS_TYPE, ONFIRE_SETTINGS_INDEX);
    let settings_asset = install.stu(settings_guid)?;
    let settings_root = settings_asset
        .instance(STU_ONFIRE_SETTINGS)
        .ok_or_else(|| asset_error("003F.054 is not STU_A1BCAB6E"))?;

    let mut flagged_set = BTreeSet::new();
    let events = extract_scalers(
        &settings_asset,
        settings_root.get(FIELD_SCALERS),
        Some(&mut flagged_set),
    );
    let toasts = extract_toasts(&settings_asset, settings_root.get(FIELD_TOASTS));

    let hero_guids = install.guids(HERO_TYPE);
    let mut heroes = BTreeMap::new();
    for (guid, result) in install.stu_all(&hero_guids) {
        let Ok(asset) = result else {
            continue;
        };
        let Some(hero) = asset.instance(STU_HERO) else {
            continue;
        };
        if hero.u64(FIELD_PLAYABLE_FLAG).unwrap_or(0) == 0 {
            continue;
        }
        let body = hero.guid(FIELD_GAMEPLAY_ENTITY);
        if body == 0 || guid_type(body) != ENTITY_TYPE {
            continue;
        }
        let overrides = extract_scalers(&asset, hero.get(FIELD_HERO_SCALERS), None);
        if !overrides.is_empty() {
            heroes.insert(guid_hex(guid), overrides);
        }
    }

    let file = GameOnFireFile {
        version: 1,
        events,
        flagged: flagged_set.into_iter().collect(),
        heroes,
        toasts,
    };
    Ok(vec![Output::json_typed(GAME_ONFIRE, &file)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_stu::{Object, Types};

    fn field_hash(name: &str) -> u32 {
        let hex = name.strip_prefix("m_").unwrap();
        u32::from_str_radix(hex, 16).unwrap()
    }

    fn make_object(class: u32, fields: Vec<(u32, Value)>) -> Object {
        let stored = fields.len();
        Object {
            class,
            fields,
            stored,
        }
    }

    #[test]
    fn extracts_scalers_flags_and_skips_non_finite_weights() {
        let h_event = field_hash(FIELD_SCALER_EVENT);
        let h_weight = field_hash(FIELD_SCALER_WEIGHT);
        let h_flag = field_hash(FIELD_SCALER_FLAGGED);

        let asset = Asset { instances: vec![] };
        let items = Value::Array(vec![
            Value::Object(Box::new(make_object(
                0x3375_2503,
                vec![
                    (h_event, Value::Int(1)),
                    (h_weight, Value::Float(10.0)),
                    (h_flag, Value::UInt(0)),
                ],
            ))),
            Value::Object(Box::new(make_object(
                0x3375_2503,
                vec![
                    (h_event, Value::Int(17)),
                    (h_weight, Value::Float(10.0)),
                    (h_flag, Value::UInt(1)),
                ],
            ))),
            Value::Object(Box::new(make_object(
                0x3375_2503,
                vec![
                    (h_event, Value::Int(7)),
                    (h_weight, Value::Float(f64::NAN)),
                    (h_flag, Value::UInt(1)),
                ],
            ))),
        ]);

        let mut flagged = BTreeSet::new();
        let weights = extract_scalers(&asset, Some(&items), Some(&mut flagged));
        assert_eq!(weights.get("1"), Some(&10.0));
        assert_eq!(weights.get("17"), Some(&10.0));
        assert!(!weights.contains_key("7"));
        assert_eq!(flagged.into_iter().collect::<Vec<_>>(), vec![17]);
    }

    #[test]
    fn extracts_toasts_and_omits_zero_text_entries() {
        let types = Types::get();
        let h_text = types
            .field_named(0xE2C3_6BB8, FIELD_TOAST_TEXT)
            .map(|f| f.hash)
            .unwrap_or(0xF1CB_3BA0);
        let h_action = types
            .field_named(0xE2C3_6BB8, FIELD_TOAST_ACTION)
            .map(|f| f.hash)
            .unwrap_or(0x4D2D_B658);
        let h_events = field_hash(FIELD_TOAST_EVENTS);
        let h_batch = field_hash(FIELD_TOAST_BATCH);
        let h_seconds = field_hash(FIELD_TOAST_SECONDS);
        let h_min = field_hash(FIELD_TOAST_MINIMUM);

        let asset = Asset { instances: vec![] };
        let items = Value::Array(vec![
            Value::Object(Box::new(make_object(
                0xE2C3_6BB8,
                vec![
                    (h_text, Value::Guid(0x0DE0_0000_0000_1C5B)),
                    (h_action, Value::Guid(0)),
                    (h_events, Value::Array(vec![Value::Int(7), Value::Int(16)])),
                    (h_batch, Value::Float(25.0)),
                    (h_seconds, Value::Float(3.5)),
                    (h_min, Value::Float(5.0)),
                ],
            ))),
            Value::Object(Box::new(make_object(
                0xE2C3_6BB8,
                vec![(h_text, Value::Guid(0))],
            ))),
        ]);

        let toasts = extract_toasts(&asset, Some(&items));
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].text, "0x0DE0000000001C5B");
        assert!(toasts[0].action.is_none());
        assert_eq!(toasts[0].events, vec![7, 16]);
        assert_eq!(toasts[0].batch, 25.0);
        assert_eq!(toasts[0].seconds, 3.5);
        assert_eq!(toasts[0].minimum, 5.0);
    }

    #[test]
    #[ignore = "tier:t3b-casc: requires ORPHEUS_GAME_DIR"]
    fn derives_onfire_table_from_casc() {
        let game_dir = std::path::PathBuf::from(std::env::var_os("ORPHEUS_GAME_DIR").unwrap());
        let install = Install::open_any_locale(&game_dir).unwrap();
        let outputs = derive(&install, Path::new(".")).unwrap();
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].path, GAME_ONFIRE);
        let parsed: serde_json::Value = serde_json::from_slice(&outputs[0].bytes).unwrap();
        assert_eq!(parsed["version"], 1);
        assert!(!parsed["events"].as_object().unwrap().is_empty());
        assert!(!parsed["flagged"].as_array().unwrap().is_empty());
        assert!(!parsed["heroes"].as_object().unwrap().is_empty());
        assert!(!parsed["toasts"].as_array().unwrap().is_empty());
    }
}
