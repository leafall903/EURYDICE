#![cfg(test)]

use super::{ScriptNames, read_script};
use orpheus_workshop::{WorkshopValue, WorkshopVm, WorkshopWorldSnapshot};
use std::{collections::BTreeMap, fs, io};

#[derive(serde::Deserialize)]
struct Contract {
    actions: Vec<String>,
    expected: BTreeMap<String, f64>,
    reference: Vec<String>,
    invalid: Vec<String>,
}

fn contract() -> Contract {
    serde_json::from_str(include_str!(
        "../../../../fixtures/behavior/workshop-conditionals-v1.json"
    ))
    .expect("conditional expression contract")
}

fn script(actions: &str) -> String {
    format!(r#"rule("Branch") {{ event {{ Ongoing - Global; }} actions {{ {actions} }} }}"#)
}

#[test]
fn conditional_expressions_only_draw_random_values_in_the_selected_arm() {
    let case = contract();
    let dir = tempfile::tempdir().expect("script directory");
    let path = dir.path().join("choice.ow");
    let run = |actions: &[String], seed| {
        fs::write(&path, script(&actions.join("\n"))).expect("write script");
        let program = read_script(&path, &ScriptNames::default()).expect("read conditionals");
        assert_eq!(program.unknown_summary_line(), None);
        let mut vm = WorkshopVm::with_seed(program, seed);
        assert!(vm.step_tick(&WorkshopWorldSnapshot::default()).is_empty());
        vm
    };
    for seed in [11, 72] {
        let vm = run(&case.actions, seed);
        let reference = run(&case.reference, seed);
        for (name, value) in &case.expected {
            assert_eq!(
                vm.global_var(name),
                Some(&WorkshopValue::Number(*value)),
                "{name}"
            );
        }
        for name in ["Roll", "Next"] {
            let expected = reference.global_var(name).expect("reference draw");
            assert!(matches!(expected, WorkshopValue::Number(_)));
            assert_eq!(vm.global_var(name), Some(expected), "{name}, seed {seed}");
        }
    }
}

#[test]
fn script_reader_rejects_incomplete_choices_and_wrong_branch_counts() {
    let dir = tempfile::tempdir().expect("script directory");
    let path = dir.path().join("choice.ow");
    for expr in contract().invalid {
        fs::write(&path, script(&format!("Global.X = {expr};"))).expect("write script");
        let error = read_script(&path, &ScriptNames::default()).expect_err(&expr);
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{expr}");
        if expr.contains("If-Then-Else") {
            assert!(
                error
                    .to_string()
                    .contains("If-Then-Else expects 3 arguments"),
                "{error}"
            );
        }
    }
}
