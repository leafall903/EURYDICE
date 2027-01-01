#![cfg(test)]

use super::{load_names, read_script};
use orpheus_workshop::{
    ScriptName, ScriptNameUse, ScriptNames, WorkshopPlayerState, WorkshopValue, WorkshopVm,
    WorkshopWorldSnapshot,
};
use std::{collections::BTreeMap, fs, path::PathBuf};

fn check_named_math(names: &ScriptNames) {
    #[derive(serde::Deserialize)]
    struct Fixture {
        script: Vec<String>,
        expected: BTreeMap<String, f64>,
    }
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../../../fixtures/behavior/workshop-power-modulo-v1.json"
    ))
    .expect("power and modulo contract");
    let dir = tempfile::tempdir().expect("script directory");
    let file = dir.path().join("named_math.txt");
    fs::write(&file, fixture.script.join("\n")).expect("write script");
    let program = read_script(&file, names).expect("read localized operation names");
    assert_eq!(program.unknown_summary_line(), None);
    assert!(!program.rules[0].disabled);
    let mut vm = WorkshopVm::new(program);
    let world = WorkshopWorldSnapshot {
        tick: 1,
        game_in_progress: true,
        players: vec![WorkshopPlayerState {
            entity: 1,
            slot: 0,
            team: 0,
            alive: true,
            has_spawned: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(vm.step_tick(&world).is_empty());
    for (name, value) in fixture.expected {
        assert_eq!(
            vm.global_var(&name),
            Some(&WorkshopValue::Number(value)),
            "{name}"
        );
    }
}

#[test]
fn localized_power_and_modulo_reach_the_vm_with_colliding_variable_names() {
    use ScriptNameUse::{Call, Plain};
    let names = [
        ("乘方", "Raise To Power", Call),
        ("乘方", "Raise To Power", Plain),
        ("余数", "Modulo", Call),
        ("余数", "Modulo", Plain),
        ("修改全局变量", "Modify Global Variable", Call),
        ("修改玩家变量", "Modify Player Variable", Call),
        (
            "在索引处修改全局变量",
            "Modify Global Variable At Index",
            Call,
        ),
        (
            "在索引处修改玩家变量",
            "Modify Player Variable At Index",
            Call,
        ),
    ]
    .into_iter()
    .map(|(name, english, r#use)| ScriptName {
        name: name.into(),
        english: english.into(),
        r#use,
    })
    .collect();
    check_named_math(&ScriptNames::new(BTreeMap::from([(
        "synthetic".into(),
        names,
    )])));
}

#[test]
#[ignore = "tier:t3a-runtime: requires the 104319 Workshop catalog in ORPHEUS_RUNTIME_DIR"]
fn prepared_localized_power_and_modulo_reach_the_vm() {
    let data =
        PathBuf::from(std::env::var_os("ORPHEUS_RUNTIME_DIR").expect("set ORPHEUS_RUNTIME_DIR"))
            .join("data");
    check_named_math(&load_names(&data).expect("load Workshop names"));
}
