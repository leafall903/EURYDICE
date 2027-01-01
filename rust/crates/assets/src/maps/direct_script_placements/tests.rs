use super::*;
use orpheus_statescript::{
    script_expr, script_graph::GraphStore, script_wire::Value as ScriptValue,
};
use std::{fs, path::PathBuf};

fn contract() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/direct-script-placements-v1.json"
    ))
    .unwrap()
}

fn object<const N: usize>(name: &str, fields: [(&str, Value); N]) -> Object {
    let types = Types::get();
    let class = types.class_named(name).unwrap().hash;
    Object::new(
        class,
        fields
            .into_iter()
            .map(|(key, value)| (types.field_named(class, key).unwrap().hash, value))
            .collect(),
    )
}

fn binding(graph: u64, variable: u64, value: Object) -> Value {
    let entry = object(
        "STUStatescriptSchemaEntry",
        [
            ("m_0D09D2D9", Value::Guid(guid_from_parts(0x01c, variable))),
            ("m_value", Value::Object(value)),
        ],
    );
    Value::Object(object(
        "STUStatescriptGraphWithOverrides",
        [
            ("m_graph", Value::Guid(guid_from_parts(0x01b, graph))),
            ("m_1EB5A024", Value::Array(vec![Value::Object(entry)])),
        ],
    ))
}

fn instance(graphs: Vec<Value>) -> Asset {
    Asset {
        instances: vec![Some(object(
            "STUStatescriptComponentInstanceData",
            [("m_6D10093E", Value::Array(graphs))],
        ))],
    }
}

fn placement(definition: u64, identifier: u64, component: Asset) -> EntityPlaceable {
    EntityPlaceable {
        definition,
        identifier,
        client_id: 0,
        order: (11, 0),
        uuid: [0; 16],
        position: [0.0; 3],
        scale: [1.0; 3],
        rotation: [0.0, 0.0, 0.0, 1.0],
        rail_start: None,
        capture_area: None,
        rail_curve: None,
        components: vec![component],
    }
}

fn key(mode: u32) -> String {
    guid_hex(guid_from_parts(GAMEMODE_TYPE, u64::from(mode)))
}

#[test]
fn direct_bindings_follow_authored_order_and_keep_overrides_local() {
    let case = contract();
    let input = &case["input"];
    let expected = &case["expected"];
    let [first, second, third]: [u32; 3] = serde_json::from_value(input["modes"].clone()).unwrap();
    let [main, other]: [u64; 2] =
        serde_json::from_value(input["definition_graphs"].clone()).unwrap();
    let variable = input["variable"].as_u64().unwrap();
    let integer = |id, n| {
        binding(
            id,
            variable,
            object("STUConfigVarInt", [("m_value", Value::Int(n))]),
        )
    };
    let default = input["default"].as_i64().unwrap();
    let definition = guid_from_parts(0x003, input["definition"].as_u64().unwrap());
    let scripts = object(
        "STUStatescriptComponent",
        [(
            "m_B634821A",
            Value::Array(vec![integer(main, default), integer(other, default)]),
        )],
    );
    let root = object(
        "STUEntityDefinition",
        [(
            "m_componentMap",
            Value::Map(vec![(u64::from(scripts.class), Some(1))]),
        )],
    );
    let defs = build_def_cache(&HashMap::from([(
        definition,
        Asset {
            instances: vec![Some(root), Some(scripts)],
        },
    )]))
    .unwrap();
    let scoped = |id| guid_from_parts(0x01c, id);
    let allowed = BTreeMap::from([
        (first, vec![scoped(1), scoped(2)]),
        (second, vec![scoped(2)]),
    ]);
    let mut entities: Vec<_> = input["overrides"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, value)| {
            placement(
                definition,
                scoped(i as u64 + 1),
                instance(vec![
                    integer(input["instance_graph"].as_u64().unwrap(), default),
                    integer(main, value.as_i64().unwrap()),
                ]),
            )
        })
        .collect();
    entities[1].position = serde_json::from_value(input["position"].clone()).unwrap();
    entities.push(placement(
        definition,
        scoped(3),
        instance(vec![integer(
            input["excluded_graph"].as_u64().unwrap(),
            default,
        )]),
    ));
    let mut parsed = ParsedMap {
        first_entity: input["first_entity"].as_u64().unwrap() as u32,
        entities,
        capture_areas: HashMap::new(),
    };
    let mut roots = BTreeSet::new();
    let table = derive(
        &parsed,
        &defs,
        &[first, second, third],
        &allowed,
        &mut roots,
    )
    .unwrap();
    assert_eq!(json!(roots), expected["roots"]);
    let rows = |mode| table[&key(mode)].as_array().unwrap();
    for (mode, places) in [
        (first, "first_mode_places"),
        (second, "second_mode_places"),
        (third, "third_mode_places"),
    ] {
        let ids: Vec<_> = rows(mode).iter().map(|row| &row["placeable"]).collect();
        assert_eq!(json!(ids), expected[places]);
    }
    assert_eq!(rows(first)[0]["position"], expected["origin"]);
    assert_eq!(rows(first)[1]["position"], input["position"]);
    assert_eq!(rows(first)[1], rows(second)[0]);
    for (index, row) in rows(first).iter().enumerate() {
        let bindings = row["script_bindings"].as_array().unwrap();
        let order: Vec<_> = bindings.iter().map(|b| &b["graph"]).collect();
        assert_eq!(json!(order), expected["ordered_graphs"]);
        let var = variable.to_string();
        assert_eq!(bindings[0]["variables"][&var], input["overrides"][index]);
        assert_eq!(bindings[1]["variables"][&var], default);
    }
    parsed.entities[0].identifier = 0;
    let global = derive(&parsed, &defs, &[third], &allowed, &mut BTreeSet::new()).unwrap();
    assert_eq!(global[&key(third)][0], rows(first)[0]);
    let mut uncommitted = BTreeSet::new();
    let duplicate =
        derive(&parsed, &defs, &[first, first], &allowed, &mut uncommitted).unwrap_err();
    assert!(duplicate.to_string().contains("duplicate mode"));
    assert!(uncommitted.is_empty());
    // The corrupt override is visible in the first two modes only. The
    // valid global record remains usable when deriving the third mode.
    parsed.entities[1].components = vec![instance(vec![binding(
        main,
        variable,
        object("STUConfigVarFloat", [("m_value", Value::Float(f64::NAN))]),
    )])];
    let bad = derive(&parsed, &defs, &[first, second], &allowed, &mut uncommitted).unwrap_err();
    assert!(
        bad.to_string()
            .contains(&format!("graph {main}, slot {variable}"))
    );
    assert!(uncommitted.is_empty());
    assert_eq!(
        derive(&parsed, &defs, &[third], &allowed, &mut BTreeSet::new()).unwrap(),
        global
    );
    parsed.entities[0].position[0] = f32::NAN;
    let mut invalid_roots = BTreeSet::new();
    assert!(derive(&parsed, &defs, &[third], &allowed, &mut invalid_roots).is_err());
    assert!(invalid_roots.is_empty());
}

#[test]
fn direct_sources_respect_component_permissions_without_hiding_sibling_roots() {
    let case = contract();
    let input = &case["input"];
    let definition = guid_from_parts(0x003, input["definition"].as_u64().unwrap());
    let mode = input["modes"][0].as_u64().unwrap() as u32;
    let [client, server]: [u64; 2] =
        serde_json::from_value(input["definition_graphs"].clone()).unwrap();
    let source = |graph| {
        binding(
            graph,
            input["variable"].as_u64().unwrap(),
            object("STUConfigVarInt", [("m_value", Value::Int(1))]),
        )
    };
    let component = |graph, flag| {
        object(
            "STUStatescriptComponent",
            [
                ("m_clientOnly", Value::UInt(flag)),
                ("m_B634821A", Value::Array(vec![source(graph)])),
            ],
        )
    };
    let cache = |sibling: Option<u64>| {
        let mut components = vec![(1, Some(1))];
        if sibling.is_some() {
            components.push((2, Some(2)));
        }
        let root = object(
            "STUEntityDefinition",
            [("m_componentMap", Value::Map(components))],
        );
        let asset = Asset {
            instances: vec![
                Some(root),
                Some(component(client, 1)),
                sibling.map(|id| component(id, 0)),
            ],
        };
        build_def_cache(&HashMap::from([(definition, asset)])).unwrap()
    };
    let parsed = ParsedMap {
        first_entity: 0,
        entities: vec![placement(definition, 0, instance(vec![source(client)]))],
        capture_areas: HashMap::new(),
    };
    let modes = BTreeMap::new();
    let mut roots = BTreeSet::new();
    let only_client = derive(&parsed, &cache(None), &[mode], &modes, &mut roots).unwrap();
    assert_eq!(only_client[&key(mode)], json!([]));
    assert!(roots.is_empty());
    let defs = cache(Some(server));
    let mixed = derive(&parsed, &defs, &[mode], &modes, &mut roots).unwrap();
    assert_eq!(mixed[&key(mode)][0]["script_bindings"][0]["graph"], server);
    assert_eq!(roots, BTreeSet::from([server as u32]));
    assert_eq!(
        placement_script_bindings(&parsed.entities[0], &defs).len(),
        2
    );
    assert!(derive(&parsed, &cache(Some(client)), &[mode], &modes, &mut roots).is_err());
}

#[test]
fn direct_message_overrides_preserve_local_topics_and_explicit_empty_values() {
    let case = contract();
    let input = &case["input"];
    let mode = input["modes"][0].as_u64().unwrap() as u32;
    let graph = input["instance_graph"].as_u64().unwrap();
    let variable = input["variable"].as_u64().unwrap();
    let topics: Vec<u64> = serde_json::from_value(input["message_topics"].clone()).unwrap();
    let message = |index: u64, key| {
        let topic = if index == 0 {
            0
        } else {
            guid_from_parts(0x025, index)
        };
        binding(
            graph,
            variable,
            object(
                "STUConfigVarGameMessage",
                [
                    ("m_gameMessage", Value::Guid(topic)),
                    ("m_resourceKey", Value::Guid(key)),
                ],
            ),
        )
    };
    let parsed = ParsedMap {
        first_entity: 0,
        entities: topics
            .iter()
            .map(|&id| placement(0, 0, instance(vec![message(id, 0)])))
            .collect(),
        capture_areas: HashMap::new(),
    };
    let mut roots = BTreeSet::new();
    let table = derive(
        &parsed,
        &DefCache::default(),
        &[mode],
        &BTreeMap::new(),
        &mut roots,
    )
    .unwrap();
    assert_eq!(roots, BTreeSet::from([graph as u32]));
    let rows = table[&key(mode)].as_array().unwrap();
    assert_eq!(rows.len(), topics.len());
    for (row, index) in rows.iter().zip(topics) {
        let operand = &row["script_bindings"][0]["variables"][variable.to_string()];
        assert_eq!(operand["$"], "STUConfigVarGameMessage");
        assert_eq!(operand["m_gameMessage"].is_null(), index == 0);
        let value = script_expr::evaluate(operand, &mut script_expr::EmptyContext).unwrap();
        let expected = if index == 0 {
            0
        } else {
            guid_from_parts(0x025, index)
        };
        assert_eq!(value, ScriptValue::Asset(expected));
    }

    // A resource key requires resolution and is not a literal message.
    let keyed = instance(vec![message(1, 1)]);
    let overrides = placement_script_bindings(&placement(0, 0, keyed), &DefCache::default());
    assert!(overrides[&(graph as u32)].is_empty());
}

#[test]
fn direct_animation_overrides_round_trip_through_the_native_evaluator() {
    let case = contract();
    let input = &case["input"];
    let guid = u64::from_str_radix(
        input["animation"]
            .as_str()
            .unwrap()
            .trim_start_matches("0x"),
        16,
    )
    .unwrap();
    for animation in [
        guid,
        case["expected"]["null_animation_asset"].as_u64().unwrap(),
    ] {
        let value = object(
            "STUConfigVarAnimation",
            [("m_animation", Value::Guid(animation))],
        );
        let component = instance(vec![binding(
            input["instance_graph"].as_u64().unwrap(),
            input["variable"].as_u64().unwrap(),
            value,
        )]);
        let parsed = ParsedMap {
            first_entity: 0,
            entities: vec![placement(0, 0, component)],
            capture_areas: HashMap::new(),
        };
        let mode = input["modes"][0].as_u64().unwrap() as u32;
        let table = derive(
            &parsed,
            &DefCache::default(),
            &[mode],
            &BTreeMap::new(),
            &mut BTreeSet::new(),
        )
        .unwrap();
        let config =
            &table[&key(mode)][0]["script_bindings"][0]["variables"][input["variable"].to_string()];
        assert_eq!(config["$"], "STUConfigVarAnimation");
        assert_eq!(config["m_animation"].is_null(), animation == 0);
        let value = script_expr::evaluate(config, &mut script_expr::EmptyContext).unwrap();
        assert_eq!(value, ScriptValue::Asset(animation));
    }
}

#[test]
fn entity_record_must_contain_its_own_pose_and_component_table() {
    let start = 16;
    let mut data = vec![0u8; start + 24 + 112 + 8];
    data[..4].copy_from_slice(&1u32.to_le_bytes());
    data[8..12].copy_from_slice(&(start as u32).to_le_bytes());
    data[start + 19] = ENTITY;
    let length = start + 20;
    // The following record's bytes cannot supply a missing position.
    data[length..length + 4].copy_from_slice(&48u32.to_le_bytes());
    assert!(parse_map_chunks(&[], &[], &data).is_err());
    data[length..length + 4].copy_from_slice(&136u32.to_le_bytes());
    let parsed = parse_map_chunks(&[], &[], &data).unwrap();
    assert_eq!(
        json!(parsed.entities[0].position),
        contract()["expected"]["origin"]
    );
    let count = start + 24 + 64;
    data[count..count + 4].copy_from_slice(&1u32.to_le_bytes());
    assert!(parse_map_chunks(&[], &[], &data).is_err());
    data[length..length + 4].copy_from_slice(&200u32.to_le_bytes());
    assert!(parse_map_chunks(&[], &[], &data).is_err());
}

#[test]
#[ignore = "tier:t3a-runtime: requires a freshly derived 104319 ORPHEUS_RUNTIME_DIR"]
fn prepared_direct_placements_cover_modes_and_resolve_every_graph() {
    let dir = PathBuf::from(std::env::var_os("ORPHEUS_RUNTIME_DIR").unwrap());
    let catalog: Json = serde_json::from_slice(&fs::read(dir.join(GAME_MAPS)).unwrap()).unwrap();
    let graphs = GraphStore::load(dir.join(crate::graphs::GAME_GRAPHS)).unwrap();
    let mut multiple = 0;
    let mut origin = 0;
    let mut pairs = 0;
    let mut placements = 0;
    let mut attachments = 0;
    let mut roots = BTreeSet::new();
    assert_eq!(catalog.as_object().unwrap().len(), 95);
    for (map, entry) in catalog.as_object().unwrap() {
        let modes: BTreeSet<_> = entry["modes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap())
            .collect();
        let table = entry["direct_script_placements_by_mode"]
            .as_object()
            .unwrap_or_else(|| panic!("{map} has no direct bindings catalogue"));
        assert_eq!(
            table.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            modes,
            "{map}"
        );
        for (mode, rows) in table {
            let rows = rows.as_array().unwrap();
            assert!(!rows.is_empty(), "{map}/{mode}");
            pairs += 1;
            placements += rows.len();
            let mut last = None;
            for row in rows {
                let placeable = row["placeable"].as_u64().unwrap();
                assert!(
                    last.is_none_or(|before| before < placeable),
                    "{map}/{mode}/{placeable}"
                );
                last = Some(placeable);
                let position: [f64; 3] = serde_json::from_value(row["position"].clone()).unwrap();
                assert!(position.iter().all(|v| v.is_finite()));
                origin += usize::from(position == [0.0; 3]);
                let bindings = row["script_bindings"].as_array().unwrap();
                multiple += usize::from(bindings.len() > 1);
                attachments += bindings.len();
                assert!(!bindings.is_empty());
                let mut unique = BTreeSet::new();
                for binding in bindings {
                    let graph = u32::try_from(binding["graph"].as_u64().unwrap()).unwrap();
                    assert!(unique.insert(graph), "{map}/{mode}/{placeable}");
                    roots.insert(graph);
                    assert!(binding["variables"].is_object());
                    assert!(
                        graphs.graph(graph).is_some(),
                        "{map}/{mode}/{placeable} missing {graph}"
                    );
                }
            }
        }
    }
    assert_eq!((pairs, placements, attachments), (350, 25_958, 26_351));
    assert_eq!((roots.len(), multiple, origin), (149, 388, 59));

    // Every shipped pair has attachments. Exercise empty mode entries through
    // the same generator on a map without ENTITY records.
    let case = contract();
    let modes: Vec<u32> = serde_json::from_value(case["input"]["modes"].clone()).unwrap();
    let blank = ParsedMap {
        first_entity: 0,
        entities: Vec::new(),
        capture_areas: HashMap::new(),
    };
    let mut blank_roots = BTreeSet::new();
    let empty = derive(
        &blank,
        &DefCache::default(),
        &modes,
        &BTreeMap::new(),
        &mut blank_roots,
    )
    .unwrap();
    assert!(!modes.is_empty());
    assert_eq!(empty.as_object().unwrap().len(), modes.len());
    for mode in modes {
        assert_eq!(empty[&key(mode)], json!([]));
    }
    assert!(blank_roots.is_empty());
}
