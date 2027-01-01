//! Workshop scripts from disk, in any language of the game.

use std::{collections::BTreeMap, fs, io, path::Path};

use orpheus_workshop::{ScriptName, ScriptNames, WorkshopProgram, parse_workshop};

/// Every language's Workshop words from the runtime pack's `data` directory.
pub(super) fn load_names(data: &Path) -> io::Result<ScriptNames> {
    let path = data.join("workshop_names_174.json");
    if !path.is_file() {
        orpheus_core::log_warn!(
            "workshop",
            "missing {}; only English scripts can be read",
            path.display()
        );
        return Ok(ScriptNames::default());
    }
    let names: BTreeMap<String, Vec<ScriptName>> = serde_json::from_slice(&fs::read(path)?)?;
    Ok(ScriptNames::new(names))
}

pub(super) fn read_script(path: &Path, names: &ScriptNames) -> io::Result<WorkshopProgram> {
    let source = fs::read_to_string(path)?;
    parse_script(&source, names)
}

pub(super) fn parse_script(source: &str, names: &ScriptNames) -> io::Result<WorkshopProgram> {
    // Some editors mark a UTF-8 file with a leading byte order mark.
    let source = source.strip_prefix('\u{FEFF}').unwrap_or(source);
    parse_workshop(&names.to_english(source))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

mod conditionals;
mod named_math;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{game_combat::RoomSimulation, game_heroes::HeroCatalog};
    use orpheus_workshop::{ScriptNameUse, WorkshopValue};
    use std::sync::Arc;

    fn check_results(room: &RoomSimulation, expected: &BTreeMap<String, f64>) {
        let vm = room.workshop_vm().expect("attached Workshop program");
        for (name, value) in expected {
            let Some(WorkshopValue::Number(actual)) = vm.global_var(name) else {
                panic!("missing number for {name}");
            };
            assert!(
                (actual - value).abs() < 1e-6,
                "{name} = {actual}, expected {value}"
            );
        }
    }

    #[test]
    #[ignore = "tier:t3a-runtime: requires the 104319 Workshop catalog in ORPHEUS_RUNTIME_DIR"]
    fn prepared_workshop_math_calls_read_identically_from_zhcn_and_english() {
        #[derive(serde::Deserialize)]
        struct Readback {
            tick: u32,
            expected: BTreeMap<String, f64>,
        }
        #[derive(serde::Deserialize)]
        struct Fixture {
            script: Vec<String>,
            expected: BTreeMap<String, f64>,
            follow_up: Vec<Readback>,
        }
        let data = std::path::PathBuf::from(
            std::env::var_os("ORPHEUS_RUNTIME_DIR").expect("set ORPHEUS_RUNTIME_DIR"),
        )
        .join("data");
        let names = load_names(&data).expect("load Workshop names");
        let table: BTreeMap<String, Vec<ScriptName>> = serde_json::from_slice(
            &fs::read(data.join("workshop_names_174.json")).expect("derived names"),
        )
        .expect("locale table");
        let case: Fixture = serde_json::from_str(include_str!(
            "../../../fixtures/behavior/workshop-aim-math-v1.json"
        ))
        .expect("aim contract");
        let english = case.script.join("\n");
        let mut localized = english.clone();
        let mut calls: Vec<_> = table["zhCN"]
            .iter()
            .filter(|word| word.r#use == ScriptNameUse::Call)
            .collect();
        calls.sort_by_key(|word| std::cmp::Reverse(word.english.len()));
        let mut translated = 0;
        for word in calls {
            let call = format!("{}(", word.english);
            if localized.contains(&call) {
                localized = localized.replace(&call, &format!("{}(", word.name));
                translated += 1;
            }
        }
        // The script calls 23 math values and seven supporting values or actions.
        assert_eq!(translated, 30);
        assert_eq!(names.to_english(&localized), english);
        let dir = tempfile::tempdir().expect("script directory");
        let reference = parse_workshop(&english).expect("read English rule");
        let heroes = Arc::new(HeroCatalog::from_json(
            r#"{"0x0000000000001001":{"name":"Dummy Alpha","class":"Damage","body":"0x0000000000002001"}}"#,
        ).expect("dummy catalog"));
        for (file, source) in [("enUS.txt", english), ("zhCN.txt", localized)] {
            let script = dir.path().join(file);
            fs::write(&script, source).expect("write script");
            let actual = read_script(&script, &names).expect("read script");
            assert_eq!(actual.unknown_summary_line(), None);
            assert_eq!(actual, reference, "{file}");
            let mut room = RoomSimulation::new(Vec::new()).expect("room");
            room.set_workshop_heroes(Arc::clone(&heroes));
            room.attach_workshop_program(actual);
            room.step_workshop_tick(1);
            room.step_workshop_tick(2);
            assert_eq!(room.workshop_vm().unwrap().global_var("After"), None);
            room.step_workshop_tick(3);
            check_results(&room, &case.expected);
            for sample in &case.follow_up {
                room.step_workshop_tick(sample.tick);
                check_results(&room, &sample.expected);
            }
        }
    }
}
