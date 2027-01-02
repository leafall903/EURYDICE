//! Workshop Extensions catalogue (`0x0CA00000000001D5`, root class
//! `STU_ACDD45D0` / `STUGenericSettingsCustomGameExtensions`) and localized
//! display names (`data/workshop_extensions_174.json`).
//!
//! Provenance:
//! - STU schema hashes verified against build 104319 `rust/crates/stu/data/types.txt`.
//! - Data model and 20300 GameSetup `+0x48` wire semantics cross-referenced with
//!   OpenWatch `docs/WORKSHOP.md` §3m and `internal/game/workshop/catalogue.go`
//!   (`LicenseRef-OpenWatch-Snapshot-1.0`).
//! - Zero hardcoded extension names and no artificial count cap: every entry in
//!   `m_extensions` is emitted generically from the install's STU asset.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

use orpheus_casc::{Game, Storage};
use orpheus_stu::{Asset, Object, Value};
use serde::{Deserialize, Serialize};

use crate::{Install, Output, Result, asset_error, install::read_strings};

pub const WORKSHOP_EXTENSIONS: &str = "data/workshop_extensions_174.json";

const ENGLISH: &str = "enUS";

const GENERIC_SETTINGS_TYPE: u16 = 0x054;
/// `STUGenericSettingsCustomGameExtensions` (`STU_ACDD45D0` in build 104319 `types.txt`).
const STU_WORKSHOP_EXTENSIONS: u32 = 0xACDD_45D0;
/// `m_extensions` (`STU_FF3F2BF5[]` inline array on `STU_ACDD45D0`).
const EXTENSIONS_FIELD: u32 = 0x8639_7C09;
/// `m_identifier` (`teStructuredDataAssetRef<STUIdentifier>`); low 32 bits are the
/// GameSetup rule-tree `+0x48` extension identifier sent in 20300.
const IDENTIFIER_FIELD: u32 = 0x4D2D_B658;
/// `m_displayName` (`teStructuredDataAssetRef<STUUXDisplayText>`).
const DISPLAY_NAME_FIELD: u32 = 0x5DB9_1CE2;
/// `m_description` (`teStructuredDataAssetRef<STUUXDisplayText>`).
const DESCRIPTION_FIELD: u32 = 0xCA7E_6EDC;
/// Extension slot cost (`int` on `STU_FF3F2BF5`).
const COST_FIELD: u32 = 0x925E_7392;
/// `m_assets` (`STU_611C97A9[]` inline array of extension enum members on `STU_FF3F2BF5`).
const ASSETS_FIELD: u32 = 0x3D83_C363;
/// `m_asset` (`teStructuredDataAssetRef<STU_611C97A9>` on `STU_611C97A9`).
const ASSET_FIELD: u32 = 0xA5F1_C73C;
/// `m_enumIdentifier` (`teStructuredDataAssetRef<STUIdentifier>` on `STU_611C97A9`).
const ENUM_IDENTIFIER_FIELD: u32 = 0x7533_CD4C;

/// Full Workshop Extensions catalogue derived from `0x054` / `STU_ACDD45D0`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkshopExtensionCatalog {
    pub extensions: Vec<WorkshopExtension>,
}

/// One Workshop Extension entry (`STUCGLogicExtension` / `STU_FF3F2BF5`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkshopExtension {
    /// Low 32 bits of `m_identifier`, matching the 20300 GameSetup `+0x48` list.
    pub id: u32,
    /// Full 64-bit `m_identifier` GUID (`0x...`).
    pub guid: String,
    /// `m_displayName` string GUID (`0x...`).
    pub name_guid: String,
    /// English display name, or empty if the install has no text for `name_guid`.
    pub name: String,
    /// Non-English locale display names that differ from English.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub localized_names: BTreeMap<String, String>,
    /// Optional `m_description` string GUID (`0x...`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description_guid: String,
    /// Authored extension cost from the STU record.
    #[serde(default)]
    pub cost: i64,
    /// Enum member assets enabled by this extension (`m_assets`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<WorkshopExtensionAsset>,
}

/// One effect/asset enum member added by a Workshop Extension (`STU_611C97A9`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkshopExtensionAsset {
    /// Full 64-bit `m_asset` GUID (`0x...`).
    pub asset_guid: String,
    /// Target Workshop enum identifier GUID (`m_enumIdentifier`, `0x...`).
    pub enum_guid: String,
    /// `m_displayName` string GUID (`0x...`).
    pub name_guid: String,
    /// English display name, or empty if unresolved.
    pub name: String,
    /// Optional `m_description` string GUID (`0x...`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description_guid: String,
}

pub fn derive(install: &Install, _out: &Path) -> Result<Vec<Output>> {
    let (mut extensions, name_guids) = read_extensions(install)?;
    if !name_guids.is_empty() {
        let casc = |error| asset_error(format!("{}: {error}", install.root().display()));
        let storage = Storage::open(install.root()).map_err(casc)?;
        let (locales, _) = Game::available_locales(&storage).map_err(casc)?;
        for locale in locales.into_iter().filter(|locale| locale != ENGLISH) {
            let game = Game::open_locales(install.root(), &locale, install.speech_locale())
                .map_err(casc)?;
            let texts = read_strings(&game, &name_guids);
            apply_localized_names(&mut extensions, &name_guids, &locale, &texts);
        }
    }
    let catalog = WorkshopExtensionCatalog { extensions };
    Ok(vec![Output::json_typed(WORKSHOP_EXTENSIONS, &catalog)])
}

/// Build a case-preserving name -> wire `u32` ID lookup map covering English and
/// every localized display name present in `catalog`.
pub fn name_to_id_map(catalog: &WorkshopExtensionCatalog) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    for ext in &catalog.extensions {
        if !ext.name.trim().is_empty() {
            out.entry(ext.name.trim().to_owned()).or_insert(ext.id);
        }
        for localized in ext.localized_names.values() {
            let trimmed = localized.trim();
            if !trimmed.is_empty() {
                out.entry(trimmed.to_owned()).or_insert(ext.id);
            }
        }
    }
    out
}

/// Extract all `WorkshopExtension` entries from a decoded `STU_ACDD45D0` object.
///
/// Entries with a zero `m_identifier` are skipped, and duplicate low-32-bit wire
/// IDs are deduplicated keeping the first authored entry.
pub fn extract_extensions_from_object(
    asset: &Asset,
    root: &Object,
    english: impl Fn(u64) -> Option<String>,
) -> Vec<WorkshopExtension> {
    let Some(Value::Array(items)) = field(root, EXTENSIONS_FIELD) else {
        return Vec::new();
    };
    let mut seen_ids = BTreeSet::new();
    let mut out = Vec::new();
    for item in items.iter().filter_map(|item| asset.resolve(item)) {
        let ident = guid_field(item, IDENTIFIER_FIELD);
        let id = ident as u32;
        if ident == 0 || id == 0 || !seen_ids.insert(id) {
            continue;
        }
        let name_guid = guid_field(item, DISPLAY_NAME_FIELD);
        let desc_guid = guid_field(item, DESCRIPTION_FIELD);
        let name = resolve_text(name_guid, &english);
        let cost = int_field(item, COST_FIELD);
        let assets = extract_extension_assets(asset, item, &english);
        out.push(WorkshopExtension {
            id,
            guid: format_guid(ident),
            name_guid: format_guid(name_guid),
            name,
            localized_names: BTreeMap::new(),
            description_guid: format_optional_guid(desc_guid),
            cost,
            assets,
        });
    }
    out
}

fn read_extensions(install: &Install) -> Result<(Vec<WorkshopExtension>, Vec<u64>)> {
    let mut extensions = Vec::new();
    let mut name_guids = Vec::new();
    let mut seen_guids = BTreeSet::new();
    let mut found_catalogue = false;
    for (_, asset) in install.stu_all(&install.guids(GENERIC_SETTINGS_TYPE)) {
        let Ok(asset) = asset else {
            continue;
        };
        let Some(root) = asset.root() else {
            continue;
        };
        if root.class != STU_WORKSHOP_EXTENSIONS {
            continue;
        }
        found_catalogue = true;
        let Some(Value::Array(items)) = field(root, EXTENSIONS_FIELD) else {
            continue;
        };
        for item in items.iter().filter_map(|item| asset.resolve(item)) {
            let guid = guid_field(item, DISPLAY_NAME_FIELD);
            if guid != 0 && seen_guids.insert(guid) {
                name_guids.push(guid);
            }
        }
        let extracted =
            extract_extensions_from_object(&asset, root, |guid| install.english_string(guid));
        for ext in extracted {
            if !extensions
                .iter()
                .any(|existing: &WorkshopExtension| existing.id == ext.id)
            {
                extensions.push(ext);
            }
        }
    }
    if !found_catalogue {
        return Err(asset_error(
            "expected Workshop Extensions catalogue (0x054 / STU_ACDD45D0), found none",
        ));
    }
    Ok((extensions, name_guids))
}

fn extract_extension_assets(
    asset: &Asset,
    ext_obj: &Object,
    english: &impl Fn(u64) -> Option<String>,
) -> Vec<WorkshopExtensionAsset> {
    let Some(Value::Array(items)) = field(ext_obj, ASSETS_FIELD) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.iter().filter_map(|item| asset.resolve(item)) {
        let asset_guid = guid_field(item, ASSET_FIELD);
        if asset_guid == 0 {
            continue;
        }
        let enum_guid = guid_field(item, ENUM_IDENTIFIER_FIELD);
        let name_guid = guid_field(item, DISPLAY_NAME_FIELD);
        let desc_guid = guid_field(item, DESCRIPTION_FIELD);
        out.push(WorkshopExtensionAsset {
            asset_guid: format_guid(asset_guid),
            enum_guid: format_guid(enum_guid),
            name_guid: format_guid(name_guid),
            name: resolve_text(name_guid, english),
            description_guid: format_optional_guid(desc_guid),
        });
    }
    out
}

fn apply_localized_names(
    extensions: &mut [WorkshopExtension],
    name_guids: &[u64],
    locale: &str,
    texts: &HashMap<u64, String>,
) {
    for ext in extensions.iter_mut() {
        let Ok(guid) = u64::from_str_radix(ext.name_guid.trim_start_matches("0x"), 16) else {
            continue;
        };
        if !name_guids.contains(&guid) {
            continue;
        }
        let Some(localized) = texts.get(&guid).map(|s| s.trim()) else {
            continue;
        };
        if !localized.is_empty() && localized != ext.name {
            ext.localized_names
                .insert(locale.to_owned(), localized.to_owned());
        }
    }
}

fn field(object: &Object, hash: u32) -> Option<&Value> {
    object
        .fields
        .iter()
        .find(|(field, _)| *field == hash)
        .map(|(_, value)| value)
}

fn guid_field(object: &Object, hash: u32) -> u64 {
    match field(object, hash) {
        Some(Value::Guid(guid)) => *guid,
        _ => 0,
    }
}

fn int_field(object: &Object, hash: u32) -> i64 {
    match field(object, hash) {
        Some(Value::Int(v)) => *v,
        Some(Value::UInt(v)) => i64::try_from(*v).unwrap_or(i64::MAX),
        _ => 0,
    }
}

fn resolve_text(guid: u64, english: &impl Fn(u64) -> Option<String>) -> String {
    if guid == 0 {
        return String::new();
    }
    english(guid)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

fn format_guid(guid: u64) -> String {
    format!("0x{guid:016X}")
}

fn format_optional_guid(guid: u64) -> String {
    if guid == 0 {
        String::new()
    } else {
        format_guid(guid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_extension_asset(ident: u64, name_guid: u64, cost: i64, effects: Vec<Object>) -> Object {
        Object::new(
            0xFF3F_2BF5,
            vec![
                (IDENTIFIER_FIELD, Value::Guid(ident)),
                (DISPLAY_NAME_FIELD, Value::Guid(name_guid)),
                (COST_FIELD, Value::Int(cost)),
                (
                    ASSETS_FIELD,
                    Value::Array(effects.into_iter().map(Value::Object).collect()),
                ),
            ],
        )
    }

    #[test]
    fn extracts_extension_entries_and_effects_from_stu_object() {
        let effect = Object::new(
            0x611C_97A9,
            vec![
                (ASSET_FIELD, Value::Guid(0x0300_0000_0000_38DB)),
                (ENUM_IDENTIFIER_FIELD, Value::Guid(0x0D80_0000_0000_5C57)),
                (DISPLAY_NAME_FIELD, Value::Guid(0x0DE0_0000_0000_1234)),
            ],
        );
        let root = Object::new(
            STU_WORKSHOP_EXTENSIONS,
            vec![(
                EXTENSIONS_FIELD,
                Value::Array(vec![
                    Value::Object(make_extension_asset(
                        0x0D80_0000_0000_8543,
                        0x0DE0_0000_0000_AAAA,
                        2,
                        vec![effect],
                    )),
                    // Duplicate low-32-bit ID must be skipped.
                    Value::Object(make_extension_asset(
                        0x0D80_0000_0000_8543,
                        0x0DE0_0000_0000_BBBB,
                        3,
                        Vec::new(),
                    )),
                    // Zero identifier must be skipped.
                    Value::Object(make_extension_asset(
                        0,
                        0x0DE0_0000_0000_CCCC,
                        1,
                        Vec::new(),
                    )),
                ]),
            )],
        );
        let asset = Asset {
            instances: vec![Some(root)],
        };
        let Some(root_ref) = asset.root() else {
            panic!("missing synthetic root");
        };
        let strings = HashMap::from([
            (0x0DE0_0000_0000_AAAA, "Beam Effects".to_owned()),
            (0x0DE0_0000_0000_1234, "Mercy Heal Beam".to_owned()),
        ]);

        let extracted =
            extract_extensions_from_object(&asset, root_ref, |guid| strings.get(&guid).cloned());
        assert_eq!(extracted.len(), 1);
        let ext = &extracted[0];
        assert_eq!(ext.id, 0x8543);
        assert_eq!(ext.guid, "0x0D80000000008543");
        assert_eq!(ext.name, "Beam Effects");
        assert_eq!(ext.cost, 2);
        assert_eq!(ext.assets.len(), 1);
        assert_eq!(ext.assets[0].asset_guid, "0x03000000000038DB");
        assert_eq!(ext.assets[0].enum_guid, "0x0D80000000005C57");
        assert_eq!(ext.assets[0].name, "Mercy Heal Beam");
    }

    #[test]
    fn name_to_id_map_includes_english_and_localized_names_without_cap() {
        let mut extensions = Vec::new();
        for idx in 1..=40u32 {
            let mut localized_names = BTreeMap::new();
            localized_names.insert("deDE".to_owned(), format!("Erweiterung {idx}"));
            extensions.push(WorkshopExtension {
                id: idx,
                guid: format_guid(u64::from(idx)),
                name_guid: format_guid(0x0DE0_0000_0000_0000 + u64::from(idx)),
                name: format!("Extension {idx}"),
                localized_names,
                description_guid: String::new(),
                cost: 1,
                assets: Vec::new(),
            });
        }
        let catalog = WorkshopExtensionCatalog { extensions };
        let map = name_to_id_map(&catalog);
        // No artificial 32-entry cap: all 40 English + 40 localized names present.
        assert_eq!(map.len(), 80);
        assert_eq!(map.get("Extension 40"), Some(&40));
        assert_eq!(map.get("Erweiterung 40"), Some(&40));
    }

    #[test]
    fn empty_or_missing_extensions_array_returns_empty_vec() {
        let root = Object::new(STU_WORKSHOP_EXTENSIONS, vec![]);
        let asset = Asset {
            instances: vec![Some(root)],
        };
        let Some(root_ref) = asset.root() else {
            panic!("missing synthetic root");
        };
        assert!(extract_extensions_from_object(&asset, root_ref, |_| None).is_empty());
    }
}
