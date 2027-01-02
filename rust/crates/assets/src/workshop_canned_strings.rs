//! Built-in Workshop canned string table derived from the client's `0x054`
//! values catalogue (`STU_A21A7043`, record `0x162`, field `0x7169_E470`) and
//! emitted as `data/workshop_canned_strings_162.json`.
//!
//! Provenance: field layout and indexing semantics mirror OpenWatch's
//! `Catalogue.Canned` (`internal/game/workshop/catalogue.go` and
//! `docs/WORKSHOP.md` §3n, `LicenseRef-OpenWatch-Snapshot-1.0`). In retail
//! 1.74.0.0.104319 STU metadata, `m_cannedStrings` on `STU_A21A7043` is field
//! hash `0x7169_E470` (`teStructuredDataAssetRef<STUUXDisplayText>[]`).
//!
//! Zero strings are hardcoded here: every entry comes directly from the
//! client install in exact index order (missing or zero slots become `""` so
//! indices never shift).

use std::path::Path;

use orpheus_stu::{Object, Value};
use serde::Serialize;

use crate::{Install, Output, Result, asset_error};

pub const WORKSHOP_CANNED_STRINGS: &str = "data/workshop_canned_strings_162.json";

const ENGLISH: &str = "enUS";

const GENERIC_SETTINGS_TYPE: u16 = 0x054;
const STU_WORKSHOP_VALUES: u32 = 0xA21A_7043;
/// Field `teStructuredDataAssetRef<STUUXDisplayText>[]` on `STU_A21A7043`
/// (`m_cannedStrings` in OpenWatch).
const CANNED_STRINGS_FIELD: u32 = 0x7169_E470;

/// Serialized built-in Workshop canned string table (`enUS`), preserving the
/// exact 1:1 index layout of `STU_A21A7043::m_cannedStrings`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CannedStringsTable {
    pub locale: String,
    pub strings: Vec<String>,
}

pub fn derive(install: &Install, _out: &Path) -> Result<Vec<Output>> {
    let mut guids = None;
    for (_, asset) in install.stu_all(&install.guids(GENERIC_SETTINGS_TYPE)) {
        let Ok(asset) = asset else {
            continue;
        };
        let Some(root) = asset.root() else {
            continue;
        };
        if root.class == STU_WORKSHOP_VALUES {
            guids = Some(extract_canned_guids(root));
            break;
        }
    }
    let guids = guids.ok_or_else(|| {
        asset_error("expected the Workshop values catalogue (STU_A21A7043), found none")
    })?;
    let strings = resolve_english_canned_strings(&guids, |guid| install.english_string(guid));
    let table = CannedStringsTable {
        locale: ENGLISH.to_owned(),
        strings,
    };
    Ok(vec![Output::json_typed(WORKSHOP_CANNED_STRINGS, &table)])
}

/// Extract ordered `m_cannedStrings` asset GUIDs from a `STU_A21A7043` root
/// object. Non-GUID items become `0` so array indices remain aligned.
pub fn extract_canned_guids(root: &Object) -> Vec<u64> {
    let Some(Value::Array(items)) = root
        .fields
        .iter()
        .find(|(hash, _)| *hash == CANNED_STRINGS_FIELD)
        .map(|(_, value)| value)
    else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| match item {
            Value::Guid(guid) => *guid,
            _ => 0,
        })
        .collect()
}

/// Resolve each GUID in `guids` to its display string while preserving exact
/// index alignment. Zero GUIDs or unresolvable entries become empty strings.
pub fn resolve_english_canned_strings(
    guids: &[u64],
    lookup: impl Fn(u64) -> Option<String>,
) -> Vec<String> {
    guids
        .iter()
        .map(|&guid| {
            if guid == 0 {
                String::new()
            } else {
                lookup(guid).unwrap_or_default()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_canned_guids_preserves_order_and_zero_slots() {
        let root = Object::new(
            STU_WORKSHOP_VALUES,
            vec![(
                CANNED_STRINGS_FIELD,
                Value::Array(vec![
                    Value::Guid(0x07C0_0000_0000_0001),
                    Value::Guid(0),
                    Value::Int(42),
                    Value::Guid(0x07C0_0000_0000_0004),
                ]),
            )],
        );
        assert_eq!(
            extract_canned_guids(&root),
            vec![0x07C0_0000_0000_0001, 0, 0, 0x07C0_0000_0000_0004]
        );
    }

    #[test]
    fn extract_canned_guids_returns_empty_when_field_missing() {
        let root = Object::new(STU_WORKSHOP_VALUES, Vec::new());
        assert!(extract_canned_guids(&root).is_empty());
    }

    #[test]
    fn resolve_english_canned_strings_keeps_indices_aligned() {
        let guids = [
            0x07C0_0000_0000_000A,
            0,
            0x07C0_0000_0000_000C,
            0x07C0_0000_0000_000D,
        ];
        let resolved = resolve_english_canned_strings(&guids, |guid| match guid {
            0x07C0_0000_0000_000A => Some("ALPHA".to_owned()),
            0x07C0_0000_0000_000D => Some("DELTA".to_owned()),
            _ => None,
        });
        assert_eq!(resolved, vec!["ALPHA", "", "", "DELTA"]);
    }

    #[test]
    fn canned_strings_table_serializes_expected_schema() {
        let table = CannedStringsTable {
            locale: ENGLISH.to_owned(),
            strings: vec!["ALPHA".to_owned(), String::new(), "GAMMA".to_owned()],
        };
        let json = serde_json::to_string(&table).expect("serialize");
        assert_eq!(json, r#"{"locale":"enUS","strings":["ALPHA","","GAMMA"]}"#);
    }
}
