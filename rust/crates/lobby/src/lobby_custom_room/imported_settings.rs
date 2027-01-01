//! A complete launch selection. Players, their seats and the room's privacy
//! belong to the receiving lobby and cannot be supplied by a settings file.

use super::*;
use orpheus_core::{MapGuid, ModeGuid};
use std::{collections::BTreeSet, io};

pub struct ImportedSettings {
    pub map: MapGuid,
    pub mode: ModeGuid,
    pub preset: u64,
    pub team_sizes: [u8; 2],
    pub free_for_all: bool,
    pub spectators: u8,
    pub map_overrides: Vec<SettingRow>,
    pub mode_overrides: Vec<SettingRow>,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn override_fields(rows: &[SettingRow]) -> io::Result<Vec<Value>> {
    let mut ids = BTreeSet::new();
    rows.iter()
        .map(|row| {
            let SettingRow {
                id,
                value_type,
                raw,
            } = *row;
            // The lobby carries a 16-bit setting id, one type byte and 32 raw bits.
            // The same id may occur in both scopes (the map has precedence).
            let valid = match value_type {
                0 => raw <= 1,
                1 => true,
                2 => f32::from_bits(raw).is_finite(),
                3 => raw != 0,
                _ => false,
            };
            if !valid || id == 0 || id > u32::from(u16::MAX) || !ids.insert(id) {
                return Err(invalid("invalid or duplicate custom setting"));
            }
            Ok(Struct(Fields::from([
                (0, U(u64::from(raw))),
                (4, U(u64::from(id))),
                (6, U(u64::from(value_type))),
            ])))
        })
        .collect()
}

impl CustomRoom {
    /// Stage a replacement without consuming a live edit or publishing an
    /// intermediate roster. The caller still has to prepare the actual scene.
    pub fn stage_import(
        &self,
        package: &ImportedSettings,
        name: &str,
        description: &str,
        script_changed: bool,
    ) -> io::Result<Option<Self>> {
        if self.pending.is_some() {
            return Err(invalid("a multipart settings edit is incomplete"));
        }
        if package.map.is_zero() || package.mode.is_zero() {
            return Err(invalid("missing custom map or mode"));
        }
        let [first, second] = package.team_sizes.map(u64::from);
        let spectators = u64::from(package.spectators);
        if first + second == 0
            || (package.free_for_all && second != 0)
            || [first, second, spectators]
                .into_iter()
                .any(|size| size > MAX_ROSTER_CAPACITY)
        {
            return Err(invalid("invalid custom team or spectator capacity"));
        }
        let teams = if package.free_for_all {
            vec![(u64::from(FREE_FOR_ALL_TEAM), first)]
        } else {
            vec![(0, first), (1, second)]
        };
        let rules = |rows: &[SettingRow]| -> io::Result<Fields> {
            Ok(rules_with_teams(
                package.preset,
                package.mode.raw(),
                override_fields(rows)?,
                &teams,
            ))
        };
        let mut access = self.settings.lobby_options();
        access.insert(8, U(spectators));
        let mut options = Fields::from([
            (0x18, Array(vec![Struct(rules(&package.mode_overrides)?)])),
            (0x1d0, Struct(access)),
            (
                MODE_IDENTITY,
                Struct(Fields::from([(MODE_NAME, Text(name.into()))])),
            ),
            (MODE_DESCRIPTION, Text(description.into())),
        ]);
        if let Some(policy) = self.settings.options.get(&0x1e0) {
            options.insert(0x1e0, policy.clone());
        }
        let settings = RoomSettings {
            options,
            workshop: Fields::new(),
            parts: vec![map_row(rules(&package.map_overrides)?, package.map.raw())],
        };
        if self.settings == settings && !script_changed {
            return Ok(None);
        }
        let mut next = self.clone();
        next.settings = settings;
        let positions = next
            .fitted_positions(next.capacity(next.settings.preview().1))
            .ok_or_else(|| invalid("imported settings cannot seat every member"))?;
        next.apply_positions(positions);
        next.revision = next.revision.wrapping_add(1);
        Ok(Some(next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/custom-package-roundtrip-v1.json"
        ))
        .unwrap()
    }

    fn setup() -> (CustomRoom, ImportedSettings) {
        setup_for(&fixture()["packages"][1])
    }

    fn setup_for(raw: &serde_json::Value) -> (CustomRoom, ImportedSettings) {
        let parse =
            |value: &serde_json::Value| u64::from_str_radix(value.as_str().unwrap(), 16).unwrap();
        let settings = ImportedSettings {
            map: MapGuid::new(parse(&raw["map"]["guid"])),
            mode: ModeGuid::new(parse(&raw["mode"]["guid"])),
            preset: parse(&raw["mode"]["preset"]),
            team_sizes: serde_json::from_value(raw["slots"]["team_sizes"].clone()).unwrap(),
            free_for_all: raw["slots"]["free_for_all"].as_bool().unwrap(),
            spectators: serde_json::from_value(raw["slots"]["spectators"].clone()).unwrap(),
            map_overrides: serde_json::from_value(raw["map"]["overrides"].clone()).unwrap(),
            mode_overrides: serde_json::from_value(raw["mode"]["overrides"].clone()).unwrap(),
        };
        let member = Member {
            card: Fields::from([(0, Struct(id16(1, 2)))]),
            party: [1, 2],
            position: (0, 5),
        };
        (CustomRoom::new([1, 1], "Fixture", 1, member), settings)
    }

    #[test]
    fn imported_ffa_preserves_the_rules_team_roster_and_match_seats() {
        let fixture = fixture();
        let expected = &fixture["expected"]["ffa"];
        let (mut room, settings) = setup_for(&fixture["ffa"]);
        let spectator: Position =
            serde_json::from_value(expected["spectator_seat"].clone()).unwrap();
        room.members.insert(
            2,
            Member {
                card: Fields::from([(0, Struct(id16(2, 2)))]),
                party: [2, 2],
                position: spectator,
            },
        );
        let staged = room
            .stage_import(&settings, "Imported", "", true)
            .unwrap()
            .unwrap();
        let (map, rules) = staged.settings.preview();
        assert_eq!(map, settings.map.raw());
        let teams: Vec<_> = struct_rows(rules.unwrap().get(&0xc0)).collect();
        assert_eq!(teams.len(), 1);
        assert_eq!(
            number(teams[0].get(&0x60)),
            expected["rules_team"].as_u64().unwrap()
        );
        assert_eq!(number(teams[0].get(&0x61)), 8);
        let candidates = staged.enabled_map_candidates(|_| None).unwrap();
        assert_eq!(candidates.len(), 1);
        let selected = &candidates[0];
        assert!(selected.ffa);
        assert_eq!(selected.mode_guid, settings.mode.raw());
        assert_eq!(selected.preset_guid, settings.preset);
        assert_eq!(selected.team_sizes, [8, 0]);
        assert_eq!(selected.capacity, [0, 0, 8, 2]);
        let owner = selected.positions[&staged.owner];
        assert_eq!(serde_json::json!(owner), expected["roster_seat"]);
        assert_eq!(owner, staged.members[&staged.owner].position);
        assert_eq!(selected.owner_slot, i8::try_from(owner.1).unwrap());
        assert_eq!(
            serde_json::json!(match_team(owner.0)),
            expected["match_team"]
        );
        assert_eq!(selected.positions[&2], spectator);
        assert_eq!(match_team(spectator.0), SPECTATOR_TEAM);
    }

    #[test]
    fn importing_during_a_multipart_edit_preserves_the_pending_tail() {
        let (mut room, settings) = setup();
        let before = room.messages();
        let header = (
            GAME_REQUEST,
            SAVE_SETTINGS,
            Fields::from([
                (
                    0x78,
                    Struct(Fields::from([(0x1d0, Struct(Fields::from([(0, U(1))])))])),
                ),
                (0x3d0, Bool(true)),
            ]),
        );
        assert!(room.edit(&header, false).is_empty());
        assert!(room.stage_import(&settings, "Imported", "", true).is_err());
        assert_eq!(room.messages(), before);
        assert!(room.enabled_map_candidates(|_| None).is_none());
        let (id, fields) = map_row(hybrid_rules(), KING_ROW);
        assert!(!room.edit(&(GAME_REQUEST, id, fields), false).is_empty());
        assert!(!room.public());
        let staged = room
            .stage_import(&settings, "Imported", "", true)
            .unwrap()
            .unwrap();
        assert!(!staged.public());
        assert_eq!(staged.members[&1].position, (0, 0));
        assert_eq!(room.members[&1].position, (0, 5));
        assert_eq!(staged.revision, room.revision + 1);
        assert!(
            staged
                .stage_import(&settings, "Imported", "", false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn imported_capacities_and_overrides_are_checked_before_projection() {
        let (room, mut settings) = setup();
        let before = room.messages();
        let stage = |settings: &ImportedSettings| room.stage_import(settings, "Imported", "", true);
        settings.free_for_all = true;
        assert!(stage(&settings).is_err());
        settings.team_sizes = [0, 0];
        assert!(stage(&settings).is_err());
        settings.team_sizes = [8, 0];
        let staged = stage(&settings).unwrap().unwrap();
        assert_eq!(staged.members[&1].position, (FREE_FOR_ALL_ROSTER_TEAM, 0));
        assert_eq!(staged.capacity(staged.settings.preview().1), [0, 0, 8, 2]);
        let duplicate = settings.mode_overrides[0];
        settings.mode_overrides.push(duplicate);
        assert!(stage(&settings).is_err());
        settings.mode_overrides[1] = SettingRow {
            id: 2,
            value_type: 2,
            raw: f32::NAN.to_bits(),
        };
        assert!(stage(&settings).is_err());
        assert_eq!(room.messages(), before);
    }
}
