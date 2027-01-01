use super::*;
use crate::{script_expr, script_wire::Value as ScriptValue};
use serde_json::{Value as Json, json};

fn contract() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/direct-script-placements-v1.json"
    )))
    .unwrap()
}

#[test]
fn disk_direct_catalog_preserves_per_mode_overrides_and_typed_empty_topics() {
    let case = contract();
    let input = &case["input"];
    let expected = &case["expected"];
    let modes: [u64; 3] = serde_json::from_value(input["modes"].clone()).unwrap();
    let [first, second, empty] = modes.map(|id| format!("{id:x}"));
    let slot = input["variable"].as_u64().unwrap() as u32;
    let row = |index: usize| {
        json!({
            "placeable": expected["first_mode_places"][index],
            "position": input["position"],
            "script_bindings": [
                {"graph": input["definition_graphs"][0], "variables": {(slot.to_string()): input["overrides"][index]}},
                {"graph": input["instance_graph"], "variables": {(slot.to_string()): {"$":"STUConfigVarGameMessage","m_gameMessage":input["readback_topics"][index]}}}
            ]
        })
    };
    let mut catalog = json!({"51":{
        "modes": [first, second, empty],
        "direct_script_placements_by_mode": {
            (first.clone()): [row(0), row(1)],
            (second.clone()): [row(1)],
            (empty.clone()): []
        }
    }});
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game_maps_174.json");
    let load = |raw: &Json| {
        std::fs::write(&path, raw.to_string()).unwrap();
        MapCatalog::load(&path)
    };
    let parsed = load(&catalog).unwrap();
    let rows = parsed.direct_placements(0x51, modes[0]);
    assert_eq!(rows.len(), 2);
    for (index, placement) in rows.iter().enumerate() {
        assert_eq!(
            placement.script_bindings[0].variables[&slot],
            input["overrides"][index]
        );
        let topic = &placement.script_bindings[1].variables[&slot];
        let expected = if index == 0 { 0x0240_0000_0000_0037 } else { 0 };
        assert_eq!(
            script_expr::evaluate(topic, &mut script_expr::EmptyContext).unwrap(),
            ScriptValue::Asset(expected)
        );
    }
    let other = parsed.direct_placements(0x51, modes[1]);
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].placeable, rows[1].placeable);
    assert_eq!(other[0].script_bindings, rows[1].script_bindings);
    assert!(parsed.direct_placements(0x51, modes[2]).is_empty());
    for invalid in input["invalid_topics"].as_array().unwrap() {
        catalog["51"]["direct_script_placements_by_mode"][&second][0]["script_bindings"][1]["variables"]
            [slot.to_string()] = invalid.clone();
        let err = load(&catalog).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(
            err.to_string()
                .contains(&format!("mode {second}, placement {}", rows[1].placeable)),
            "{err}"
        );
    }
}

#[test]
fn catalog_rejects_duplicate_map_mode_and_override_keys_before_overwrite() {
    let case = contract();
    for pair in case["input"]["duplicate_keys"].as_array().unwrap() {
        let err = MapCatalog::from_json(pair[0].as_str().unwrap()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains(pair[1].as_str().unwrap()), "{err}");
    }
}
