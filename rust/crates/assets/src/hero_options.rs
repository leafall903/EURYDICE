//! Pure-Rust derivation of:
//! - `data/game_heroptions_174.json` (version 2: global `0x0` and per-hero `0x02E...`
//!   hero option IDs, `kind`, `default`, and `choices`)
//! - `data/player_settings_174.json` (`0x0C880000000000E0` `STUEnumeration` player
//!   setting defaults with `id`, `type`, and `default`)
//!
//! Provenance:
//! - Schema & behavior compared against OpenWatch snapshot
//!   (`internal/game/stu/graphmap/herocontrols.go`,
//!   `internal/game/heroptions/heroptions.go`,
//!   `internal/game/playersettings/playersettings.go`,
//!   `data/game_heroptions_174.json`,
//!   `data/player_settings_174.json`).
//! - Implemented generically in pure Rust using `orpheus-stu` typed field/class
//!   schemas with zero hardcoded hero GUIDs, setting IDs, or default values.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use orpheus_stu::{Asset, Object, Types, Value};
use serde_json::{Map, Number, Value as Json, json};

use crate::{Install, Output, Result, asset_error, guid_from_parts, guid_hex, guid_type};

pub const GAME_HEROPTIONS: &str = "data/game_heroptions_174.json";
pub const PLAYER_SETTINGS: &str = "data/player_settings_174.json";

/// Schema version matching `heroptions::Load` (`data/game_heroptions_174.json`).
const HERO_OPTIONS_VERSION: u32 = 2;

/// Sentinel hero key for options shared across every hero (`STUGenericSettings_HeroSettings.m_142A3CA9`).
const GLOBAL_HERO_GUID: u64 = 0;

const GENERIC_SETTINGS_TYPE: u16 = 0x054;
const IDENTIFIER_TYPE: u16 = 0x01C;
const ENUMERATION_TYPE: u16 = 0x114;
const PLAYER_SETTINGS_TABLE_INDEX: u64 = 0xE0;

// Verified against `rust/crates/stu/data/types.txt` for build 104319.
const STU_HERO_SETTINGS: u32 = 0x6021_C7EC;
const STU_HERO_SETTING_BOOL: u32 = 0xEADA_21EC;
const STU_HERO_SETTING_FLOAT: u32 = 0x76B1_DB1F;
const STU_HERO_SETTING_IDENTIFIER: u32 = 0x90A5_0AC1;

const FIELD_GLOBAL_SETTINGS: u32 = 0x142A_3CA9;
const FIELD_HERO_SPECIFIC_SETTINGS: u32 = 0xFC1F_FB1E;
const FIELD_HERO: u32 = 0x37AB_13D3;
const FIELD_SETTINGS: u32 = 0x2731_5EFA;
const FIELD_IDENTIFIER: u32 = 0x4D2D_B658;
const FIELD_DEFAULT: u32 = 0x45A7_A69C;
const FIELD_DEFAULT_VALUE: u32 = 0xBA10_B1B7;
const FIELD_VALUE: u32 = 0x07DD_813E;
const FIELD_ENTRIES: u32 = 0x16B4_863C;
const FIELD_ID: u32 = 0x11B4_7C68;

const PLAYER_SETTINGS_COMMENT: &str = "0x0C880000000000E0 (STUEnumeration): player settings default values for keys with no saved value.";

#[derive(Debug, Clone, PartialEq)]
enum HeroOption {
    Bool {
        default: u8,
    },
    Float {
        default: f32,
    },
    Identifier {
        default: Option<u64>,
        choices: Vec<u64>,
    },
}

impl HeroOption {
    fn to_json(&self) -> Json {
        match self {
            Self::Bool { default } => json!({
                "kind": "bool",
                "default": *default,
            }),
            Self::Float { default } => json!({
                "kind": "float",
                "default": float_to_json(*default),
            }),
            Self::Identifier { default, choices } => json!({
                "kind": "identifier",
                "default": default.map(guid_hex),
                "choices": choices.iter().map(|&g| guid_hex(g)).collect::<Vec<_>>(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct PlayerSetting {
    id: u64,
    kind: &'static str,
    default: Json,
}

impl PlayerSetting {
    fn to_json(&self) -> Json {
        json!({
            "id": guid_hex(self.id),
            "type": self.kind,
            "default": self.default.clone(),
        })
    }
}

pub fn derive(install: &Install, _out: &Path) -> Result<Vec<Output>> {
    let settings_guids = install.guids(GENERIC_SETTINGS_TYPE);
    let hero_assets: Vec<Asset> = install
        .stu_all(&settings_guids)
        .into_iter()
        .filter_map(|(_guid, res)| res.ok())
        .collect();
    let hero_options_json = extract_hero_options_from_assets(&hero_assets)?;

    let table_guid = guid_from_parts(ENUMERATION_TYPE, PLAYER_SETTINGS_TABLE_INDEX);
    let table_asset = install.stu(table_guid)?;
    let player_settings_json = extract_player_settings_from_asset(table_guid, &table_asset)?;

    Ok(vec![
        Output::json(GAME_HEROPTIONS, &hero_options_json),
        Output::json(PLAYER_SETTINGS, &player_settings_json),
    ])
}

/// Extract version-2 `game_heroptions_174.json` from decoded `0x054` assets.
fn extract_hero_options_from_assets(assets: &[Asset]) -> Result<Json> {
    let mut by_hero: BTreeMap<u64, BTreeMap<u32, HeroOption>> = BTreeMap::new();

    for asset in assets {
        let Some(root) = asset.instance(STU_HERO_SETTINGS) else {
            continue;
        };

        if let Some(Value::Array(items)) = field(root, FIELD_GLOBAL_SETTINGS) {
            let global = extract_option_list(asset, items);
            if !global.is_empty() {
                by_hero.entry(GLOBAL_HERO_GUID).or_default().extend(global);
            }
        }

        if let Some(Value::Array(entries)) = field(root, FIELD_HERO_SPECIFIC_SETTINGS) {
            for item in entries {
                let Some(entry) = asset.resolve(item) else {
                    continue;
                };
                let hero_guid = guid_field(entry, FIELD_HERO);
                if hero_guid == 0 {
                    continue;
                }
                let Some(Value::Array(settings)) = field(entry, FIELD_SETTINGS) else {
                    continue;
                };
                let parsed = extract_option_list(asset, settings);
                if !parsed.is_empty() {
                    by_hero.entry(hero_guid).or_default().extend(parsed);
                }
            }
        }
    }

    if by_hero.is_empty() {
        return Err(asset_error(
            "no STUGenericSettings_HeroSettings options derived from 0x054 assets",
        ));
    }

    Ok(build_hero_options_json(&by_hero))
}

fn extract_option_list(asset: &Asset, items: &[Value]) -> BTreeMap<u32, HeroOption> {
    let mut out = BTreeMap::new();
    for item in items {
        let Some(setting) = asset.resolve(item) else {
            continue;
        };
        let id = guid_field(setting, FIELD_IDENTIFIER);
        if id == 0 {
            continue;
        }
        let option_id = (id & 0xFFFF_FFFF) as u32;
        if let Some(option) = parse_hero_option(asset, setting) {
            out.insert(option_id, option);
        }
    }
    out
}

fn parse_hero_option(asset: &Asset, setting: &Object) -> Option<HeroOption> {
    match setting.class {
        STU_HERO_SETTING_BOOL => {
            let default = match field(setting, FIELD_DEFAULT) {
                Some(Value::UInt(v)) => u8::from(*v != 0),
                Some(Value::Int(v)) => u8::from(*v != 0),
                None => 0,
                _ => return None,
            };
            Some(HeroOption::Bool { default })
        }
        STU_HERO_SETTING_FLOAT => {
            let default = match field(setting, FIELD_DEFAULT) {
                Some(Value::Float(v)) if v.is_finite() => *v as f32,
                Some(Value::Int(v)) => *v as f32,
                Some(Value::UInt(v)) => *v as f32,
                None => 0.0,
                _ => return None,
            };
            if !default.is_finite() {
                return None;
            }
            Some(HeroOption::Float { default })
        }
        STU_HERO_SETTING_IDENTIFIER => {
            let default = match guid_field(setting, FIELD_DEFAULT) {
                0 => None,
                g => Some(g),
            };
            let mut choices = Vec::new();
            let mut seen = BTreeSet::new();
            if let Some(Value::Array(entries)) = field(setting, FIELD_ENTRIES) {
                for entry in entries {
                    let Some(obj) = asset.resolve(entry) else {
                        continue;
                    };
                    let choice_guid = guid_field(obj, FIELD_ID);
                    if choice_guid != 0 && seen.insert(choice_guid) {
                        choices.push(choice_guid);
                    }
                }
            }
            Some(HeroOption::Identifier { default, choices })
        }
        _ => None,
    }
}

fn build_hero_options_json(by_hero: &BTreeMap<u64, BTreeMap<u32, HeroOption>>) -> Json {
    let mut heroes = Map::new();
    for (&hero_guid, options) in by_hero {
        let mut opts_map = Map::new();
        for (&opt_id, opt) in options {
            opts_map.insert(opt_id.to_string(), opt.to_json());
        }
        heroes.insert(guid_hex(hero_guid), Json::Object(opts_map));
    }
    json!({
        "version": HERO_OPTIONS_VERSION,
        "heroes": heroes,
    })
}

/// Extract `player_settings_174.json` from a decoded `0x0C880000000000E0`
/// (`STUEnumeration`) asset in table order.
fn extract_player_settings_from_asset(table_guid: u64, asset: &Asset) -> Result<Json> {
    let root = asset.root().ok_or_else(|| {
        asset_error(format!(
            "{} has no decoded root instance",
            guid_hex(table_guid)
        ))
    })?;

    let items = find_enumeration_options(asset, root).ok_or_else(|| {
        asset_error(format!(
            "{} contains no STUEnumeration option entries",
            guid_hex(table_guid)
        ))
    })?;

    let mut settings = Vec::new();
    let mut seen = BTreeSet::new();
    for item in items {
        let Some(entry) = asset.resolve(item) else {
            continue;
        };
        let Some(setting) = parse_player_setting(asset, entry) else {
            continue;
        };
        if seen.insert(setting.id) {
            settings.push(setting.to_json());
        }
    }

    if settings.is_empty() {
        return Err(asset_error(format!(
            "{} yielded zero player setting entries",
            guid_hex(table_guid)
        )));
    }

    Ok(json!({
        "_": PLAYER_SETTINGS_COMMENT,
        "table": guid_hex(table_guid),
        "settings": settings,
    }))
}

/// Locate the option array on an enumeration root: prefer `m_options` when
/// known in the type table, otherwise pick the first array whose resolved
/// elements carry a `0x01C` identifier GUID.
fn find_enumeration_options<'a>(asset: &'a Asset, root: &'a Object) -> Option<&'a [Value]> {
    if let Some(Value::Array(items)) = root.get("m_options") {
        if !items.is_empty() {
            return Some(items.as_slice());
        }
    }
    root.fields.iter().find_map(|(_, val)| {
        let Value::Array(items) = val else {
            return None;
        };
        let has_identifier = items.iter().any(|item| {
            asset
                .resolve(item)
                .is_some_and(|obj| find_identifier_guid(obj) != 0)
        });
        has_identifier.then_some(items.as_slice())
    })
}

fn parse_player_setting(asset: &Asset, entry: &Object) -> Option<PlayerSetting> {
    let id = find_identifier_guid(entry);
    if id == 0 {
        return None;
    }

    let (target_obj, field_hash, value) = find_setting_default_field(asset, entry)?;
    let schema_type = Types::get()
        .field(target_obj.class, field_hash)
        .map(|f| f.type_name);

    let (kind, default) = match (schema_type, value) {
        (Some("byte" | "bool"), Value::UInt(v)) => ("bool", Json::from(u8::from(*v != 0))),
        (Some("byte" | "bool"), Value::Int(v)) => ("bool", Json::from(u8::from(*v != 0))),
        (Some("float" | "double"), Value::Float(v)) if v.is_finite() => {
            ("float", float_to_json(*v as f32))
        }
        (Some("float" | "double"), Value::Int(v)) => ("float", float_to_json(*v as f32)),
        (Some("float" | "double"), Value::UInt(v)) => ("float", float_to_json(*v as f32)),
        (Some("int" | "uint" | "short" | "ushort" | "long" | "ulong"), Value::Int(v)) => {
            ("int", Json::from(*v))
        }
        (Some("int" | "uint" | "short" | "ushort" | "long" | "ulong"), Value::UInt(v)) => {
            ("int", Json::from(*v))
        }
        (_, Value::Float(v)) if v.is_finite() => ("float", float_to_json(*v as f32)),
        (_, Value::Int(v)) => ("int", Json::from(*v)),
        (_, Value::UInt(v)) => ("int", Json::from(*v)),
        _ => return None,
    };

    Some(PlayerSetting { id, kind, default })
}

fn find_identifier_guid(obj: &Object) -> u64 {
    for hash in [FIELD_ID, FIELD_IDENTIFIER] {
        let g = guid_field(obj, hash);
        if g != 0 && guid_type(g) == IDENTIFIER_TYPE {
            return g;
        }
    }
    for (_, val) in &obj.fields {
        if let Value::Guid(g) = *val {
            if g != 0 && guid_type(g) == IDENTIFIER_TYPE {
                return g;
            }
        }
    }
    0
}

fn find_setting_default_field<'a>(
    asset: &'a Asset,
    obj: &'a Object,
) -> Option<(&'a Object, u32, &'a Value)> {
    // Direct scalar default field on the entry itself.
    for hash in [FIELD_DEFAULT, FIELD_VALUE, FIELD_DEFAULT_VALUE] {
        if let Some(val) = field(obj, hash) {
            if matches!(val, Value::Float(_) | Value::Int(_) | Value::UInt(_)) {
                return Some((obj, hash, val));
            }
        }
    }
    if let Some((hash, val)) = obj
        .fields
        .iter()
        .find(|(_, val)| matches!(val, Value::Float(_) | Value::Int(_) | Value::UInt(_)))
    {
        return Some((obj, *hash, val));
    }

    // Retail 104319 `0x0C880000000000E0`: each entry holds an array of property
    // objects whose `FIELD_VALUE` (`0x07DD813E`) points to a typed default
    // value instance (e.g. bool/int/float wrapper), skipping text/metadata refs.
    for (_, field_val) in &obj.fields {
        let Value::Array(props) = field_val else {
            continue;
        };
        for prop in props {
            let Some(prop_obj) = asset.resolve(prop) else {
                continue;
            };
            let Some(val_ref) = field(prop_obj, FIELD_VALUE) else {
                continue;
            };
            let Some(val_obj) = asset.resolve(val_ref) else {
                continue;
            };
            if let Some(val) = field(val_obj, FIELD_VALUE) {
                if matches!(val, Value::Float(_) | Value::Int(_) | Value::UInt(_)) {
                    return Some((val_obj, FIELD_VALUE, val));
                }
            }
        }
    }
    None
}

fn field(obj: &Object, hash: u32) -> Option<&Value> {
    obj.fields
        .iter()
        .find(|(field_hash, _)| *field_hash == hash)
        .map(|(_, value)| value)
}

fn guid_field(obj: &Object, hash: u32) -> u64 {
    match field(obj, hash) {
        Some(Value::Guid(guid)) => *guid,
        _ => 0,
    }
}

fn float_to_json(value: f32) -> Json {
    if !value.is_finite() {
        return Json::Null;
    }
    let normalized = if value == 0.0 { 0.0_f32 } else { value };
    let as_f64 = f64::from(normalized);
    if normalized.fract() == 0.0 && as_f64 >= i64::MIN as f64 && as_f64 <= i64::MAX as f64 {
        Json::from(normalized as i64)
    } else {
        Number::from_f64(as_f64).map_or(Json::Null, Json::Number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STU_HERO_SPECIFIC_SETTINGS: u32 = 0x24DF_4688;
    const STU_IDENTIFIER_ENTRY: u32 = 0x8811_A9AC;
    const STU_SETTING_INT_SAMPLE: u32 = 0x1187_86E9;
    const STU_SETTING_FLOAT_SAMPLE: u32 = 0xA499_C365;
    const SYNTHETIC_ENUM_ROOT: u32 = 0xDEAD_0001;
    const SYNTHETIC_OPTIONS_FIELD: u32 = 0xDEAD_0002;

    fn make_hero_settings_asset(
        global: Vec<Object>,
        hero_entries: Vec<(u64, Vec<Object>)>,
    ) -> Asset {
        let mut instances: Vec<Option<Object>> = Vec::new();
        instances.push(None); // root placeholder at index 0

        let mut global_refs = Vec::new();
        for opt in global {
            let idx = instances.len();
            instances.push(Some(opt));
            global_refs.push(Value::Instance(idx));
        }

        let mut specific_vals = Vec::new();
        for (hero_guid, settings) in hero_entries {
            let mut setting_refs = Vec::new();
            for opt in settings {
                let idx = instances.len();
                instances.push(Some(opt));
                setting_refs.push(Value::Instance(idx));
            }
            specific_vals.push(Value::Object(Object::new(
                STU_HERO_SPECIFIC_SETTINGS,
                vec![
                    (FIELD_HERO, Value::Guid(hero_guid)),
                    (FIELD_SETTINGS, Value::Array(setting_refs)),
                ],
            )));
        }

        instances[0] = Some(Object::new(
            STU_HERO_SETTINGS,
            vec![
                (FIELD_GLOBAL_SETTINGS, Value::Array(global_refs)),
                (FIELD_HERO_SPECIFIC_SETTINGS, Value::Array(specific_vals)),
            ],
        ));
        Asset { instances }
    }

    fn bool_setting(id: u64, default: u64) -> Object {
        Object::new(
            STU_HERO_SETTING_BOOL,
            vec![
                (FIELD_IDENTIFIER, Value::Guid(id)),
                (FIELD_DEFAULT, Value::UInt(default)),
            ],
        )
    }

    fn float_setting(id: u64, default: f64) -> Object {
        Object::new(
            STU_HERO_SETTING_FLOAT,
            vec![
                (FIELD_IDENTIFIER, Value::Guid(id)),
                (FIELD_DEFAULT, Value::Float(default)),
            ],
        )
    }

    fn identifier_setting(id: u64, default: u64, choices: &[u64]) -> Object {
        let entry_objs = choices
            .iter()
            .map(|&c| {
                Value::Object(Object::new(
                    STU_IDENTIFIER_ENTRY,
                    vec![(FIELD_ID, Value::Guid(c))],
                ))
            })
            .collect();
        Object::new(
            STU_HERO_SETTING_IDENTIFIER,
            vec![
                (FIELD_IDENTIFIER, Value::Guid(id)),
                (FIELD_DEFAULT, Value::Guid(default)),
                (FIELD_ENTRIES, Value::Array(entry_objs)),
            ],
        )
    }

    #[test]
    fn extracts_global_and_per_hero_options_sorted_deterministically() {
        let hero_b = 0x02E0_0000_0000_000A;
        let hero_a = 0x02E0_0000_0000_0004;
        let opt_global_null = guid_from_parts(IDENTIFIER_TYPE, 8336);
        let opt_global_def = guid_from_parts(IDENTIFIER_TYPE, 27568);
        let c1 = guid_from_parts(IDENTIFIER_TYPE, 0x6BAC);
        let c2 = guid_from_parts(IDENTIFIER_TYPE, 0x6BBB);
        let c3 = guid_from_parts(IDENTIFIER_TYPE, 0x6BAE);

        let asset = make_hero_settings_asset(
            vec![
                identifier_setting(opt_global_null, 0, &[c1, c2, c1]),
                identifier_setting(opt_global_def, c1, &[c1, c2, c3]),
            ],
            vec![
                // Intentionally unsorted hero order and unsorted option IDs.
                (
                    hero_b,
                    vec![
                        bool_setting(guid_from_parts(IDENTIFIER_TYPE, 27203), 0),
                        float_setting(guid_from_parts(IDENTIFIER_TYPE, 9585), 1.0),
                        float_setting(guid_from_parts(IDENTIFIER_TYPE, 7648), 0.25),
                    ],
                ),
                (
                    hero_a,
                    vec![
                        bool_setting(guid_from_parts(IDENTIFIER_TYPE, 39095), 0),
                        bool_setting(guid_from_parts(IDENTIFIER_TYPE, 7650), 1),
                        float_setting(guid_from_parts(IDENTIFIER_TYPE, 9582), -0.0),
                        // Ignored: zero identifier
                        bool_setting(0, 1),
                        // Ignored: unknown class
                        Object::new(0x1234_5678, vec![(FIELD_IDENTIFIER, Value::Guid(999))]),
                    ],
                ),
            ],
        );

        let out_a = extract_hero_options_from_assets(&[asset]).unwrap();
        assert_eq!(out_a["version"], 2);

        let hero_keys: Vec<&String> = out_a["heroes"].as_object().unwrap().keys().collect();
        assert_eq!(
            hero_keys,
            vec![
                "0x0000000000000000",
                "0x02E0000000000004",
                "0x02E000000000000A"
            ]
        );

        // Global choices preserve authored order and deduplicate.
        let g8336 = &out_a["heroes"]["0x0000000000000000"]["8336"];
        assert_eq!(g8336["kind"], "identifier");
        assert!(g8336["default"].is_null());
        assert_eq!(g8336["choices"], json!([guid_hex(c1), guid_hex(c2)]));

        let g27568 = &out_a["heroes"]["0x0000000000000000"]["27568"];
        assert_eq!(g27568["kind"], "identifier");
        assert_eq!(g27568["default"], guid_hex(c1));
        assert_eq!(
            g27568["choices"],
            json!([guid_hex(c1), guid_hex(c2), guid_hex(c3)])
        );

        // `serde_json::Map` stores string keys in deterministic BTreeMap (lexicographic) order.
        let a_keys: Vec<&String> = out_a["heroes"]["0x02E0000000000004"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(a_keys, vec!["39095", "7650", "9582"]);
        assert_eq!(
            out_a["heroes"]["0x02E0000000000004"]["7650"],
            json!({"kind": "bool", "default": 1})
        );
        assert_eq!(
            out_a["heroes"]["0x02E0000000000004"]["9582"],
            json!({"kind": "float", "default": 0})
        );
        assert_eq!(
            out_a["heroes"]["0x02E000000000000A"]["7648"],
            json!({"kind": "float", "default": 0.25})
        );
        assert_eq!(
            out_a["heroes"]["0x02E000000000000A"]["9585"],
            json!({"kind": "float", "default": 1})
        );
    }

    #[test]
    fn hero_options_defaults_and_invalid_values() {
        let id_bool = guid_from_parts(IDENTIFIER_TYPE, 100);
        let id_float = guid_from_parts(IDENTIFIER_TYPE, 101);
        let id_nan = guid_from_parts(IDENTIFIER_TYPE, 102);
        let id_ident = guid_from_parts(IDENTIFIER_TYPE, 103);

        let asset = make_hero_settings_asset(
            vec![
                Object::new(
                    STU_HERO_SETTING_BOOL,
                    vec![(FIELD_IDENTIFIER, Value::Guid(id_bool))],
                ),
                Object::new(
                    STU_HERO_SETTING_FLOAT,
                    vec![(FIELD_IDENTIFIER, Value::Guid(id_float))],
                ),
                Object::new(
                    STU_HERO_SETTING_FLOAT,
                    vec![
                        (FIELD_IDENTIFIER, Value::Guid(id_nan)),
                        (FIELD_DEFAULT, Value::Float(f64::NAN)),
                    ],
                ),
                Object::new(
                    STU_HERO_SETTING_IDENTIFIER,
                    vec![(FIELD_IDENTIFIER, Value::Guid(id_ident))],
                ),
            ],
            vec![(0x02E0_0000_0000_00FF, vec![])],
        );

        let out = extract_hero_options_from_assets(&[asset]).unwrap();
        let global = out["heroes"]["0x0000000000000000"].as_object().unwrap();
        assert_eq!(global["100"], json!({"kind": "bool", "default": 0}));
        assert_eq!(global["101"], json!({"kind": "float", "default": 0}));
        assert!(!global.contains_key("102"), "NaN float must be dropped");
        assert_eq!(
            global["103"],
            json!({"kind": "identifier", "default": null, "choices": []})
        );
        assert!(
            !out["heroes"]
                .as_object()
                .unwrap()
                .contains_key("0x02E00000000000FF"),
            "hero with no options must be omitted"
        );
    }

    #[test]
    fn hero_options_errors_when_no_settings_found() {
        let empty = Asset {
            instances: vec![Some(Object::new(0x1111_2222, vec![]))],
        };
        assert!(extract_hero_options_from_assets(&[empty]).is_err());
    }

    #[test]
    fn extracts_player_settings_bool_int_float_preserving_order() {
        let table_guid = guid_from_parts(ENUMERATION_TYPE, PLAYER_SETTINGS_TABLE_INDEX);
        assert_eq!(table_guid, 0x0C88_0000_0000_00E0);

        let id_bool = guid_from_parts(IDENTIFIER_TYPE, 0x614D);
        let id_int = guid_from_parts(IDENTIFIER_TYPE, 0x614E);
        let id_float = guid_from_parts(IDENTIFIER_TYPE, 0x68D2);

        let asset = Asset {
            instances: vec![Some(Object::new(
                SYNTHETIC_ENUM_ROOT,
                vec![(
                    SYNTHETIC_OPTIONS_FIELD,
                    Value::Array(vec![
                        Value::Object(Object::new(
                            STU_HERO_SETTING_BOOL,
                            vec![
                                (FIELD_ID, Value::Guid(id_bool)),
                                (FIELD_DEFAULT, Value::UInt(1)),
                            ],
                        )),
                        Value::Object(Object::new(
                            STU_SETTING_INT_SAMPLE,
                            vec![
                                (FIELD_ID, Value::Guid(id_int)),
                                (FIELD_DEFAULT, Value::Int(1)),
                            ],
                        )),
                        // Duplicate id_bool must be deduplicated keeping the first entry.
                        Value::Object(Object::new(
                            STU_HERO_SETTING_BOOL,
                            vec![
                                (FIELD_ID, Value::Guid(id_bool)),
                                (FIELD_DEFAULT, Value::UInt(0)),
                            ],
                        )),
                        Value::Object(Object::new(
                            STU_SETTING_FLOAT_SAMPLE,
                            vec![
                                (FIELD_ID, Value::Guid(id_float)),
                                (FIELD_DEFAULT, Value::Float(1.0)),
                            ],
                        )),
                    ]),
                )],
            ))],
        };

        let out = extract_player_settings_from_asset(table_guid, &asset).unwrap();
        assert_eq!(out["table"], "0x0C880000000000E0");
        assert_eq!(out["_"], PLAYER_SETTINGS_COMMENT);
        assert_eq!(
            out["settings"],
            json!([
                {"id": guid_hex(id_bool), "type": "bool", "default": 1},
                {"id": guid_hex(id_int), "type": "int", "default": 1},
                {"id": guid_hex(id_float), "type": "float", "default": 1},
            ])
        );
    }

    #[test]
    fn player_settings_rejects_empty_or_non_identifier_assets() {
        let table_guid = guid_from_parts(ENUMERATION_TYPE, PLAYER_SETTINGS_TABLE_INDEX);
        let empty = Asset { instances: vec![] };
        assert!(extract_player_settings_from_asset(table_guid, &empty).is_err());

        let wrong_type = Asset {
            instances: vec![Some(Object::new(
                SYNTHETIC_ENUM_ROOT,
                vec![(
                    SYNTHETIC_OPTIONS_FIELD,
                    Value::Array(vec![Value::Object(Object::new(
                        STU_SETTING_INT_SAMPLE,
                        vec![
                            (FIELD_ID, Value::Guid(guid_from_parts(0x075, 1))),
                            (FIELD_DEFAULT, Value::Int(5)),
                        ],
                    ))]),
                )],
            ))],
        };
        assert!(extract_player_settings_from_asset(table_guid, &wrong_type).is_err());
    }

    #[test]
    fn output_serialization_is_byte_identical_across_repeated_runs() {
        let asset = make_hero_settings_asset(
            vec![bool_setting(guid_from_parts(IDENTIFIER_TYPE, 8336), 1)],
            vec![(
                0x02E0_0000_0000_0004,
                vec![float_setting(guid_from_parts(IDENTIFIER_TYPE, 9582), 1.0)],
            )],
        );
        let first = Output::json(
            GAME_HEROPTIONS,
            &extract_hero_options_from_assets(&[asset]).unwrap(),
        );
        let asset2 = make_hero_settings_asset(
            vec![bool_setting(guid_from_parts(IDENTIFIER_TYPE, 8336), 1)],
            vec![(
                0x02E0_0000_0000_0004,
                vec![float_setting(guid_from_parts(IDENTIFIER_TYPE, 9582), 1.0)],
            )],
        );
        let second = Output::json(
            GAME_HEROPTIONS,
            &extract_hero_options_from_assets(&[asset2]).unwrap(),
        );
        assert_eq!(first.bytes, second.bytes);
        assert_eq!(first.path, GAME_HEROPTIONS);
        assert_eq!(PLAYER_SETTINGS, "data/player_settings_174.json");
    }

    #[test]
    #[ignore = "tier:t3b-casc: requires ORPHEUS_GAME_DIR"]
    fn derives_hero_options_and_player_settings_from_casc() {
        let game_dir = std::path::PathBuf::from(std::env::var_os("ORPHEUS_GAME_DIR").unwrap());
        let install = Install::open_any_locale(&game_dir).unwrap();
        let first = derive(&install, Path::new(".")).unwrap();
        let second = derive(&install, Path::new(".")).unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].path, GAME_HEROPTIONS);
        assert_eq!(first[1].path, PLAYER_SETTINGS);
        assert_eq!(first[0].bytes, second[0].bytes);
        assert_eq!(first[1].bytes, second[1].bytes);
    }
}
