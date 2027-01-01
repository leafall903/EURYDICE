use super::*;
use crate::script_graph::asset_guid;

#[derive(Default)]
struct DeliveryProbe(Vec<(u16, u64, Variables)>, Vec<(u32, u64, Variables)>);

impl World for DeliveryProbe {
    fn entity_variable(&mut self, _: u32, _: u32) -> Option<Value> {
        None
    }
    fn position(&mut self, _: u32) -> Option<[f64; 3]> {
        None
    }
    fn messaging_mut(&mut self) -> Option<&mut dyn WorldMessaging> {
        Some(self)
    }
}

impl WorldMessaging for DeliveryProbe {
    fn observe_local_game_message(&mut self, _: Site, _: u64) -> bool {
        false
    }
    fn play_script(&mut self, _: Site, _: u32, _: PlayScript) -> bool {
        false
    }
    fn route_game_message(&mut self, site: Site, topic: u64, values: &Variables) -> bool {
        self.0.push((site.instance, topic, values.clone()));
        true
    }
    fn send_message(&mut self, _: Site, target: u32, topic: u64, values: &Variables) -> bool {
        self.1.push((target, topic, values.clone()));
        true
    }
}

fn contract() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/script-instance-message-routing-v1.json"
    )))
    .unwrap()
}

#[test]
fn directed_actions_resolve_typed_instance_topics_before_external_delivery() {
    let fixture = contract();
    let input = &fixture["input"];
    let slot = input["topic_slot"].as_u64().unwrap() as u32;
    let topic = asset_guid(&input["topics"][0]).unwrap();
    let target = input["sender"].as_u64().unwrap() as u32;
    let mut sender = paired(input, false);
    sender["nodes"][1]["class"] = json!("STUStatescriptActionSendGameMessage");
    sender["nodes"][1]["fields"]["m_targets"] = var(85, false);
    sender["nodes"][1]["fields"]["m_outPlug"] = plug(&[], &[]);
    let mut root = Root::new(1, 72);
    root.variables.insert(slot, Value::Asset(topic));
    root.variables.insert(85, Value::Entity(target));
    let mut probe = DeliveryProbe::default();
    let snapshot = initialize(
        &store(vec![sender]),
        51,
        Variables::new(),
        vec![root],
        &mut probe,
        MAX_INIT_WORK,
    )
    .unwrap();
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    let payload = Value::Integer(input["payload"].as_i64().unwrap());
    assert_eq!(
        probe.1,
        vec![(target, topic, Variables::from([(7, payload)]))]
    );
    assert!(probe.0.is_empty());
    assert!(snapshot.frame_actions.is_empty());
    assert!(!snapshot.instances[&1].variables.contains_key(&81));
}

#[test]
fn directed_message_looks_up_the_current_instances_authored_topic_map() {
    let input = &contract()["input"];
    let keys = &input["selection_keys"];
    let topics = &input["topics"];
    let pair = |key: &Json, topic: &Json| {
        json!({
            "$":"STU_98DD1872",
            "m_key":{"$":"STU_B70476F3","m_548E5344":key},
            "m_value":{"$":"STUConfigVarGameMessage","m_gameMessage":topic}
        })
    };
    let table = script_expr::evaluate(
        &json!({"$":"STU_7757D403","m_configVars":[
            pair(&keys[0], &topics[0]), pair(&keys[0], &topics[1]), pair(&keys[1], &topics[1])
        ]}),
        &mut script_expr::EmptyContext,
    )
    .unwrap();
    let mut sender = paired(input, false);
    sender["nodes"][1]["class"] = json!("STUStatescriptActionSendGameMessage");
    let fields = &mut sender["nodes"][1]["fields"];
    fields["m_gameMessage"] = input["lookup"].clone();
    fields["m_targets"] = var(85, false);
    fields["m_outPlug"] = plug(&[], &[]);
    let mut roots = vec![];
    let mut expected = vec![];
    for (i, key) in keys.as_array().unwrap().iter().enumerate() {
        let target = input["sender"].as_u64().unwrap() as u32 + i as u32;
        let mut root = Root::new(i as u16 + 1, 72);
        root.variables.insert(85, Value::Entity(target));
        root.variables.insert(86, table.clone());
        root.variables
            .insert(87, Value::Asset(asset_guid(key).unwrap()));
        roots.push(root);
        let payload = Value::Integer(input["payload"].as_i64().unwrap());
        expected.push((
            target,
            asset_guid(&topics[i]).unwrap(),
            Variables::from([(7, payload)]),
        ));
    }
    let mut probe = DeliveryProbe::default();
    let snap = initialize(
        &store(vec![sender]),
        51,
        Variables::new(),
        roots,
        &mut probe,
        MAX_INIT_WORK,
    )
    .unwrap();
    assert!(snap.diagnostics.is_empty(), "{:?}", snap.diagnostics);
    probe.1.sort_by_key(|(target, _, _)| *target);
    assert_eq!(probe.1, expected);
    assert!(probe.0.is_empty());
    assert!(snap.frame_actions.is_empty());
}

#[test]
fn invalid_map_topics_and_malformed_payloads_do_not_route_or_continue() {
    let input = &contract()["input"];
    let key = Value::Asset(asset_guid(&input["selection_keys"][0]).unwrap());
    let topic = Value::Asset(asset_guid(&input["topics"][0]).unwrap());
    for case in [
        "missing",
        "entity_scope",
        "bad_identifier",
        "wrong_type",
        "wrong_key",
        "duplicate_slot",
        "missing_slot",
        "wrong_slot_type",
        "wide_slot",
        "reserved_target",
    ] {
        let mut sender = paired(input, false);
        sender["nodes"][1]["class"] = json!("STUStatescriptActionSendGameMessage");
        let fields = &mut sender["nodes"][1]["fields"];
        fields["m_gameMessage"] = input["lookup"].clone();
        fields["m_targets"] = var(85, false);
        let mut root = Root::new(1, 72);
        root.variables.insert(85, Value::Entity(65));
        root.variables
            .insert(input["topic_slot"].as_u64().unwrap() as u32, topic.clone());
        root.variables
            .insert(86, Value::Map(vec![(key.clone(), topic.clone())]));
        root.variables.insert(87, key.clone());
        let mut issue = Issue::UnsupportedField("dynamic game message topic");
        match case {
            "missing" => {
                assert_eq!(root.variables.shift_remove(&87), Some(key.clone()));
            }
            "entity_scope" => {
                fields["m_gameMessage"]["m_expression"]["m_dynamicVars"][1] = var(87, true)
            }
            "bad_identifier" => {
                fields["m_gameMessage"]["m_expression"]["m_dynamicVars"][1]["m_identifier"] =
                    json!(87.5)
            }
            "wrong_type" => {
                root.variables
                    .insert(86, Value::Map(vec![(key.clone(), key.clone())]));
            }
            "wrong_key" => {
                root.variables.insert(
                    87,
                    Value::Asset(asset_guid(&input["selection_keys"][1]).unwrap()),
                );
            }
            "duplicate_slot" => {
                let item = fields["m_params"][0].clone();
                fields["m_params"] = json!([item, item]);
                issue = Issue::UnsupportedField("dynamic game message parameters");
            }
            "missing_slot" => {
                fields["m_params"] = json!([{"m_value":3}]);
                issue = Issue::UnsupportedField("dynamic game message parameters");
            }
            "wrong_slot_type" | "wide_slot" => {
                fields["m_params"][0]["m_B5051BCE"] = input[case].clone();
                issue = Issue::UnsupportedField("dynamic game message parameters");
            }
            "reserved_target" => {
                root.variables
                    .insert(85, Value::Entity(input[case].as_u64().unwrap() as u32));
                issue = Issue::UnsupportedField("external game message delivery");
            }
            _ => unreachable!(),
        }
        let mut probe = DeliveryProbe::default();
        let snap = initialize(
            &store(vec![sender]),
            51,
            Variables::from([(87, key.clone())]),
            vec![root],
            &mut probe,
            MAX_INIT_WORK,
        )
        .unwrap();
        assert!(probe.0.is_empty() && probe.1.is_empty(), "{case}");
        assert!(snap.frame_actions.is_empty(), "{case}");
        assert_eq!(snap.diagnostics.len(), 1, "{case}: {:?}", snap.diagnostics);
        assert_eq!(snap.diagnostics[0].issue, issue, "{case}");
    }
}

fn paired(input: &Json, literal: bool) -> Json {
    let variable = var(input["topic_slot"].as_u64().unwrap() as u32, false);
    let topic = if literal {
        json!({"$":"STUConfigVarGameMessage", "m_gameMessage":input["topics"][0]})
    } else {
        variable
    };
    let mut broadcast = node(
        1,
        "STU_57692020",
        None,
        json!({
            "m_gameMessage":topic,
            "m_params":[{"m_B5051BCE":"0x0A40000000000007","m_value":input["payload"]}],
            "m_outPlug":plug(&[(2,"m_inPlug")],&[])
        }),
    );
    broadcast["fields"]["m_ADEB6E05"] = json!(true);
    let mut observer = node(
        2,
        "STU_1470EF32",
        None,
        json!({
            "m_gameMessage":topic,
            "m_BF5B22B7":[input["sync"]]
        }),
    );
    observer["fields"]["m_ADEB6E05"] = json!(true);
    observer["remote"] = json!(0);
    let mut g = graph(
        72,
        vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug":plug(&[(1,"m_inPlug")], &[])}),
            ),
            broadcast,
            observer,
            node(
                3,
                "STUStatescriptEntryGameMessage",
                None,
                json!({
                    "m_gameMessage":topic, "m_B60ABDA4":var(81,false),
                    "m_params":[{"m_B5051BCE":"0x0A40000000000007","m_out_Var":var(82,false)}]
                }),
            ),
        ],
        json!([]),
        json!([0, 3]),
    );
    g["remote"] = json!([2]);
    g
}

#[test]
fn broadcast_and_observer_share_one_topic_without_a_second_server_send() {
    let fixture = contract();
    let input = &fixture["input"];
    let slot = input["topic_slot"].as_u64().unwrap() as u32;
    let sender = input["sender"].as_u64().unwrap() as u32;
    let payload = Value::Integer(input["payload"].as_i64().unwrap());
    for literal in [false, true] {
        let mut probe = DeliveryProbe::default();
        let mut roots = vec![];
        for (index, topic) in input["topics"].as_array().unwrap().iter().enumerate() {
            let mut root = Root::new(index as u16 + 1, 72);
            root.variables
                .insert(slot, Value::Asset(asset_guid(topic).unwrap()));
            roots.push(root);
            if literal {
                break;
            }
        }
        let snap = initialize(
            &store(vec![paired(input, literal)]),
            sender,
            Variables::new(),
            roots,
            &mut probe,
            MAX_INIT_WORK,
        )
        .unwrap();
        assert!(snap.diagnostics.is_empty(), "{:?}", snap.diagnostics);
        assert_eq!(probe.0.len(), snap.instances.len());
        assert_eq!(snap.frame_actions.len(), snap.instances.len());
        for (&id, instance) in &snap.instances {
            let topic = asset_guid(&input["topics"][usize::from(id - 1)]).unwrap();
            let params = Variables::from([(7, payload.clone())]);
            let routes = probe
                .0
                .iter()
                .filter(|(i, t, p)| *i == id && *t == topic && p == &params)
                .count();
            assert_eq!(
                routes as u64,
                fixture["expected"]["routes_per_instance"].as_u64().unwrap()
            );
            let captured = snap
                .frame_actions
                .iter()
                .filter(|action| {
                    action.callout.instance == id
                        && action.callout.position == 2
                        && action.values.get(&(id, slot)) == Some(&Value::Asset(topic))
                })
                .count();
            assert_eq!(
                captured as u64,
                fixture["expected"]["projections_per_instance"]
                    .as_u64()
                    .unwrap()
            );
            assert_eq!(instance.variables[&81], Value::Entity(sender));
            assert_eq!(instance.variables[&82], payload);
        }
    }
}

#[test]
fn invalid_topics_and_unsynchronized_observer_actions_fail_closed() {
    let fixture = contract();
    let input = &fixture["input"];
    let slot = input["topic_slot"].as_u64().unwrap() as u32;
    let topic = asset_guid(&input["topics"][0]).unwrap();
    for value in [
        Value::Null,
        Value::Integer(topic as i64),
        Value::Asset(0x0240_0000_0000_0000),
        Value::Asset(0x0580_0000_0000_0001),
        Value::Asset(topic),
    ] {
        let mut graph = paired(input, false);
        let mut root = Root::new(1, 72);
        let issue = if value == Value::Asset(topic) {
            graph["nodes"][0]["fields"]["m_outPlug"] = plug(&[(2, "m_inPlug")], &[]);
            graph["nodes"][2]["fields"]["m_BF5B22B7"] = json!([]);
            Issue::UnsupportedField("client message projection")
        } else {
            Issue::UnsupportedField("dynamic game message topic")
        };
        root.variables.insert(slot, value);
        let mut probe = DeliveryProbe::default();
        let snapshot = initialize(
            &store(vec![graph]),
            51,
            Variables::from([(slot, Value::Asset(topic))]),
            vec![root],
            &mut probe,
            MAX_INIT_WORK,
        )
        .unwrap();
        assert!(probe.0.is_empty());
        assert!(snapshot.frame_actions.is_empty());
        assert!(
            snapshot.diagnostics.iter().any(|d| d.issue == issue),
            "{:?}",
            snapshot.diagnostics
        );
    }
}

#[test]
fn subscriptions_follow_live_instance_values_and_keep_room_and_command_boundaries() {
    let fixture = contract();
    let input = &fixture["input"];
    let slot = input["topic_slot"].as_u64().unwrap() as u32;
    let a = asset_guid(&input["topics"][0]).unwrap();
    let b = asset_guid(&input["topics"][1]).unwrap();
    let entry = |pos| {
        node(
            pos,
            "STUStatescriptEntryGameMessage",
            None,
            json!({
                "m_gameMessage":var(slot,false),
                "m_params":[{"m_B5051BCE":"0x0A40000000000007","m_out_Var":var(slot,false)}]
            }),
        )
    };
    let mut client = entry(1);
    client["client_only"] = json!(true);
    let mut wrong = entry(2);
    wrong["fields"]["m_params"][0]["m_B5051BCE"] = input["wrong_slot_type"].clone();
    let mut wide = entry(3);
    wide["fields"]["m_params"][0]["m_B5051BCE"] = input["wide_slot"].clone();
    let receivers = graph(
        72,
        vec![entry(0), client, wrong, wide],
        json!([]),
        json!([0, 1, 2, 3]),
    );
    let mut roots = vec![
        Root::new(1, 72),
        Root::new(2, 72),
        Root::scoped(3, 72, Arc::new(std::collections::BTreeSet::from([1]))),
    ];
    for (root, topic) in roots.iter_mut().zip([a, b, b]) {
        root.variables.insert(slot, Value::Asset(topic));
    }
    let mut probe = DeliveryProbe::default();
    let mut vm = Component::start(
        Arc::new(store(vec![receivers])),
        51,
        Variables::new(),
        roots,
        0,
        &mut probe,
        MAX_INIT_WORK,
    )
    .unwrap();
    let message = || RoomMessage {
        id: a,
        parameters: Variables::new(),
    };
    assert_eq!(vm.queue_room_message_from(65, message()).unwrap(), 0);
    assert_eq!(vm.queue_command_message(message(), Some(0), 0).unwrap(), 0);
    assert_eq!(vm.queue_message(2, a, Variables::new()).unwrap(), 0);
    assert_eq!(vm.queue_message(3, b, Variables::new()).unwrap(), 0);
    assert_eq!(
        vm.queue_entity_message(a, Variables::from([(7, Value::Asset(b))]))
            .unwrap(),
        1
    );
    vm.run_now(&mut probe).unwrap();
    assert_eq!(vm.queue_entity_message(a, Variables::new()).unwrap(), 0);
    assert_eq!(
        vm.queue_entity_message(b, Variables::new()).unwrap() as u64,
        fixture["expected"]["subscriptions_after_rebinding"]
            .as_u64()
            .unwrap()
    );
    assert!(vm.snapshot().unwrap().diagnostics.is_empty());
}

fn resource(graph: &Json, key: &Json, value: Json) -> Json {
    json!({"$":"STU_9DB46B98","m_6525E98B":{
        "$":"STUStatescriptGraphWithOverrides","m_graph":graph,"m_75408640":0,
        "m_1EB5A024":[{"$":"STUStatescriptSchemaEntry","m_0D09D2D9":key,"m_value":value}]
    }})
}

fn resource_graph(index: u32, class: &str, config: Json) -> Json {
    graph(
        index,
        vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug":plug(&[(1,"m_beginPlug")], &[])}),
            ),
            node(1, class, Some(0), json!({"m_36F7B64C":config})),
        ],
        json!([1]),
        json!([0]),
    )
}

fn wrapper_resource(input: &Json, topic: &Json) -> Value {
    let config = resource(
        &input["wrapper_graph"],
        &input["wrapper_slot"],
        json!({"$":"STUConfigVarGameMessage","m_gameMessage":topic}),
    );
    script_expr::evaluate(&config, &mut script_expr::EmptyContext).unwrap()
}

#[test]
fn nested_resources_forward_instance_topics_and_retire_only_their_own_children() {
    let fixture = contract();
    let input = &fixture["input"];
    let slot = input["topic_slot"].as_u64().unwrap() as u32;
    let other = Value::Integer(99);
    let mut probe = DeliveryProbe::default();
    let graphs = store(vec![
        resource_graph(74, "STU_250A27EF", var(76, false)),
        resource_graph(
            73,
            "STU_818FAE46",
            resource(
                &input["leaf_graph"],
                &input["sync"]["m_0D09D2D9"],
                var(77, false),
            ),
        ),
        paired(input, false),
    ]);
    let roots = input["topics"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, topic)| {
            let mut root = Root::new(i as u16 + 1, 74);
            root.variables.insert(76, wrapper_resource(input, topic));
            root.variables.insert(slot, other.clone());
            root
        })
        .collect();
    let mut vm = Component::start_with_public_schema(
        Arc::new(graphs),
        51,
        Variables::from([(slot, other.clone())]),
        roots,
        0,
        &mut probe,
        MAX_INIT_WORK,
    )
    .unwrap();
    let snapshot = vm.snapshot().unwrap();
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(snapshot.variables[&slot], other);
    let child = |parent, graph| {
        let ids = snapshot
            .instances
            .iter()
            .filter_map(|(&id, instance)| {
                (instance.parent == Some((parent, 0)) && instance.graph == graph).then_some(id)
            })
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 1);
        ids[0]
    };
    let mut branches = Vec::new();
    for (i, topic) in input["topics"].as_array().unwrap().iter().enumerate() {
        let root = i as u16 + 1;
        let wrapper = child(root, 73);
        let leaf = child(wrapper, 72);
        let topic = asset_guid(topic).unwrap();
        assert_eq!(snapshot.instances[&root].variables[&slot], other);
        assert!(!snapshot.instances[&wrapper].variables.contains_key(&slot));
        assert_eq!(
            snapshot.instances[&wrapper].variables[&77],
            Value::Asset(topic)
        );
        assert_eq!(
            snapshot.instances[&leaf].variables[&slot],
            Value::Asset(topic)
        );
        assert_eq!(snapshot.instances[&leaf].variables[&81], Value::Entity(51));
        assert_eq!(
            probe
                .0
                .iter()
                .filter(|(id, t, _)| *id == leaf && *t == topic)
                .count(),
            1
        );
        assert_eq!(
            snapshot
                .frame_actions
                .iter()
                .filter(|action| {
                    action.callout.instance == leaf
                        && action.values.get(&(leaf, slot)) == Some(&Value::Asset(topic))
                })
                .count(),
            1
        );
        branches.push([wrapper, leaf]);
    }
    let count = fixture["expected"]["child_count_per_root"]
        .as_u64()
        .unwrap() as usize;
    assert_eq!(snapshot.instances.len(), branches.len() * (count + 1));
    vm.end_state(1, 0, &mut probe).unwrap();
    vm.run_now(&mut probe).unwrap();
    let snapshot = vm.snapshot().unwrap();
    assert!(
        branches[0]
            .iter()
            .all(|id| !snapshot.instances.contains_key(id))
    );
    assert!(
        branches[1]
            .iter()
            .all(|id| snapshot.instances.contains_key(id))
    );
    assert_eq!(snapshot.variables[&slot], other);
}

#[test]
fn malformed_resource_maps_never_publish_partial_children_or_messages() {
    let fixture = contract();
    let input = &fixture["input"];
    let graph = (
        Value::Integer(0x4065),
        Value::Asset(asset_guid(&input["leaf_graph"]).unwrap()),
    );
    let row = (
        Value::Integer(75),
        Value::Asset(asset_guid(&input["topics"][0]).unwrap()),
    );
    let graphs = Arc::new(store(vec![
        resource_graph(74, "STU_250A27EF", var(76, false)),
        paired(input, false),
    ]));
    for resource in [
        Value::Null,
        Value::Integer(0),
        Value::Map(vec![row.clone()]),
        Value::Map(vec![graph.clone(), graph.clone()]),
        Value::Map(vec![graph.clone(), row.clone(), row.clone()]),
        Value::Map(vec![
            graph.clone(),
            (Value::Integer(65536), Value::Integer(1)),
        ]),
        Value::Map(vec![(graph.0, row.1)]),
    ] {
        let mut root = Root::new(1, 74);
        root.variables.insert(76, resource);
        let mut probe = DeliveryProbe::default();
        let vm = Component::start(
            Arc::clone(&graphs),
            51,
            Variables::new(),
            vec![root],
            0,
            &mut probe,
            MAX_INIT_WORK,
        )
        .unwrap();
        let snapshot = vm.snapshot().unwrap();
        assert_eq!(snapshot.instances.len(), 1);
        assert!(
            snapshot
                .diagnostics
                .iter()
                .any(|d| d.site.instance == 1 && d.issue == Issue::InvalidSubScript),
            "{:?}",
            snapshot.diagnostics
        );
        assert!(probe.0.is_empty());
        assert!(snapshot.frame_actions.is_empty());
    }
}

#[test]
fn expression_selected_resources_inherit_the_private_scope() {
    let fixture = contract();
    let input = &fixture["input"];
    let config = json!({"$":"STU_919FD47C","m_expression":{
        "m_dynamicVars":[var(76,false)],"m_D99EF254":[1.0],"m_opcodes":[8,0,6,0,17,0]
    }});
    let graphs = store(vec![
        resource_graph(74, "STU_531AE5E5", config),
        graph(
            73,
            vec![node(0, "STUStatescriptEntry", None, json!({}))],
            json!([]),
            json!([0]),
        ),
    ]);
    let mut root = Root::server_only(74);
    root.variables.insert(
        76,
        Value::Array(vec![
            wrapper_resource(input, &input["topics"][0]),
            wrapper_resource(input, &input["topics"][1]),
        ]),
    );
    let snapshot = initialize(
        &graphs,
        51,
        Variables::new(),
        vec![root],
        &mut DeliveryProbe::default(),
        MAX_INIT_WORK,
    )
    .unwrap();
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(snapshot.instances.len(), 2);
    assert!(
        snapshot
            .instances
            .values()
            .all(|instance| instance.is_server_only())
    );
    let child = snapshot
        .instances
        .values()
        .find(|instance| instance.parent.is_some())
        .unwrap();
    assert_eq!(child.graph, 73);
    assert_eq!(
        child.variables[&77],
        Value::Asset(asset_guid(&input["topics"][1]).unwrap())
    );
    assert!(snapshot.frame_actions.is_empty());
}

#[test]
fn malformed_inline_override_is_rejected_before_key_types_are_erased() {
    let fixture = contract();
    let input = &fixture["input"];
    let payload = json!({"$":"STUConfigVarGameMessage","m_gameMessage":input["topics"][0]});
    for key in [
        "0x024000000000004B",
        "0x0D8000000001004B",
        "0x0D80000000004065",
    ] {
        let config = resource(&input["leaf_graph"], &json!(key), payload.clone());
        let graphs = store(vec![
            resource_graph(74, "STU_818FAE46", config),
            paired(input, false),
        ]);
        let mut probe = DeliveryProbe::default();
        let snapshot = initialize(
            &graphs,
            51,
            Variables::new(),
            vec![Root::new(1, 74)],
            &mut probe,
            MAX_INIT_WORK,
        )
        .unwrap();
        assert_eq!(snapshot.instances.len(), 1);
        assert!(
            snapshot
                .diagnostics
                .iter()
                .any(|d| d.issue == Issue::InvalidSubScript)
        );
        assert!(snapshot.frame_actions.is_empty());
        assert!(probe.0.is_empty());
    }
}

#[test]
fn remote_literal_payload_keeps_the_server_route_and_ordinary_listener() {
    let fixture = contract();
    let input = &fixture["input"];
    let expected = &fixture["expected"]["remote_literal_with_parameters"];
    let mut sender = paired(input, true);
    sender["nodes"][0]["fields"]["m_outPlug"] = plug(&[(2, "m_inPlug")], &[]);
    let params = sender["nodes"][1]["fields"]["m_params"].clone();
    sender["nodes"][2]["fields"]["m_params"] = params;
    let mut probe = DeliveryProbe::default();
    let snapshot = initialize(
        &store(vec![sender]),
        51,
        Variables::new(),
        vec![Root::new(1, 72)],
        &mut probe,
        MAX_INIT_WORK,
    )
    .unwrap();
    let topic = asset_guid(&input["topics"][0]).unwrap();
    let payload = Value::Integer(input["payload"].as_i64().unwrap());
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(
        probe.0,
        vec![(1, topic, Variables::from([(7, payload.clone())]))]
    );
    assert_eq!(
        probe.0.len() as u64,
        expected["broadcasts"].as_u64().unwrap()
    );
    assert_eq!(
        snapshot.frame_actions.len() as u64,
        expected["frame_actions"].as_u64().unwrap()
    );
    assert_eq!(snapshot.instances[&1].variables[&81], Value::Entity(51));
    assert_eq!(snapshot.instances[&1].variables[&82], payload);
}

#[test]
fn malformed_projection_does_not_fall_through_to_a_server_broadcast() {
    let fixture = contract();
    let input = &fixture["input"];
    let slot = input["topic_slot"].as_u64().unwrap() as u32;
    let topic = asset_guid(&input["topics"][0]).unwrap();
    for kind in [
        "not_array",
        "bad_slot",
        "wrong_type",
        "entity",
        "dynamic_payload",
        "targets",
    ] {
        let mut sender = paired(input, !matches!(kind, "entity" | "dynamic_payload"));
        sender["nodes"][0]["fields"]["m_outPlug"] = plug(&[(2, "m_inPlug")], &[]);
        let params = sender["nodes"][1]["fields"]["m_params"].clone();
        let action = &mut sender["nodes"][2]["fields"];
        match kind {
            "not_array" => action["m_params"] = json!({}),
            "bad_slot" => action["m_params"] = json!([{"m_value":3}]),
            "wrong_type" => {
                action["m_params"] = params;
                action["m_gameMessage"]["m_gameMessage"] = input["leaf_graph"].clone();
            }
            "entity" => action["m_gameMessage"] = var(slot, true),
            "dynamic_payload" => action["m_params"] = params,
            "targets" => action["m_8B34E9C3"] = var(slot, false),
            _ => unreachable!(),
        }
        let mut root = Root::new(1, 72);
        root.variables.insert(slot, Value::Asset(topic));
        let mut probe = DeliveryProbe::default();
        let snapshot = initialize(
            &store(vec![sender]),
            51,
            Variables::from([(slot, Value::Asset(topic))]),
            vec![root],
            &mut probe,
            MAX_INIT_WORK,
        )
        .unwrap();
        assert!(probe.0.is_empty(), "{kind}");
        assert!(snapshot.frame_actions.is_empty(), "{kind}");
        assert!(
            !snapshot.instances[&1].variables.contains_key(&81),
            "{kind}"
        );
        assert!(
            snapshot
                .diagnostics
                .iter()
                .any(|d| d.issue == Issue::UnsupportedField("client message projection")),
            "{kind}: {:?}",
            snapshot.diagnostics
        );
    }
}
