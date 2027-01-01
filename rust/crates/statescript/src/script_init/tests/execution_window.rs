use super::*;

fn fixture() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/vm-execution-window-v1.json"
    )))
    .unwrap()
}

fn listener(input: &Json) -> Component {
    let graph_id = input["graph"].as_u64().unwrap() as u32;
    let entry = node(
        0,
        "STUStatescriptEntryGameMessage",
        None,
        json!({
            "m_gameMessage":{"m_gameMessage":input["topic"]},
            "m_B60ABDA4":var(input["variable"].as_u64().unwrap() as u32,false),
            "m_outPlug":plug(&[], &[])
        }),
    );
    let graphs = store(vec![graph(graph_id, vec![entry], json!([]), json!([0]))]);
    Component::start(
        Arc::new(graphs),
        input["entity"].as_u64().unwrap() as u32,
        Variables::new(),
        vec![Root::listener(1, graph_id, None)],
        0,
        &mut EmptyWorld,
        MAX_INIT_WORK,
    )
    .unwrap()
}

fn deliver(component: &mut Component, input: &Json) {
    for sender in input["senders"].as_array().unwrap() {
        let topic = crate::script_graph::asset_guid(&input["topic"]).unwrap();
        assert_eq!(
            component.queue_entity_message_from(
                sender.as_u64().unwrap() as u32, topic, Variables::new(),
            ).unwrap(), 1
        );
    }
    component.run_now(&mut EmptyWorld).unwrap();
    assert!(component.snapshot().unwrap().diagnostics.is_empty());
}

#[test]
fn repeated_deliveries_preserve_order_without_changing_the_receiver() {
    let fixture = fixture();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let mut control = listener(input);
    let mut observed = control.clone();
    let limit = expected["sequence"].as_array().unwrap().len();
    assert!(!observed.begin_execution_window(0));
    assert!(!observed.begin_execution_window(usize::MAX));
    assert!(observed.begin_execution_window(limit));
    deliver(&mut observed, input);
    deliver(&mut control, input);
    assert!(!observed.begin_execution_window(1));
    let captured = observed.take_execution_window().unwrap();
    assert!(control.take_execution_window().is_none());
    assert!(observed.take_execution_window().is_none());
    let samples = captured.complete().unwrap();
    let mut sequence = Vec::new();
    let mut senders = Vec::new();
    for sample in samples {
        assert_eq!(json!(sample.entity), input["entity"]);
        assert_eq!((sample.frame, sample.now_ms), (0, 0));
        match sample.event {
            ExecutionEvent::Target { site, client_only } => {
                assert!(!client_only);
                assert_eq!(json!(site.graph), input["graph"]);
                assert_eq!((site.instance, site.node), (1, Some(0)));
                sequence.push("visit");
            }
            ExecutionEvent::Receiver { site, sender } => {
                assert_eq!(site.entity, sample.entity);
                senders.push(sender.unwrap());
                sequence.push("receive");
            }
            ExecutionEvent::Changed { instance, variable } => {
                assert_eq!(instance, Some(1));
                assert_eq!(json!(variable), input["variable"]);
                sequence.push("change");
            }
            ExecutionEvent::Diagnostic(site) => panic!("unexpected diagnostic at {site:?}"),
        }
    }
    assert_eq!(json!(sequence), expected["sequence"]);
    assert_eq!(json!(senders), input["senders"]);
    let a = control.snapshot().unwrap();
    let b = observed.snapshot().unwrap();
    assert_eq!(a.instances[&1].variables, b.instances[&1].variables);
    assert_eq!(a.revision, b.revision);
    let coverage = |s: &Snapshot| s.node_observations().unwrap().sites().collect::<Vec<_>>();
    assert_eq!(coverage(a), coverage(b));
    assert_eq!(json!(coverage(b).len()), expected["distinct"]);
}

#[test]
fn overflowing_one_component_rejects_partial_evidence_and_keeps_other_windows_independent() {
    let fixture = fixture();
    let input = &fixture["input"];
    let mut first = listener(input);
    let limit = fixture["expected"]["sequence"].as_array().unwrap().len();
    assert!(first.begin_execution_window(limit));
    let mut second = first.clone();
    deliver(&mut first, input);
    first.advance_frame(1, &mut EmptyWorld).unwrap();
    deliver(&mut first, input);
    let overflow = first.take_execution_window().unwrap();
    assert!(overflow.complete().is_none());
    assert_eq!(overflow.recorded_prefix().len(), limit);
    assert!(
        !first
            .snapshot()
            .unwrap()
            .node_observations()
            .unwrap()
            .truncated()
    );
    assert!(
        second
            .take_execution_window()
            .unwrap()
            .complete()
            .unwrap()
            .is_empty()
    );
    assert!(first.begin_execution_window(limit));
    deliver(&mut first, input);
    let next = first.take_execution_window().unwrap();
    let events = next.complete().unwrap();
    assert_eq!(events.len(), limit);
    assert!(events.iter().all(|sample| sample.frame == 1));
}
