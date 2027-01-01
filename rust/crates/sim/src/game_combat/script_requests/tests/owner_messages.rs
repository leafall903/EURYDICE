use super::*;
use crate::{
    room_script_world::{RoomScriptWorld, components::ScriptRequestsOutboxComponent},
    script_graph::GraphStore,
    script_init::{Site, WorldMessaging},
    script_player::spawn_test_ecs,
    script_wire::Variables,
};

#[test]
fn owner_message_admission_distinguishes_retirement_unknown_targets_and_saturation() {
    let contract: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/owner-message-admission-v1.json"
    ))
    .unwrap();
    let input = &contract["input"];
    let wire = |key: &str| input[key].as_u64().unwrap() as u32;
    let owner = wire("owner");
    let message = orpheus_core::parse_guid(input["message"].as_str().unwrap()).unwrap();
    let [a, b]: [u32; 2] = serde_json::from_value(input["live"].clone()).unwrap();
    let mut frame = request_frame(&[
        (owner, true, true),
        (a, true, true),
        (b, true, true),
        (wire("unsupported"), true, false),
    ]);
    Arc::make_mut(&mut frame.retired).insert(wire("retired"));
    let graphs = GraphStore::from_json(
        br#"{"version":1,"bodies":{},"entities":{},"graphs":[],"missing":[]}"#,
    )
    .unwrap();
    let (mut ecs, subject) = spawn_test_ecs(
        Arc::new(graphs),
        0,
        0,
        1,
        owner,
        0,
        [0.0; 3],
        None,
        Some(Arc::new(frame)),
    );
    let site = Site {
        entity: owner,
        instance: 1,
        graph: 0,
        node: None,
    };
    let mut world = RoomScriptWorld::new(&mut ecs, subject);
    let pump = |world: &mut RoomScriptWorld<'_>| {
        world
            .world
            .get_mut::<ScriptRequestsOutboxComponent>(subject)
            .unwrap()
            .script_requests
            .take()
    };
    let params = Variables::default();
    assert!(!world.send_message(site, wire("unknown"), message, &params));
    assert!(!world.send_message(site, wire("unsupported"), message, &params));
    assert!(!world.send_message(site, a, 0, &params));
    assert!(world.send_message(site, wire("retired"), message, &params));
    assert_eq!(
        pump(&mut world).len() as u64,
        contract["expected"]["retired_deliveries"].as_u64().unwrap()
    );
    assert!(world.route_game_message(site, message, &params));
    let targets: Vec<_> = pump(&mut world)
        .into_iter()
        .map(|request| request.wire)
        .collect();
    assert_eq!(
        serde_json::json!(targets),
        contract["expected"]["broadcast_receivers"]
    );
    let free = contract["expected"]["available_slots"].as_u64().unwrap() as usize;
    for _ in 0..MAX_BODY_SCRIPT_REQUESTS - free {
        assert!(world.send_message(site, a, message, &params));
    }
    assert!(!world.route_game_message(site, message, &params));
    assert!(world.send_message(site, b, message, &params));
    assert!(!world.send_message(site, b, message, &params));
    let accepted = pump(&mut world);
    assert_eq!(accepted.len(), MAX_BODY_SCRIPT_REQUESTS);
    assert_eq!(accepted.last().unwrap().wire, b);
    assert!(
        accepted[..accepted.len() - 1]
            .iter()
            .all(|request| request.wire == a)
    );
}
