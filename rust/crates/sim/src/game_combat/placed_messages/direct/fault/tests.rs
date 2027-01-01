use super::super::tests::{TOPIC, actor, bundle, contract, scene, setup_with, site, vars};
use super::*;
use crate::{game_clock::FIRST_TICK, script_init::WorldMessaging, script_wire::Value};
use serde_json::{Value as Json, json};

fn fixture() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/placement-fault-source-v1.json"
    )))
    .unwrap()
}

fn recipient(world: &World, id: &Json) -> Recipient {
    let id = id.as_u64().unwrap() as u32;
    Recipient {
        wire: MAP_ENTITY_BIT | id,
        actor: actor(world, id),
    }
}

fn store(base: &Json, input: &Json, case: &Json, fail: bool) -> Arc<GraphStore> {
    let mut bundle = bundle(base);
    let graph = |index: u32| {
        bundle["graphs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["index"] == index)
            .unwrap()
            .clone()
    };
    let mut receiver = graph(72);
    let mut send = graph(71)["nodes"][1].clone();
    for field in ["pos", "uid", "rid"] {
        send[field] = json!(2);
    }
    let assign = graph(77)["nodes"][1].clone();
    let mut links = Vec::new();
    if case["team"] == true {
        links.push(json!([1, "m_inPlug"]));
    }
    if case["send"] == true {
        links.push(json!([2, "m_inPlug"]));
    }
    // Exceed the VM event budget via authored links, without replacing the
    // room host, changing runtime limits or intercepting its error path.
    if fail {
        links.extend(vec![
            json!([3, "m_beginPlug"]);
            input["state_burst"].as_u64().unwrap() as usize
        ]);
    }
    let output = json!({"$":"STUStatescriptOutputPlug","links":links});
    let wait = |pos: u16, raw: u16, timeout: Json| {
        json!({
            "pos":pos,"uid":pos,"rid":pos,"remote":-1,"state":raw,"client_only":false,
            "server_only":false,"class":"STUStatescriptStateWait",
            "fields":{"m_2BBEEAB8":true,"m_timeout":{"$":"STUConfigVarFloat","m_value":timeout}}
        })
    };
    let mut nodes = vec![
        receiver["nodes"][0].clone(),
        assign,
        send,
        wait(3, 0, json!(60.0)),
    ];
    receiver["states"] = json!([3]);
    match case["trigger"].as_str().unwrap() {
        "message" => nodes[0]["fields"]["m_outPlug"] = output,
        "timer" => {
            nodes[0] = graph(71)["nodes"][0].clone();
            nodes[0]["fields"]["m_outPlug"]["links"] = json!([[4, "m_beginPlug"]]);
            let mut timer = wait(4, 1, input["timer_seconds"].clone());
            timer["fields"]["m_onFinishedPlug"] = output;
            nodes.push(timer);
            receiver["states"] = json!([3, 4]);
        }
        name => panic!("unexpected trigger {name}"),
    }
    receiver["index"] = json!(79);
    receiver["items"] = json!(nodes.len());
    receiver["nodes"] = json!(nodes);
    bundle["graphs"].as_array_mut().unwrap().push(receiver);
    Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap())
}

fn mounted(input: &Json, case: &Json, fail: bool) -> RoomSimulation {
    let base = &mut contract()["input"];
    base["scene"] = json!([input["sender"], input["receiver"], input["peer"]]);
    let rows = &mut base["catalog"]["51"]["direct_script_placements_by_mode"]["0000000000000002"];
    rows[0]["script_bindings"] = rows[2]["script_bindings"].clone();
    rows[1]["script_bindings"][0]["graph"] = json!(79);
    let (mut room, graphs, map, catalog) = setup_with(base, store(base, input, case, fail));
    let mut plans = scene(&map, &catalog).prepare(&room.world, &graphs).unwrap();
    assert_eq!(plans.len(), 3);
    let peer = plans[2].wire;
    plans[1].roots[0].variables.insert(85, Value::Entity(peer));
    room.world
        .insert_resource(RoomPlacementTeams(BTreeMap::from([(
            plans[1].wire,
            input["prior_team"].as_i64().unwrap() as i8,
        )])));
    room.mount_direct_plans(&graphs, map.mode_guid, &Variables::new(), plans)
        .unwrap();
    room.mount_placed_messages(vec![Binding {
        wire: MAP_ENTITY_BIT | input["area"].as_u64().unwrap() as u32,
        position: [1.0, 0.0, 0.0],
        roots: vec![Root::new(1, 72)],
        topics: BTreeSet::from([TOPIC]),
    }])
    .unwrap();
    room.prepare_spatial_frame(FIRST_TICK).unwrap();
    assert!(
        room.world
            .resource::<Receivers>()
            .direct_faults
            .first
            .is_none()
    );
    if case["trigger"] == "message" {
        let sender = recipient(&room.world, &input["sender"]);
        let receiver = recipient(&room.world, &input["receiver"]);
        let mut host = RoomScriptWorld::new(&mut room.world, sender.actor);
        assert!(host.send_message(site(sender.wire), receiver.wire, TOPIC, &Variables::new()));
    }
    room
}

fn component(world: &World, who: Recipient) -> &Component {
    world
        .get::<Attachment>(who.actor)
        .unwrap()
        .0
        .as_ref()
        .unwrap()
}

#[test]
fn direct_failure_keeps_receiver_identity_and_does_not_advance_the_next_actor() {
    let f = fixture();
    let input = &f["input"];
    let prior = input["prior_team"].as_i64().unwrap() as i8;
    let assigned = contract()["input"]["startup_team"].as_i64().unwrap() as i8;
    assert_ne!(prior, assigned);
    for case in f["expected"]["cases"].as_array().unwrap() {
        let mut room = mounted(input, case, true);
        let mut neighbor = mounted(input, case, false);
        let sender = recipient(&room.world, &input["sender"]);
        let receiver = recipient(&room.world, &input["receiver"]);
        let peer = recipient(&room.world, &input["peer"]);
        let count = room.world.entities().len();
        let identities = room.world.resource::<RoomPlacementIdentities>().0.clone();
        let peer_clock = component(&room.world, peer).now_ms();
        assert_eq!(receiver.team(&room.world), Some(prior));
        let err = room.prepare_spatial_frame(FIRST_TICK + 1).unwrap_err();
        assert!(
            matches!(
                err,
                CombatError::PlacementScript(InitFault::EventBudget { instance: 1 })
            ),
            "{err}"
        );
        let receivers = room.world.resource::<Receivers>();
        let report = receivers.direct_faults.first.as_ref().unwrap();
        assert_eq!(report.recipient, receiver);
        assert_eq!(report.phase, Phase::Advance);
        assert_eq!(json!(report.frame), f["expected"]["frame"]);
        assert_eq!(json!(report.recovery()), case["recovery"]);
        let team = if case["team"] == true {
            assigned
        } else {
            prior
        };
        let sent = case["send"] == true;
        assert_eq!(
            report.writes,
            Some(Writes {
                by: receiver,
                team_before: Some(prior),
                team_after: Some(team),
                peer_sends: u64::from(sent),
                mode_sends: 0,
            })
        );
        assert!(receivers.pending.is_empty());
        assert_eq!(receivers.listeners.len(), 1);
        let listener = &receivers.listeners[0];
        assert_eq!(listener.vm.now_ms(), 3 * FRAME_MS - 1);
        assert!(listener.topics.contains(&TOPIC));
        assert!(
            !listener.vm.snapshot().unwrap().instances[&1]
                .variables
                .contains_key(&81)
        );
        assert!(receivers.direct_faults.pending.is_none());
        assert_eq!(
            room.world.resource::<RoomPlacementIdentities>().0,
            identities
        );
        assert_eq!(room.world.entities().len(), count);
        assert_eq!(receiver.team(&room.world), Some(team));
        assert!(component(&room.world, receiver).snapshot().is_none());
        assert_eq!(
            receivers
                .direct
                .as_ref()
                .unwrap()
                .live(&room.world, receiver.wire),
            Some(receiver.actor)
        );
        assert!(component(&room.world, sender).now_ms() > peer_clock);
        assert_eq!(component(&room.world, peer).now_ms(), peer_clock);
        // A follow-up send sees a halted VM. Its lower-level error must not
        // replace the original frame and phase retained for this room.
        let mut host = RoomScriptWorld::new(&mut room.world, sender.actor);
        assert!(!host.send_message(site(sender.wire), receiver.wire, TOPIC, &Variables::new()));
        let mut receivers = room.world.resource_mut::<Receivers>();
        assert_eq!(
            receivers.direct_faults.take_inbound(3),
            Some(InitFault::Halted)
        );
        let original = receivers.direct_faults.first.as_ref().unwrap();
        assert_eq!(original.phase, Phase::Advance);
        assert_eq!(json!(original.frame), f["expected"]["frame"]);
        // Inspect only the downstream VM in the failed test world. A successful
        // enqueue outlives its faulty sender, so dropping B cannot undo it.
        let mut vm = room
            .world
            .get_mut::<Attachment>(peer.actor)
            .unwrap()
            .0
            .take()
            .unwrap();
        vm.advance_frame(3, &mut RoomScriptWorld::new(&mut room.world, peer.actor))
            .unwrap();
        let received = &vm.snapshot().unwrap().instances[&1].variables;
        assert_eq!(
            received.get(&81).cloned(),
            sent.then_some(Value::Entity(receiver.wire))
        );
        for tick in [FIRST_TICK + 1, FIRST_TICK + 2] {
            neighbor.prepare_spatial_frame(tick).unwrap();
        }
        let peer_id = input["peer"].as_u64().unwrap() as u32;
        assert_eq!(
            vars(&neighbor.world, peer_id, 1).get(&81),
            received.get(&81)
        );
        let next = recipient(&neighbor.world, &input["receiver"]);
        assert_eq!(next.team(&neighbor.world), Some(team));
        assert_eq!(component(&neighbor.world, next).now_ms(), 4 * FRAME_MS - 1);
        assert!(
            neighbor
                .world
                .resource::<Receivers>()
                .direct_faults
                .first
                .is_none()
        );
    }
}

fn fill_peer(room: &mut RoomSimulation, sender: Recipient, peer: Recipient, limit: usize) {
    let mut host = RoomScriptWorld::new(&mut room.world, sender.actor);
    for _ in 0..limit {
        assert!(host.send_message(site(sender.wire), peer.wire, TOPIC, &Variables::new()));
    }
}

#[test]
fn pending_delivery_keeps_the_failed_generation_across_wire_reuse() {
    let f = fixture();
    let input = &f["input"];
    let mut room = mounted(input, &f["expected"]["cases"][3], false);
    let sender = recipient(&room.world, &input["sender"]);
    let peer = recipient(&room.world, &input["peer"]);
    let limit = input["pending_limit"].as_u64().unwrap() as usize;
    fill_peer(&mut room, sender, peer, limit);
    let mut host = RoomScriptWorld::new(&mut room.world, sender.actor);
    assert!(!host.send_message(site(sender.wire), peer.wire, TOPIC, &Variables::new()));
    assert!(room.world.despawn(peer.actor));
    let replacement = room
        .world
        .spawn(RoomPublicationSubject {
            wire: peer.wire,
            position: None,
        })
        .id();
    assert_ne!(replacement, peer.actor);
    let error = room.prepare_spatial_frame(FIRST_TICK + 1).unwrap_err();
    assert!(
        matches!(error, CombatError::PlacementScript(InitFault::PendingEvents {limit:n}) if n==limit),
        "{error}"
    );
    let report = room
        .world
        .resource::<Receivers>()
        .direct_faults
        .first
        .as_ref()
        .unwrap();
    assert_eq!(report.recipient, peer);
    assert_eq!(
        report.phase,
        Phase::Enqueue {
            sender: sender.wire
        }
    );
    assert!(report.writes.is_none());
}

#[test]
fn queue_failure_precedes_a_later_fault_in_the_sending_vm() {
    let f = fixture();
    let input = &f["input"];
    let case = &f["expected"]["cases"][2];
    let mut room = mounted(input, case, true);
    let sender = recipient(&room.world, &input["sender"]);
    let receiver = recipient(&room.world, &input["receiver"]);
    let peer = recipient(&room.world, &input["peer"]);
    let limit = input["pending_limit"].as_u64().unwrap() as usize;
    fill_peer(&mut room, sender, peer, limit);
    let error = room.prepare_spatial_frame(FIRST_TICK + 1).unwrap_err();
    assert!(
        matches!(error, CombatError::PlacementScript(InitFault::PendingEvents {limit:n}) if n==limit),
        "{error}"
    );
    assert!(component(&room.world, receiver).snapshot().is_none());
    let faults = &room.world.resource::<Receivers>().direct_faults;
    assert!(faults.pending.is_none());
    let report = faults.first.as_ref().unwrap();
    assert_eq!(report.recipient, peer);
    assert_eq!(
        report.phase,
        Phase::Enqueue {
            sender: receiver.wire
        }
    );
    let writes = report.writes.as_ref().unwrap();
    assert_eq!(writes.by, receiver);
    assert_eq!(writes.peer_sends, 0);
    assert_ne!(writes.team_before, writes.team_after);
}
