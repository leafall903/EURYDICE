//! Skirmish maps, for the solo launch override and imported Workshop modes.

use super::*;

const MODE_SKIRMISH: u64 = 0x0230_0000_0000_0010;

/// Typed candidate input at configuration and import boundaries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MapSelection {
    Guid(u64),
    LegacyName(String),
}

/// Parse a user/config map selector into a typed GUID or legacy display-name candidate.
pub fn parse_map_selection(raw: &str) -> MapSelection {
    let trimmed = raw.trim();
    if let Some(guid) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
    {
        MapSelection::Guid(guid)
    } else {
        MapSelection::LegacyName(trimmed.to_owned())
    }
}

impl MapCatalog {
    /// The map a solo Practice Range launch opens. `ORPHEUS_PRACTICE_MAP` names another
    /// map (display name or hex GUID), which then runs Skirmish instead of the training mode.
    pub fn practice_launch_map(&self) -> GameMap {
        std::env::var("ORPHEUS_PRACTICE_MAP")
            .ok()
            .and_then(|wanted| {
                let map = self.skirmish_map(wanted.trim());
                if map.is_none() {
                    orpheus_core::log_warn!(
                        "lobby",
                        "ORPHEUS_PRACTICE_MAP={wanted}: no such Skirmish map"
                    );
                }
                map
            })
            .or_else(|| {
                self.game_map(
                    PRACTICE_RANGE_MAP,
                    PRACTICE_RANGE_MODE,
                    PRACTICE_RANGE_DISPLAY,
                    false,
                    &[1, 0],
                )
            })
            .unwrap_or_else(GameMap::practice_range)
    }

    /// Resolve a typed map selection paired with `MODE_SKIRMISH`, excluding Practice Range.
    pub fn select_skirmish_map(&self, selection: &MapSelection) -> Option<GameMap> {
        let map = self
            .map_catalog()
            .into_iter()
            .find(|listing| match selection {
                MapSelection::Guid(guid) => listing.guid == *guid,
                MapSelection::LegacyName(name) => listing.name.eq_ignore_ascii_case(name),
            })?;
        (map.guid != PRACTICE_RANGE_MAP)
            .then(|| self.skirmish(map.guid))
            .flatten()
    }

    pub fn skirmish_map(&self, wanted: &str) -> Option<GameMap> {
        self.select_skirmish_map(&parse_map_selection(wanted))
    }

    /// The map imported Workshop modes play on. Found by identity: display names follow the
    /// language of the client install.
    pub fn workshop_map(&self) -> Option<GameMap> {
        self.skirmish(WORKSHOP_CHAMBER_MAP)
    }

    fn skirmish(&self, map_guid: u64) -> Option<GameMap> {
        self.game_map(map_guid, MODE_SKIRMISH, "Skirmish", false, &[6, 6])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workshop_map_does_not_depend_on_the_client_language() {
        for name in [
            "Workshop Chamber",
            "\u{5730}\u{56fe}\u{5de5}\u{574a}\u{5ba4}\u{5185}",
            "[!! Wörkshöp !!]",
        ] {
            let catalog = MapCatalog::from_json(
                &serde_json::json!({ format!("{WORKSHOP_CHAMBER_MAP:#018X}"): {
                    "name": name,
                    "modes": [format!("{MODE_SKIRMISH:#018X}")],
                    "spawns": [{ "team": 0, "position": [0.0, 1.0, 2.0] }],
                }})
                .to_string(),
            )
            .unwrap();
            let map = catalog.workshop_map().expect(name);
            assert_eq!(
                (map.map_guid, map.mode_guid),
                (WORKSHOP_CHAMBER_MAP, MODE_SKIRMISH)
            );
        }
    }

    #[test]
    fn typed_map_selection_fixture_pairs_modes_and_excludes_practice_range() {
        #[derive(serde::Deserialize)]
        struct MapRow {
            guid: String,
            name: String,
            modes: Vec<String>,
            spawns: serde_json::Value,
        }
        #[derive(serde::Deserialize)]
        struct Query {
            raw: String,
            expect_guid: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Fixture {
            schema_version: u8,
            maps: Vec<MapRow>,
            queries: Vec<Query>,
        }
        let fixture: Fixture = serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/typed-map-mode-selection-v1.json"
        ))
        .expect("typed map selection fixture");
        assert_eq!(fixture.schema_version, 1);

        let mut obj = serde_json::Map::new();
        for row in fixture.maps {
            obj.insert(
                row.guid,
                serde_json::json!({
                    "name": row.name,
                    "modes": row.modes,
                    "spawns": row.spawns,
                }),
            );
        }
        // Include Practice Range with Skirmish mode to verify exclusion.
        obj.insert(
            format!("{PRACTICE_RANGE_MAP:#018X}"),
            serde_json::json!({
                "name": "Practice Range",
                "modes": [format!("{MODE_SKIRMISH:#018X}")],
                "spawns": [{ "team": 0, "position": [0.0, 0.0, 0.0] }],
            }),
        );
        let catalog = MapCatalog::from_json(&serde_json::Value::Object(obj).to_string()).unwrap();

        assert!(
            catalog
                .select_skirmish_map(&MapSelection::Guid(PRACTICE_RANGE_MAP))
                .is_none()
        );
        for query in fixture.queries {
            let selection = parse_map_selection(&query.raw);
            let actual = catalog.select_skirmish_map(&selection).map(|m| m.map_guid);
            let expected = query
                .expect_guid
                .as_deref()
                .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok());
            assert_eq!(actual, expected, "query {}", query.raw);
        }
    }
}
