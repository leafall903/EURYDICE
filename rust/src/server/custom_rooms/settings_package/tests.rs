use super::*;
use crate::{game_combat::RoomSimulation, jam_codec::id16};
use orpheus_workshop::WorkshopValue;
use serde_json::{Value as Json, json};

fn fixture() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../fixtures/behavior/custom-package-roundtrip-v1.json"
    ))
    .unwrap()
}

fn room(id: u64) -> Room {
    let member = |session, position| Member {
        card: Fields::from([(0, Value::Struct(id16(session, 1)))]),
        party: [session, 2],
        position,
    };
    let mut lobby = CustomRoom::new([id, 1], "Fixture", 1, member(1, (0, 0)));
    lobby.members.insert(2, member(2, (1, 0)));
    lobby.members.insert(3, member(3, (SPECTATOR_TEAM, 0)));
    Room {
        lobby,
        workshop: None,
        game: None,
    }
}

fn import(room: &mut Room, raw: &Json) -> io::Result<Option<Vec<LobbyMessage>>> {
    room.import_package(
        "LOCAL",
        serde_json::from_value(raw.clone())?,
        &ScriptNames::default(),
        |_, _, _| Ok(()),
    )
}

#[test]
fn local_files_restore_the_candidate_and_run_the_imported_rule_once_per_start() {
    let fixture = fixture();
    let expected = &fixture["expected"];
    let path = tempfile::tempdir().unwrap();
    let file = path.path().join("LOCAL.json");
    let mut room = room(1);
    for (index, raw) in fixture["packages"].as_array().unwrap().iter().enumerate() {
        fs::write(&file, serde_json::to_vec(raw).unwrap()).unwrap();
        let package = SettingsPackage::read(&file).unwrap().unwrap();
        assert_eq!(serde_json::to_value(&package).unwrap(), *raw);
        let messages = room
            .import_package("LOCAL", package, &ScriptNames::default(), |_, _, _| Ok(()))
            .unwrap()
            .unwrap();
        let ids: Vec<_> = messages.iter().map(|message| message.1).collect();
        assert_eq!(json!(ids), expected["messages"]);
        assert_eq!(messages, room.lobby.messages());
        let mut candidates = room.lobby.enabled_map_candidates(|_| None).unwrap();
        assert_eq!(candidates.len(), 1);
        let selected = candidates.pop().unwrap();
        assert_eq!(
            selected.map_guid,
            guid(raw["map"]["guid"].as_str().unwrap()).unwrap()
        );
        assert_eq!(
            selected.mode_guid,
            guid(raw["mode"]["guid"].as_str().unwrap()).unwrap()
        );
        assert_eq!(
            selected.preset_guid,
            guid(raw["mode"]["preset"].as_str().unwrap()).unwrap()
        );
        assert_eq!(json!(selected.team_sizes), raw["slots"]["team_sizes"]);
        assert_eq!(
            selected.capacity[3],
            raw["slots"]["spectators"].as_u64().unwrap()
        );
        assert_eq!(
            json!(selected.positions.values().collect::<Vec<_>>()),
            expected["seats"]
        );
        assert_eq!(json!(selected.map_overrides), raw["map"]["overrides"]);
        assert_eq!(json!(selected.mode_overrides), raw["mode"]["overrides"]);
        let rules = CustomModeRules {
            map_overrides: selected.map_overrides,
            mode_overrides: selected.mode_overrides,
        };
        assert_eq!(json!(rules.start_mode()), expected["start"][index]);
        assert!(
            room.import_package(
                "LOCAL",
                serde_json::from_value(raw.clone()).unwrap(),
                &ScriptNames::default(),
                |_, _, _| panic!("retry must not prepare a new scene")
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(messages, room.lobby.messages());
        let mut simulation = RoomSimulation::new(Vec::new()).unwrap();
        room.attach_workshop(&mut simulation);
        simulation.step_workshop_tick(1);
        assert_eq!(
            simulation.workshop_vm().unwrap().global_var("Marker"),
            Some(&WorkshopValue::Number(
                expected["marker"][index].as_f64().unwrap()
            ))
        );
    }
}

#[test]
fn invalid_sections_and_failed_preparation_leave_the_previous_room_intact() {
    let fixture = fixture();
    let mut selected = room(1);
    let neighbor = room(2);
    let untouched = neighbor.lobby.messages();
    import(&mut selected, &fixture["packages"][0])
        .unwrap()
        .unwrap();
    let before = selected.lobby.messages();
    let script = selected.workshop.clone();
    let second = &fixture["packages"][1];
    for section in ["map", "mode", "slots", "script"] {
        let mut missing = second.clone();
        missing.as_object_mut().unwrap().remove(section);
        assert!(import(&mut selected, &missing).is_err());
    }
    for (pointer, value) in [
        ("/schema_version", json!(2)),
        ("/target_build", json!(104318)),
        ("/map/guid", json!("1")),
        ("/mode/guid", json!("0000000000000000")),
        ("/mode/overrides/0/raw", json!(9999)),
        ("/map/overrides/0/id", json!(65536)),
        ("/map/overrides/0/value_type", json!(5)),
        ("/slots/team_sizes", json!([129, 1])),
        ("/slots/spectators", json!(0)),
        ("/slots/free_for_all", json!(true)),
        ("/script", json!("rule(")),
        (
            "/script",
            json!("rule(\"X\") { event { Ongoing - Global; } actions { UnknownImportAction(); } }"),
        ),
    ] {
        let mut bad = second.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(import(&mut selected, &bad).is_err(), "{pointer}");
        assert_eq!(selected.lobby.messages(), before);
        assert_eq!(selected.workshop, script);
    }
    let error = selected
        .import_package(
            "LOCAL",
            serde_json::from_value(second.clone()).unwrap(),
            &ScriptNames::default(),
            |_, _, _| Err(invalid("scene rejected")),
        )
        .unwrap_err();
    assert_eq!(error.to_string(), "scene rejected");
    assert_eq!(selected.lobby.messages(), before);
    assert_eq!(selected.workshop, script);
    assert!(import(&mut selected, second).unwrap().is_some());
    assert_ne!(selected.lobby.messages(), before);
    assert_ne!(selected.workshop, script);
    assert_eq!(neighbor.lobby.messages(), untouched);
    assert!(neighbor.workshop.is_none());
}

#[test]
fn only_an_absent_package_allows_legacy_script_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("CODE.json");
    assert!(SettingsPackage::read(&path).unwrap().is_none());
    fs::write(&path, b"{").unwrap();
    assert!(SettingsPackage::read(&path).is_err());
    fs::File::create(&path)
        .unwrap()
        .set_len(MAX_PACKAGE_BYTES + 1)
        .unwrap();
    assert!(SettingsPackage::read(&path).is_err());
    assert!(SettingsPackage::read(dir.path()).is_err());
}
