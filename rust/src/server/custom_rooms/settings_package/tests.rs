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

#[test]
fn workshop_settings_room_fixture_imports_bilingually_rolls_back_and_clears_controls() {
    use crate::{
        contact_world::ContactWorld, game_combat::PlayerBodyState, game_replication::BodyId,
        mover::Mover, mover_settings::MoverSettings,
    };
    use orpheus_workshop::{ScriptName, ScriptNameUse};
    use std::sync::Arc;

    let contract: Json = serde_json::from_str(include_str!(
        "../../../../../fixtures/behavior/workshop-settings-room-v1.json"
    ))
    .unwrap();
    assert_eq!(contract["schema_version"].as_u64(), Some(1));

    let en_script = contract["script"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n");

    let mut zh_script = en_script.clone();
    let mut zh_names = Vec::new();
    for (word, english, usage) in [
        ("设置", "settings", ScriptNameUse::Block),
        ("主要", "main", ScriptNameUse::Block),
        ("模式名称", "Mode Name", ScriptNameUse::Plain),
        ("说明", "Description", ScriptNameUse::Plain),
        ("规则", "rule", ScriptNameUse::Block),
        ("事件", "event", ScriptNameUse::Block),
        ("动作", "actions", ScriptNameUse::Block),
        ("持续 - 全局", "Ongoing - Global", ScriptNameUse::Plain),
        (
            "持续 - 每名玩家",
            "Ongoing - Each Player",
            ScriptNameUse::Plain,
        ),
        ("事件玩家", "Event Player", ScriptNameUse::Plain),
        ("设置重力", "Set Gravity", ScriptNameUse::Call),
        ("开始按住按钮", "Start Holding Button", ScriptNameUse::Call),
        ("按钮", "Button", ScriptNameUse::Call),
        ("主要攻击模式", "Primary Fire", ScriptNameUse::Plain),
    ] {
        zh_script = zh_script.replace(english, word);
        zh_names.push(ScriptName {
            name: word.into(),
            english: english.into(),
            r#use: usage,
        });
    }
    assert_ne!(zh_script, en_script);
    let names = ScriptNames::new(BTreeMap::from([("zhCN".into(), zh_names)]));

    let pseudo_name = "[Şÿñŧħëŧîç-Møđë]";
    let pseudo_desc = "[Şÿñŧħëŧîç-Đëşç]";
    let pseudo_script = en_script
        .replace(
            contract["expected_mode_name"].as_str().unwrap(),
            pseudo_name,
        )
        .replace(
            contract["expected_description"].as_str().unwrap(),
            pseudo_desc,
        );

    let make_pkg = |script: &str, map_ov: Json, mode_ov: Json| -> SettingsPackage {
        serde_json::from_value(json!({
            "schema_version": 1,
            "target_build": 104319,
            "map": { "guid": contract["map"]["guid"], "overrides": map_ov },
            "mode": { "guid": contract["mode"]["guid"], "preset": contract["mode"]["preset"], "overrides": mode_ov },
            "slots": contract["slots"],
            "script": script,
        }))
        .unwrap()
    };

    let mut baseline_candidate = None;
    let expected_phase = contract["expected_global_phase"].as_f64().unwrap();
    let expected_start = contract["expected_start_mode"].as_u64().unwrap() as u32;

    for (label, script, lang_names, exp_name, exp_desc) in [
        (
            "en",
            en_script.as_str(),
            ScriptNames::default(),
            contract["expected_mode_name"].as_str().unwrap(),
            contract["expected_description"].as_str().unwrap(),
        ),
        (
            "zhCN",
            zh_script.as_str(),
            names.clone(),
            contract["expected_mode_name"].as_str().unwrap(),
            contract["expected_description"].as_str().unwrap(),
        ),
        (
            "pseudo",
            pseudo_script.as_str(),
            ScriptNames::default(),
            pseudo_name,
            pseudo_desc,
        ),
    ] {
        let mut r = room(10);
        let pkg = make_pkg(
            script,
            contract["map"]["overrides"].clone(),
            contract["mode"]["overrides"].clone(),
        );
        let messages = r
            .import_package("ROOM1", pkg, &lang_names, |_, _, _| Ok(()))
            .unwrap()
            .unwrap();
        let Value::Struct(shown) = messages[1].2.get(&0x140).unwrap() else {
            panic!("expected shown mode struct");
        };
        let Value::Struct(identity) = shown.get(&0x128).unwrap() else {
            panic!("expected mode identity struct");
        };
        assert_eq!(
            identity.get(&0x48),
            Some(&Value::String(exp_name.into())),
            "{label}"
        );
        assert_eq!(
            shown.get(&0x218),
            Some(&Value::String(exp_desc.into())),
            "{label}"
        );

        let candidate = r
            .lobby
            .enabled_map_candidates(|_| None)
            .unwrap()
            .pop()
            .unwrap();
        let rules = CustomModeRules {
            map_overrides: candidate.map_overrides.clone(),
            mode_overrides: candidate.mode_overrides.clone(),
        };
        assert_eq!(rules.start_mode(), expected_start, "{label}");
        if let Some((prev_map, prev_mode, prev_sizes)) = &baseline_candidate {
            assert_eq!(&candidate.map_guid, prev_map, "{label}");
            assert_eq!(&candidate.mode_guid, prev_mode, "{label}");
            assert_eq!(&candidate.team_sizes, prev_sizes, "{label}");
        } else {
            baseline_candidate = Some((
                candidate.map_guid,
                candidate.mode_guid,
                candidate.team_sizes,
            ));
        }

        // Attach to RoomSimulation, verify VM + forced controls, then restart and verify clean slate.
        let mut sim = RoomSimulation::new(Vec::new()).unwrap();
        let mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).unwrap()),
            [0.0, 0.0, 0.0],
            0,
            8,
        )
        .unwrap();
        sim.spawn_player_body(PlayerBodyState::new(
            BodyId {
                entity: 0xa000_0101,
                generation: 1,
            },
            71,
            0,
            0,
            1,
            mover,
            None,
            1,
            None,
        ))
        .unwrap();
        r.attach_workshop(&mut sim);
        sim.step_workshop_tick(1);
        assert_eq!(
            sim.workshop_vm().unwrap().global_var("Phase"),
            Some(&WorkshopValue::Number(expected_phase)),
            "{label}"
        );
        let mut cmd = Default::default();
        sim.apply_workshop_player_command(71, &mut cmd);
        assert_ne!(
            cmd.buttons, 0,
            "{label}: held button applied before restart"
        );

        // Re-attaching a fresh program on restart clears stale controls and variables.
        sim.attach_workshop_program(orpheus_workshop::parse_workshop("").unwrap());
        let mut clean_cmd = Default::default();
        sim.apply_workshop_player_command(71, &mut clean_cmd);
        assert_eq!(
            clean_cmd.buttons, 0,
            "{label}: no stale held buttons after restart"
        );
        assert_eq!(
            sim.workshop_vm().unwrap().global_var("Phase"),
            None,
            "{label}"
        );
    }

    // Explicit empty script & overrides import cleanly with Mode Name falling back to the code.
    let mut r = room(11);
    let empty_code = contract["empty_code"].as_str().unwrap();
    let empty_pkg = make_pkg("", json!([]), json!([]));
    let empty_msgs = r
        .import_package(empty_code, empty_pkg, &ScriptNames::default(), |_, _, _| {
            Ok(())
        })
        .unwrap()
        .unwrap();
    let Value::Struct(shown) = empty_msgs[1].2.get(&0x140).unwrap() else {
        panic!("expected shown mode struct");
    };
    let Value::Struct(identity) = shown.get(&0x128).unwrap() else {
        panic!("expected mode identity struct");
    };
    assert_eq!(identity.get(&0x48), Some(&Value::String(empty_code.into())));
    assert_eq!(shown.get(&0x218), Some(&Value::String(String::new())));

    // Atomic rollback: invalid override, unsupported action, or failed validate keeps prior room intact.
    let before_msgs = r.lobby.messages();
    let before_workshop = r.workshop.clone();
    let bad_override_pkg = make_pkg(
        &en_script,
        json!([]),
        json!([{ "id": 9672, "value_type": 3, "raw": contract["invalid_override_raw"] }]),
    );
    assert!(
        r.import_package(
            empty_code,
            bad_override_pkg,
            &ScriptNames::default(),
            |_, _, _| Ok(())
        )
        .is_err()
    );
    assert_eq!(r.lobby.messages(), before_msgs);
    assert_eq!(r.workshop, before_workshop);

    let unknown_pkg = make_pkg(
        contract["unknown_action_script"].as_str().unwrap(),
        json!([]),
        json!([]),
    );
    assert!(
        r.import_package(
            empty_code,
            unknown_pkg,
            &ScriptNames::default(),
            |_, _, _| Ok(())
        )
        .is_err()
    );
    assert_eq!(r.lobby.messages(), before_msgs);
    assert_eq!(r.workshop, before_workshop);

    let valid_pkg = make_pkg(&en_script, json!([]), json!([]));
    assert!(
        r.import_package(empty_code, valid_pkg, &ScriptNames::default(), |_, _, _| {
            Err(invalid("rejected preparation"))
        })
        .is_err()
    );
    assert_eq!(r.lobby.messages(), before_msgs);
    assert_eq!(r.workshop, before_workshop);
}
