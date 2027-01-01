use std::sync::Arc;

use serde_json::{Value as Json, json};

use crate::{
    script_graph::asset_guid,
    script_init::{
        Component, Diagnostic, EmptyWorld, InitFault, MAX_INIT_WORK, Root, UnknownsPolicy,
        tests::{graph, node, plug, store, var},
    },
    script_wire::{Value, Variables},
};

fn fixture() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/vm-diagnostic-cause-v1.json"
    )))
    .unwrap()
}

fn forward(pos: u16, next: u16) -> Json {
    let mut relay = node(
        pos,
        "Relay",
        None,
        json!({"m_outPlug":plug(&[(next,"m_inPlug")], &[])}),
    );
    relay["server_only"] = json!(true);
    relay["action_behavior"] = json!("forward");
    relay
}

fn listener(input: &Json, policy: UnknownsPolicy, cycle: bool, budget: usize) -> Component {
    let graph_id = input["graph"].as_u64().unwrap() as u32;
    let outputs = if cycle { vec![1] } else { vec![1, 3, 5, 7] };
    let links = outputs
        .into_iter()
        .map(|pos| (pos, "m_inPlug"))
        .collect::<Vec<_>>();
    let entry = node(
        0,
        "STUStatescriptEntryGameMessage",
        None,
        json!({
            "m_gameMessage":{"m_gameMessage":input["topic"]},
            "m_outPlug":plug(&links, &[])
        }),
    );
    let write = |pos, key| {
        node(
            pos,
            "STUStatescriptActionSetVar",
            None,
            json!({"m_out_Var":var(key, true),"m_value":true}),
        )
    };
    let nodes = if cycle {
        vec![entry, forward(1, 2), forward(2, 2)]
    } else {
        let mut client = node(
            3,
            "UnknownAction",
            None,
            json!({"m_outPlug":plug(&[(4,"m_inPlug")], &[])}),
        );
        client["client_only"] = json!(true);
        vec![
            entry,
            node(
                1,
                "UnknownAction",
                None,
                json!({
                    "m_outPlug":plug(&[(2,"m_inPlug")], &[]),
                    "m_payload":"private", "m_options":[5]
                }),
            ),
            write(2, 11),
            client,
            write(4, 12),
            forward(5, 6),
            write(6, 13),
            node(7, "OtherUnknownAction", None, json!({})),
        ]
    };
    let graphs = store(vec![graph(graph_id, nodes, json!([]), json!([0]))]);
    Component::start_with_unknowns_policy(
        Arc::new(graphs),
        input["entity"].as_u64().unwrap() as u32,
        Variables::new(),
        vec![Root::listener(1, graph_id, None)],
        0,
        &mut EmptyWorld,
        budget,
        policy,
    )
    .unwrap()
}

fn deliver(component: &mut Component, input: &Json) -> Result<(), InitFault> {
    let topic = asset_guid(&input["topic"]).unwrap();
    assert_eq!(component.queue_entity_message(topic, Variables::new())?, 1);
    component.run_now(&mut EmptyWorld)
}

fn outcome(component: &Component) -> Json {
    let snapshot = component.snapshot().unwrap();
    let sites = |reports: &[Diagnostic]| {
        reports
            .iter()
            .map(|d| d.site.node.unwrap())
            .collect::<Vec<_>>()
    };
    let writes = [11, 12, 13].map(|key| match snapshot.variables.get(&key) {
        Some(Value::Bool(true)) => true,
        None => false,
        other => panic!("unexpected write {other:?}"),
    });
    json!({
        "diagnostics":sites(&snapshot.diagnostics),
        "tolerated":sites(&snapshot.tolerated_unknowns),
        "writes":writes
    })
}

#[test]
fn unknown_action_and_declared_forward_have_distinct_outputs() {
    let contract = fixture();
    let input = &contract["input"];
    for (policy, name) in [
        (UnknownsPolicy::Refuse, "refuse"),
        (UnknownsPolicy::Tolerate, "tolerate"),
    ] {
        let mut vm = listener(input, policy, false, MAX_INIT_WORK);
        deliver(&mut vm, input).unwrap();
        let actual = outcome(&vm);
        let expected = &contract["expected"][name];
        let mut mutation = expected.clone();
        mutation["writes"][0] = json!(policy.is_refuse());
        assert_ne!(actual, mutation, "the policy controls this continuation");
        assert_eq!(actual["writes"][1], json!(false), "client-only branch ran");
        assert_eq!(
            actual["writes"][2],
            json!(true),
            "declared forward was lost"
        );
        assert_eq!(&actual, expected);
    }
}

#[cfg(feature = "node-observations")]
#[test]
fn dispatch_causes_follow_actual_delivery_without_changing_execution() {
    let contract = fixture();
    let input = &contract["input"];
    let expected = &contract["expected"];
    for policy in [UnknownsPolicy::Refuse, UnknownsPolicy::Tolerate] {
        let mut vm = listener(input, policy, false, MAX_INIT_WORK);
        let mut control = vm.clone();
        assert!(vm.begin_execution_window(32));
        deliver(&mut vm, input).unwrap();
        deliver(&mut control, input).unwrap();
        assert_eq!(outcome(&vm), outcome(&control));
        assert_eq!(
            vm.snapshot().unwrap().revision,
            control.snapshot().unwrap().revision
        );
        let window = vm.take_execution_window().unwrap();
        assert!(window.complete().is_some());
        let (site, handling) = window.first_unsupported_action().unwrap();
        assert_eq!(handling, policy);
        assert_eq!(json!(site.node), expected["unsupported"]);
        assert_eq!(
            window.first_diagnostic(),
            policy.is_refuse().then_some(site)
        );
        let descriptor = vm.describe_observed_node(site).unwrap();
        assert_eq!(descriptor.class, expected["class"]);
        assert_eq!(json!(descriptor.fields), expected["field_kinds"]);
        assert!(!descriptor.client_only && !descriptor.server_only);
        let skip = window.first_client_skip().unwrap();
        assert_eq!(json!(skip.node), expected["client_skip"]);
        assert!(vm.describe_observed_node(skip).unwrap().client_only);
        let relay = window.first_declared_forward().unwrap();
        assert_eq!(json!(relay.node), expected["forward"]);
        assert!(vm.describe_observed_node(relay).unwrap().server_only);
        assert!(window.first_dispatch_limit().is_none());

        // Dedupe in the snapshot and overflow in the ordered sample buffer
        // must not erase the first cause in the next window.
        assert!(vm.begin_execution_window(1));
        deliver(&mut vm, input).unwrap();
        let overflow = vm.take_execution_window().unwrap();
        assert!(overflow.complete().is_none());
        assert_eq!(overflow.recorded_prefix().len(), 1);
        assert_eq!(overflow.first_unsupported_action(), Some((site, policy)));
        assert_eq!(overflow.first_diagnostic(), window.first_diagnostic());
    }
}

#[cfg(feature = "node-observations")]
#[test]
fn dispatch_limit_keeps_innermost_site_and_typed_fault() {
    let contract = fixture();
    let input = &contract["input"];
    let expected = &contract["expected"];
    let work = input["work"].as_u64().unwrap() as usize;
    for budget in [work, MAX_INIT_WORK] {
        let mut vm = listener(input, UnknownsPolicy::Refuse, true, budget);
        let mut control = vm.clone();
        assert!(vm.begin_execution_window(8));
        let fault = deliver(&mut vm, input).unwrap_err();
        assert_eq!(deliver(&mut control, input).unwrap_err(), fault);
        let window = vm.take_execution_window().unwrap();
        assert!(window.complete().is_none());
        assert!(window.first_diagnostic().is_none());
        assert!(window.first_unsupported_action().is_none());
        let (site, operation) = window.first_dispatch_limit().unwrap();
        assert_eq!(json!(site.node), expected["limit_site"]);
        // The graph loader canonicalizes the authored forward before dispatch.
        let node = vm.describe_observed_node(site).unwrap();
        assert_eq!(node.class, expected["limit_class"]);
        assert!(node.server_only);
        assert_ne!(Some(site), window.first_declared_forward());
        if budget == work {
            assert_eq!(
                fault,
                InitFault::WorkBudget {
                    limit: work,
                    operation
                }
            );
            assert_eq!(operation, expected["limit_operation"]);
        } else {
            assert_eq!(fault, InitFault::PlugDepth);
            assert_eq!(operation, "plug depth");
        }
    }
}
