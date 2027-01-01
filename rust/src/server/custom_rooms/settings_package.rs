//! Version 1 of the server-local import format. The existing Import Code
//! request selects `<data>/custom-settings/<CODE>.json`. All sections are
//! mandatory, even an empty script or list of overrides. No account data,
//! filesystem references or room admission policy is imported.

use super::*;
use crate::{
    lobby_custom_room::ImportedSettings,
    pvp_mode::{
        SETTING_CONTROL_SCORE_SPEED, SETTING_CONTROL_SCORE_TO_WIN, SETTING_START_MODE, SettingRow,
    },
    server::workshop_scripts::parse_script,
};
use orpheus_core::{MapGuid, ModeGuid};
use orpheus_workshop::ScriptNames;
use serde::{Deserialize, Serialize};
use std::{fs, io::Read};

// Bound work while the lobby holds the custom-room lock. This is a local
// format limit, independent of the legacy .ow loader and JAM packet sizes.
const MAX_PACKAGE_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SettingsPackage {
    schema_version: u32,
    target_build: u32,
    map: MapSelection,
    mode: ModeSelection,
    slots: Slots,
    script: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MapSelection {
    guid: String,
    overrides: Vec<SettingRow>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ModeSelection {
    guid: String,
    preset: String,
    overrides: Vec<SettingRow>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Slots {
    team_sizes: [u8; 2],
    free_for_all: bool,
    spectators: u8,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn guid(value: &str) -> io::Result<u64> {
    if value.len() != 16 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid("expected a 16-digit hexadecimal GUID"));
    }
    u64::from_str_radix(value, 16).map_err(|_| invalid("invalid GUID"))
}

impl SettingsPackage {
    fn read(path: &Path) -> io::Result<Option<Self>> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
            Ok(meta) if !meta.is_file() || meta.len() > MAX_PACKAGE_BYTES => {
                return Err(invalid("expected a regular settings file of at most 1 MiB"));
            }
            Ok(_) => {}
        }
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(MAX_PACKAGE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_PACKAGE_BYTES {
            return Err(invalid("settings file exceeds 1 MiB"));
        }
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    fn decode(self, names: &ScriptNames) -> io::Result<(ImportedSettings, WorkshopProgram)> {
        if self.schema_version != 1 || self.target_build != 104319 {
            return Err(invalid("unsupported settings version or game build"));
        }
        let settings = ImportedSettings {
            map: MapGuid::new(guid(&self.map.guid)?),
            mode: ModeGuid::new(guid(&self.mode.guid)?),
            preset: guid(&self.mode.preset)?,
            team_sizes: self.slots.team_sizes,
            free_for_all: self.slots.free_for_all,
            spectators: self.slots.spectators,
            map_overrides: self.map.overrides,
            mode_overrides: self.mode.overrides,
        };
        for row in settings
            .map_overrides
            .iter()
            .chain(&settings.mode_overrides)
        {
            // These settings have consumers that fall back to defaults for
            // malformed input. Reject such a file instead of changing its rules.
            let single = || CustomModeRules {
                map_overrides: vec![*row],
                mode_overrides: Vec::new(),
            };
            let valid = match row.id {
                SETTING_START_MODE => row.value_type == 3 && single().start_mode() == row.raw,
                SETTING_CAPTURE_SPEED | SETTING_PAYLOAD_SPEED | SETTING_CONTROL_SCORE_SPEED => {
                    matches!(row.value_type, 1 | 2)
                        && (single().objective_rate(row.id) as f32).to_bits() == row.raw
                }
                SETTING_CONTROL_SCORE_TO_WIN => {
                    single().control_settings().points_to_win == Some(row.raw)
                }
                _ => true,
            };
            if !valid {
                return Err(invalid("invalid custom rule override"));
            }
        }
        let program = parse_script(&self.script, names)?;
        if !program.unknown_names.is_empty()
            || program
                .rules
                .iter()
                .any(|rule| !rule.disabled_reasons.is_empty())
        {
            return Err(invalid("unsupported Workshop rules in settings package"));
        }
        Ok((settings, program))
    }
}

impl Room {
    // The request handler already restricts imports to the owner of an idle
    // room and canonicalizes the alphanumeric code before file lookup.
    pub(super) fn import_code(
        &mut self,
        code: &str,
        lobby: &Lobby,
    ) -> io::Result<Option<Vec<LobbyMessage>>> {
        let path = lobby.custom_settings.join(format!("{code}.json"));
        let Some(package) = SettingsPackage::read(&path)? else {
            let (program, map) = workshop_mode(code, lobby)?;
            let messages = self.lobby.import_mode(
                map.map_guid,
                map.mode_guid,
                program.setting_text("Mode Name").unwrap_or(code),
                program.setting_text("Description").unwrap_or_default(),
            );
            self.workshop = Some(program);
            return Ok(Some(messages));
        };
        self.import_package(
            code,
            package,
            &lobby.workshop_names,
            |next, settings, messages| {
                if settings.preset != 0
                    && lobby
                        .assets
                        .graphs()
                        .preset_mode_variables(settings.mode.raw(), settings.preset)
                        .is_none()
                {
                    return Err(invalid("preset does not belong to the imported mode"));
                }
                // Validate through the same map, rule and seat preparation as
                // Load/Restart. Do not retain a world across subsequent lobby edits.
                let prepared =
                    prepare(next, lobby).ok_or_else(|| invalid("imported scene is not ready"))?;
                let map = prepared.scene.map();
                if map.map_guid_typed() != settings.map
                    || map.mode_guid_typed() != settings.mode
                    || map.preset_guid != settings.preset
                    || map.team_sizes.as_slice() != settings.team_sizes
                    || map.free_for_all != settings.free_for_all
                    || (map.pve_encounter && prepared.scene.encounter_snapshot().is_none())
                {
                    return Err(invalid("prepared scene disagrees with imported settings"));
                }
                for (crc, id, fields) in messages {
                    lobby
                        .schemas
                        .encode(*crc, *id, fields)
                        .map_err(|_| invalid("settings cannot be sent to the lobby"))?;
                }
                Ok(())
            },
        )
    }

    fn import_package(
        &mut self,
        code: &str,
        package: SettingsPackage,
        names: &ScriptNames,
        validate: impl FnOnce(&CustomRoom, &ImportedSettings, &[LobbyMessage]) -> io::Result<()>,
    ) -> io::Result<Option<Vec<LobbyMessage>>> {
        let (settings, program) = package.decode(names)?;
        let Some(next) = self.lobby.stage_import(
            &settings,
            program.setting_text("Mode Name").unwrap_or(code),
            program.setting_text("Description").unwrap_or_default(),
            self.workshop.as_ref() != Some(&program),
        )?
        else {
            return Ok(None);
        };
        let messages = next.messages();
        validate(&next, &settings, &messages)?;
        self.lobby = next;
        self.workshop = Some(program);
        Ok(Some(messages))
    }
}

#[cfg(test)]
mod tests;
