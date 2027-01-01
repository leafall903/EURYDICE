use super::*;
use crate::{
    game_clock::FIRST_TICK,
    game_combat::{
        BotState,
        deployables::next_pet_wire_id,
        status_scripts::StatusScriptOp,
        tests::{fixture_bots, fixture_ground},
    },
    script_graph::RoomSpatialNeeds,
};

fn contract() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/script-status-message-relay-v1.json"
    )))
    .unwrap()
}

fn room(input: &Json) -> (RoomSimulation, u32, u32) {
    let header = json!({"m_nodesBitCount":2,"m_statesBitCount":2,
        "m_remoteSyncNodesBitCount":2,"m_syncVarsBitCount":2});
    let message = json!({"$":"STUConfigVarGameMessage","m_gameMessage":input["return_topic"]});
    let sender = json!({"$":"STUConfigVarDynamic","m_identifier":402,"m_60DB8F99":false});
    let bundle = json!({
        "version":1,"bodies":{},"missing":[],
        "entities":{"0x02":{"name":"Actor","graphs":[{"graph":71,"m_75408640":0}],"weapons":[]}},
        "graphs":[
            {"index":71,"items":1,"header":header,"fields":{},"containers":{},"unknown_nodes":[],
                "entries":[0],"states":[],"remote":[],"sync_vars":[],"nodes":[
                    {"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"client_only":false,
                        "server_only":true,"class":"STUStatescriptEntryGameMessage",
                        "fields":{"m_gameMessage":message,"m_B60ABDA4":sender}}
                ]},
            {"index":72,"items":2,"header":header,"fields":{},"containers":{},"unknown_nodes":[],
                "entries":[0],"states":[],"remote":[],"sync_vars":[],"nodes":[
                    {"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"client_only":false,
                        "server_only":false,"class":"STUStatescriptEntryGameMessage","fields":{
                            "m_gameMessage":{"$":"STUConfigVarGameMessage","m_gameMessage":"0x024000000000000F"},
                            "m_B60ABDA4":sender,
                            "m_outPlug":{"$":"STUStatescriptOutputPlug","links":[[1,"m_inPlug"]]}}},
                    {"pos":1,"uid":1,"rid":1,"remote":-1,"state":null,"client_only":false,
                        "server_only":false,"class":"STUStatescriptActionSendGameMessage","fields":{
                            "m_ADEB6E05":1,"m_gameMessage":message,"m_targets":sender}}
                ]}
        ]
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    let bots = fixture_bots();
    let (source, recipient) = (bots[0].entity, bots[1].entity);
    let mut room = RoomSimulation::new(bots).unwrap();
    room.enable_stock_bot_scripts(
        Arc::new(graphs),
        Arc::new(CodecTable::from_json(r#"{"classes":{}}"#).unwrap()),
        0,
    );
    room.enable_spatial_queries(
        false,
        Arc::new(fixture_ground()),
        RoomSpatialNeeds::EntityFacts,
    );
    (room, source, recipient)
}

fn attach(room: &mut RoomSimulation, recipient: u32, source: u32) -> Option<u16> {
    room.run_status_script(
        recipient,
        StatusScriptOp::Attach {
            graph: 72,
            source,
            parameters: None,
        },
    )
}

#[test]
fn status_returns_one_message_to_the_applying_body_on_its_next_frame_only() {
    let fixture = contract();
    let expected = &fixture["expected"];
    let delay = u32::try_from(expected["delivery_delay_frames"].as_u64().unwrap()).unwrap();
    for replace in [false, true] {
        let (mut room, source, recipient) = room(&fixture["input"]);
        room.prepare_spatial_frame(FIRST_TICK).unwrap();
        let instance = attach(&mut room, recipient, source).unwrap();
        let relay = room
            .state_mut(recipient)
            .unwrap()
            .unwrap()
            .stock_script
            .as_mut()
            .unwrap();
        let snapshot = relay.component.snapshot().unwrap();
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
        assert_eq!(
            snapshot.instances[&instance].variables[&402],
            Value::Entity(source)
        );
        assert!(!snapshot.instances[&1].variables.contains_key(&402));
        let mut requests = relay.take_script_requests();
        assert_eq!(
            requests.len() as u64,
            expected["live_requests"].as_u64().unwrap()
        );
        if replace {
            // Same wire and graph, different body generation at settlement.
            let previous = room.sample_health_body(source).unwrap();
            let body = room
                .world
                .entity_mut(previous.entity)
                .take::<BotState>()
                .unwrap();
            assert!(room.world.despawn(previous.entity));
            let replacement = room.world.spawn(body).id();
            assert_ne!(replacement, previous.entity);
            assert_eq!(
                room.actors_index_mut().by_wire.insert(source, replacement),
                Some(previous.entity)
            );
        }
        let body = room.sample_health_body(recipient).unwrap();
        room.settle_script_request(
            requests.pop().unwrap(),
            body,
            FIRST_TICK,
            std::time::Duration::ZERO,
        )
        .unwrap();
        let state = room.state_mut(source).unwrap().unwrap();
        let script = state.stock_script.as_mut().unwrap();
        assert!(
            !script.component.snapshot().unwrap().instances[&1]
                .variables
                .contains_key(&402)
        );
        script.advance(FIRST_TICK + delay, &state.bot);
        let snapshot = script.component.snapshot().unwrap();
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
        assert_eq!(
            snapshot.instances[&1].variables.get(&402).cloned(),
            (!replace).then_some(Value::Entity(recipient))
        );
        assert!(script.take_script_requests().is_empty());
    }
}

#[test]
fn retired_senders_drop_the_reply_but_unknown_senders_reject_the_status() {
    let fixture = contract();
    let input = &fixture["input"];
    let (mut room, source, recipient) = room(input);
    let retired = next_pet_wire_id();
    let definition =
        orpheus_core::parse_guid(input["retired_definition"].as_str().unwrap()).unwrap();
    room.spawn_room_pet(
        source, 1, retired, definition, None, [0.0; 3], 0, None, None, FIRST_TICK,
    );
    assert!(room.pet(retired).is_some());
    room.despawn_room_pet(retired);
    room.prepare_spatial_frame(FIRST_TICK).unwrap();
    assert!(room.spatial_frame().unwrap().is_retired(retired));
    let unknown = u32::try_from(input["unknown_wire"].as_u64().unwrap()).unwrap();
    for (sender, accepted, count) in [
        (retired, true, "retired_requests"),
        (unknown, false, "unknown_requests"),
    ] {
        let result = attach(&mut room, recipient, sender);
        assert_eq!(result.is_some(), accepted);
        let script = room
            .state_mut(recipient)
            .unwrap()
            .unwrap()
            .stock_script
            .as_mut()
            .unwrap();
        let snapshot = script.component.snapshot().unwrap();
        assert_eq!(snapshot.instances.len(), 2);
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
        assert_eq!(
            script.take_script_requests().len() as u64,
            fixture["expected"][count].as_u64().unwrap()
        );
    }
}

#[test]
fn aura_reply_uses_the_recipient_generation_during_immediate_settlement() {
    const PATH: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/aura-recipient-reply-v1.json"
    );
    let fixture: Json = serde_json::from_slice(&std::fs::read(PATH).unwrap()).unwrap();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let effect = orpheus_core::parse_guid(input["effect"].as_str().unwrap()).unwrap();
    let delay = u32::try_from(expected["delay_frames"].as_u64().unwrap()).unwrap();
    let catalog = crate::status_catalog::StatusScriptsCatalog::load(PATH).unwrap();
    assert_eq!(catalog.graph_for(effect), Some(72));
    for replace in [false, true] {
        let (mut room, source, recipient) = room(input);
        room.set_status_scripts(Arc::clone(&catalog));
        room.prepare_spatial_frame(FIRST_TICK).unwrap();
        let site = script_init::Site {
            entity: source,
            instance: 1,
            graph: 71,
            node: Some(0),
        };
        let body = room.sample_health_body(source).unwrap();
        let request = if replace {
            let mut replies = room.attach_aura_status_script(source, site, recipient, effect);
            assert_eq!(
                replies.len() as u64,
                expected["live_requests"].as_u64().unwrap()
            );
            let old = room.sample_health_body(recipient).unwrap();
            let state = room
                .world
                .entity_mut(old.entity)
                .take::<BotState>()
                .unwrap();
            assert!(room.world.despawn(old.entity));
            let new = room.world.spawn(state).id();
            assert_eq!(
                room.actors_index_mut().by_wire.insert(recipient, new),
                Some(old.entity)
            );
            replies.pop().unwrap()
        } else {
            let mut pending = RoomScriptRequests::default();
            assert!(pending.queue_attach_aura_status(
                &room.spatial_frame().unwrap(),
                recipient,
                site,
                effect,
                Variables::new()
            ));
            pending.take().pop().unwrap()
        };
        room.settle_script_request(request, body, FIRST_TICK, std::time::Duration::ZERO)
            .unwrap();
        let state = room.state_mut(source).unwrap().unwrap();
        let script = state.stock_script.as_mut().unwrap();
        assert!(
            !script.component.snapshot().unwrap().instances[&1]
                .variables
                .contains_key(&402)
        );
        script.advance(FIRST_TICK + delay, &state.bot);
        let snapshot = script.component.snapshot().unwrap();
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
        assert_eq!(
            snapshot.instances[&1].variables.get(&402).cloned(),
            (!replace).then_some(Value::Entity(recipient))
        );
        assert_eq!(
            script.take_script_requests().len() as u64,
            expected["retired_requests"].as_u64().unwrap()
        );
        if !replace {
            assert!(
                room.attach_aura_status_script(source, site, recipient, effect)
                    .is_empty()
            );
            room.detach_aura_status_script(source, site, recipient, effect);
            let receiver = room
                .state_mut(recipient)
                .unwrap()
                .unwrap()
                .stock_script
                .as_ref()
                .unwrap();
            assert_eq!(receiver.component.snapshot().unwrap().instances.len(), 1);
        }
    }
}
