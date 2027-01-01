//! Bilingual game mode catalog loaded from `data/game_modes_174.json`.

use std::{collections::BTreeMap, fs, io, path::Path};

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct GameMode {
    pub name: String,
    #[serde(default)]
    pub en_name: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct GameModeCatalog {
    by_guid: BTreeMap<u64, GameMode>,
}

fn parse_guid(text: &str) -> Option<u64> {
    let hex = text
        .trim()
        .strip_prefix("0x")
        .or_else(|| text.trim().strip_prefix("0X"))?;
    // from_str_radix accepts a leading '+' and would alias another catalog row.
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

fn non_blank(label: &str) -> Option<&str> {
    (!label.trim().is_empty()).then_some(label)
}

impl GameModeCatalog {
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> io::Result<Self> {
        let raw: BTreeMap<String, GameMode> = serde_json::from_str(text)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut by_guid = BTreeMap::new();
        for (key, mode) in raw {
            let guid = parse_guid(&key).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid mode GUID {key:?}"),
                )
            })?;
            // A missing translation must not change which modes a room can select.
            by_guid.insert(guid, mode);
        }
        Ok(Self { by_guid })
    }

    pub fn get(&self, mode_guid: u64) -> Option<&GameMode> {
        self.by_guid.get(&mode_guid)
    }

    pub fn by_mode_guid(&self, mode_guid: orpheus_core::ModeGuid) -> Option<&GameMode> {
        self.by_guid.get(&mode_guid.raw())
    }

    pub fn localized_name(
        &self,
        mode_guid: orpheus_core::ModeGuid,
    ) -> Option<orpheus_core::LocalizedText> {
        self.display_name(mode_guid.raw())
            .map(orpheus_core::LocalizedText::new)
    }

    pub fn display_name(&self, mode_guid: u64) -> Option<&str> {
        non_blank(&self.get(mode_guid)?.name)
    }

    pub fn english_name(&self, mode_guid: u64) -> Option<&str> {
        let mode = self.get(mode_guid)?;
        mode.en_name
            .as_deref()
            .and_then(non_blank)
            .or_else(|| non_blank(&mode.name))
    }

    pub fn len(&self) -> usize {
        self.by_guid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_guid.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_bilingual_game_modes_by_guid() {
        let catalog = GameModeCatalog::from_json(
            r#"{
                "0x0230000000000016": { "name": "混合", "en_name": "Hybrid" },
                "0x0230000000000017": { "name": "Control" }
            }"#,
        )
        .unwrap();
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog.display_name(0x0230_0000_0000_0016), Some("混合"));
        assert_eq!(catalog.english_name(0x0230_0000_0000_0016), Some("Hybrid"));
        assert_eq!(catalog.english_name(0x0230_0000_0000_0017), Some("Control"));
        assert_eq!(catalog.display_name(0x0230_0000_0000_9999), None);
    }

    #[derive(Deserialize)]
    struct LocaleContract {
        schema_version: u32,
        cases: Vec<LocaleCase>,
        invalid_keys: Vec<String>,
    }

    #[derive(Deserialize)]
    struct LocaleCase {
        id: String,
        mode: serde_json::Value,
        display: Option<String>,
        english: Option<String>,
    }

    fn locale_contract() -> LocaleContract {
        let contract: LocaleContract = serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/catalog-locale-v1.json"
        ))
        .expect("valid catalog locale contract");
        assert_eq!(contract.schema_version, 1);
        assert!(!contract.cases.is_empty());
        assert!(!contract.invalid_keys.is_empty());
        contract
    }

    #[test]
    fn mode_lookup_by_typed_guid_is_locale_invariant() {
        use orpheus_core::{LocalizedText, ModeGuid};

        let guid = ModeGuid::new(1);
        let neighbor = ModeGuid::new(2);
        let raw = guid.raw();
        for case in locale_contract().cases {
            let id = case.id;
            let input = serde_json::json!({
                (guid.to_string()): case.mode,
                (neighbor.to_string()): {"name": "Neighbor"},
            });
            let catalog = GameModeCatalog::from_json(&input.to_string()).expect("valid modes");

            assert_eq!(catalog.len(), 2, "{id}");
            let mode = catalog
                .by_mode_guid(guid)
                .expect("mode must remain addressable");
            assert_eq!(mode.name, case.mode["name"], "{id}");
            assert_eq!(catalog.get(raw), Some(mode), "{id}");
            assert_eq!(catalog.display_name(raw), case.display.as_deref(), "{id}");
            assert_eq!(
                catalog.localized_name(guid),
                case.display.map(LocalizedText::new),
                "{id}"
            );
            assert_eq!(catalog.english_name(raw), case.english.as_deref(), "{id}");
            assert_eq!(
                catalog.display_name(neighbor.raw()),
                Some("Neighbor"),
                "{id}"
            );
        }
    }

    #[test]
    fn blank_names_do_not_mask_invalid_mode_keys() {
        for key in locale_contract().invalid_keys {
            let input = serde_json::json!({
                "0x1": {"name": "Neighbor"},
                (key.as_str()): {"name": ""}
            });
            let error =
                GameModeCatalog::from_json(&input.to_string()).expect_err("invalid mode key");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{key}");
        }
    }
}
