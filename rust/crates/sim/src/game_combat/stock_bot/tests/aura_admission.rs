use super::*;
use crate::{
    game_clock::FIRST_TICK,
    game_combat::{
        BotState,
        deployables::next_pet_wire_id,
        script_requests::MAX_BODY_SCRIPT_REQUESTS,
        status_scripts::StatusScriptOp,
        tests::{fixture_bots, fixture_ground},
    },
    room_script_world::components::ScriptOwnerInputComponent,
    script_graph::RoomSpatialNeeds,
    script_init::{Site, WorldCombat},
    status_catalog::StatusScriptsCatalog,
};
use std::time::Duration;

const CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../fixtures/behavior/aura-room-admission-v1.json"
);

fn fixture() -> Json {
    serde_json::from_slice(&std::fs::read(CONTRACT).unwrap()).unwrap()
}

fn room(input: &Json) -> (RoomSimulation, Site, u32) {
    let header = json!({"m_nodesBitCount":2,"m_statesBitCount":2,
        "m_remoteSyncNodesBitCount":2,"m_syncVarsBitCount":2});
    let status = |graph: u32| {
        json!({
            "index":graph,"items":1,"header":header,"fields":{},"containers":{},"unknown_nodes":[],
            "entries":[0],"states":[],"remote":[],"sync_vars":[],"nodes":[
                {"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"client_only":false,
                    "server_only":false,"class":"STUStatescriptEntryGameMessage","fields":{
                        "m_gameMessage":{"$":"STUConfigVarGameMessage","m_gameMessage":"0x024000000000000F"},
                        "m_B60ABDA4":{"$":"STUConfigVarDynamic","m_identifier":input["targets_slot"],"m_60DB8F99":false}}}
            ]
        })
    };
    let emitter = |graph: u32, reject: bool| {
        let mut row = status(graph);
        let sender = row["nodes"][0]["fields"]["m_B60ABDA4"].clone();
        row["nodes"][0]["fields"]["m_outPlug"] = json!({
            "$":"STUStatescriptOutputPlug","links":[[1,"m_beginPlug"]]
        });
        row["nodes"].as_array_mut().unwrap().push(json!({
            "pos":1,"uid":1,"rid":1,"remote":-1,"state":0,"client_only":false,
            "server_only":false,"class":"STU_431F3FCC","fields":{
                "m_2BBEEAB8":1,"m_targets":sender,
                "m_A76A8CF6":{"$":"STU_0E766B33","m_A76A8CF6":input["initial"]}}
        }));
        row["states"] = json!([1]);
        if reject {
            // This action runs only after the state has submitted the aura.
            row["nodes"][1]["fields"]["m_onBeginPlug"] = json!({
                "$":"STUStatescriptOutputPlug","links":[[2,"m_inPlug"]]
            });
            row["nodes"].as_array_mut().unwrap().push(json!({
                "pos":2,"uid":2,"rid":2,"remote":-1,"state":null,"client_only":false,
                "server_only":false,"class":"STU_3E5D9838","fields":{
                    "m_ADEB6E05":true,"m_31714AFC":{"$":"STU_B5A0CAF0"},
                    "m_targetTags":{"$":"STU_357DABBB","m_7D7C86A1":null}}
            }));
        }
        row["items"] = json!(row["nodes"].as_array().unwrap().len());
        row
    };
    let pet_definition = input["pet_definition"].as_str().unwrap();
    let bundle = json!({
        "version":1,"bodies":{},"missing":[],
        "entities":{
            "0x02":{"name":"Actor","graphs":[{"graph":71,"m_75408640":0}],"weapons":[]},
            (pet_definition):{"name":"Emitter","graphs":[{"graph":72,"m_75408640":0}],"weapons":[]}
        },
        "graphs":[
            {"index":71,"items":2,"header":header,"fields":{},"containers":{},"unknown_nodes":[],
                "entries":[0],"states":[1],"remote":[],"sync_vars":[],"nodes":[
                    {"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"client_only":false,
                        "server_only":false,"class":"STUStatescriptEntry","fields":{
                            "m_outPlug":{"$":"STUStatescriptOutputPlug","links":[[1,"m_beginPlug"]]}}},
                    {"pos":1,"uid":1,"rid":1,"remote":-1,"state":0,"client_only":false,
                        "server_only":false,"class":"STU_431F3FCC","fields":{
                            "m_2BBEEAB8":1,"m_targets":{"$":"STU_B5A0CAF0"},
                            "m_A76A8CF6":{"$":"STU_0E766B33","m_A76A8CF6":input["initial"]}}}
                ]}, status(72),status(73),emitter(74,true),emitter(75,false)]
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    let bots = fixture_bots();
    let (source, recipient) = (bots[0].entity, bots[1].entity);
    let site = Site {
        entity: source,
        instance: 1,
        graph: 71,
        node: Some(1),
    };
    let mut room = RoomSimulation::new(bots).unwrap();
    room.set_status_scripts(StatusScriptsCatalog::load(CONTRACT).unwrap());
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
    (room, site, recipient)
}

fn script(room: &mut RoomSimulation, wire: u32) -> &mut StockBotScript {
    room.state_mut(wire)
        .unwrap()
        .unwrap()
        .stock_script
        .as_mut()
        .unwrap()
}

fn pending(room: &mut RoomSimulation, wire: u32) -> usize {
    let script = script(room, wire);
    script
        .ecs
        .get::<ScriptRequestsOutboxComponent>(script.subject)
        .unwrap()
        .script_requests
        .len()
}

fn update(room: &mut RoomSimulation, site: Site, targets: &[u32], effect: u64) -> bool {
    let script = script(room, site.entity);
    let mut host = RoomScriptWorld::new(&mut script.ecs, script.subject);
    host.set_target_aura(site, targets, effect, None, &Variables::new(), 0)
}

#[test]
fn rejected_pet_status_restores_the_prior_aura_membership_and_pending_work() {
    let fixture = fixture();
    let input = &fixture["input"];
    let (mut room, site, other) = room(input);
    let wire = next_pet_wire_id();
    let definition = orpheus_core::parse_guid(input["pet_definition"].as_str().unwrap()).unwrap();
    room.spawn_room_pet(
        site.entity,
        1,
        wire,
        definition,
        None,
        [0.0; 3],
        0,
        None,
        None,
        FIRST_TICK,
    );
    let body = room.actors_index().pet_entities[&wire];
    room.prepare_spatial_frame(FIRST_TICK).unwrap();
    let attach = |room: &mut RoomSimulation, graph, source| {
        room.run_status_script(
            wire,
            StatusScriptOp::Attach {
                graph,
                source,
                parameters: None,
            },
        )
    };
    let pending = |room: &RoomSimulation| {
        room.world
            .get::<ScriptRequestsOutboxComponent>(body)
            .unwrap()
            .script_requests
            .len()
    };
    let memberships = |room: &RoomSimulation| {
        room.world
            .get::<ScriptTagsAndModsComponent>(body)
            .unwrap()
            .active_auras
            .keys()
            .copied()
            .collect::<Vec<_>>()
    };
    let instance = attach(&mut room, 75, site.entity).unwrap();
    let active = Site {
        entity: wire,
        instance,
        graph: 75,
        node: Some(1),
    };
    assert_eq!(memberships(&room), [active]);
    assert_eq!(pending(&room), 1);
    assert_eq!(attach(&mut room, 74, other), None);
    let error = room.services().runtime_diagnostics.last().unwrap();
    assert!(
        error.contains("target tag action") && error.contains("Some(2)"),
        "{error}"
    );
    assert_eq!(memberships(&room), [active]);
    assert_eq!(
        pending(&room) as u64,
        fixture["expected"]["requests_after_rejection"]
            .as_u64()
            .unwrap()
    );
    room.run_status_script(
        wire,
        StatusScriptOp::Detach {
            graph: 75,
            instance,
        },
    );
    assert!(memberships(&room).is_empty());
    assert_eq!(
        pending(&room) as u64,
        fixture["expected"]["requests_after_detach"]
            .as_u64()
            .unwrap()
    );
}

#[test]
fn startup_aura_is_admitted_once_on_the_first_frame_and_released_on_exit() {
    let fixture = fixture();
    let expected = &fixture["expected"];
    let (mut room, site, _) = room(&fixture["input"]);
    let key = (site.entity, site, site.entity, 72);
    assert_eq!(
        pending(&mut room, site.entity) as u64,
        expected["startup_requests"].as_u64().unwrap()
    );
    for (offset, phase) in [(1, "live_requests"), (2, "repeat_requests")] {
        let tick = FIRST_TICK + offset;
        room.prepare_spatial_frame(tick).unwrap();
        let state = room.state_mut(site.entity).unwrap().unwrap();
        let owner = state.stock_script.as_mut().unwrap();
        owner.advance(tick, &state.bot);
        assert_eq!(
            pending(&mut room, site.entity) as u64,
            expected[phase].as_u64().unwrap()
        );
        room.settle_authored_requests(tick, Duration::ZERO).unwrap();
        assert!(room.find_aura_status_entity(key).is_some());
        let snap = script(&mut room, site.entity).component.snapshot().unwrap();
        assert!(snap.diagnostics.is_empty(), "{:?}", snap.diagnostics);
        assert_eq!(snap.instances.len(), 2);
        let status = snap.instances.values().find(|row| row.graph == 72).unwrap();
        assert_eq!(status.variables[&402], Value::Entity(site.entity));
    }
    let owner = script(&mut room, site.entity);
    let mut host = RoomScriptWorld::new(&mut owner.ecs, owner.subject);
    owner.component.end_state(1, 0, &mut host).unwrap();
    assert_eq!(
        pending(&mut room, site.entity) as u64,
        expected["exit_requests"].as_u64().unwrap()
    );
    room.settle_authored_requests(FIRST_TICK + 2, Duration::ZERO)
        .unwrap();
    assert!(room.find_aura_status_entity(key).is_none());
    assert_eq!(
        script(&mut room, site.entity)
            .component
            .snapshot()
            .unwrap()
            .instances
            .len(),
        1
    );
}

#[test]
fn owner_and_ordinary_aura_switches_are_atomic_and_retry_after_capacity_returns() {
    let fixture = fixture();
    let input = &fixture["input"];
    let first = orpheus_core::parse_guid(input["initial"].as_str().unwrap()).unwrap();
    let second = orpheus_core::parse_guid(input["replacement"].as_str().unwrap()).unwrap();
    for owner_input in [false, true] {
        let (mut room, site, target) = room(input);
        let key = |graph| (site.entity, site, target, graph);
        room.prepare_spatial_frame(FIRST_TICK).unwrap();
        if owner_input {
            let script = script(&mut room, site.entity);
            script
                .ecs
                .entity_mut(script.subject)
                .insert(ScriptOwnerInputComponent::default());
        }
        assert!(update(&mut room, site, &[target, target], first));
        assert_eq!(pending(&mut room, site.entity), 1);
        room.settle_authored_requests(FIRST_TICK, Duration::ZERO)
            .unwrap();
        assert!(room.find_aura_status_entity(key(72)).is_some());
        let frame = room.spatial_frame().unwrap();
        {
            let script = script(&mut room, site.entity);
            let mut outbox = script
                .ecs
                .get_mut::<ScriptRequestsOutboxComponent>(script.subject)
                .unwrap();
            for _ in 1..MAX_BODY_SCRIPT_REQUESTS {
                assert!(outbox.script_requests.queue_health(&frame, target, 1.0));
            }
        }
        assert!(!update(&mut room, site, &[target], second));
        assert_eq!(
            script(&mut room, site.entity).take_script_requests().len(),
            MAX_BODY_SCRIPT_REQUESTS - 1
        );
        assert!(update(&mut room, site, &[target], second));
        assert_eq!(
            pending(&mut room, site.entity) as u64,
            fixture["expected"]["switch_requests"].as_u64().unwrap()
        );
        room.settle_authored_requests(FIRST_TICK, Duration::ZERO)
            .unwrap();
        assert!(room.find_aura_status_entity(key(72)).is_none());
        assert!(room.find_aura_status_entity(key(73)).is_some());
        assert!(update(&mut room, site, &[], second));
        room.settle_authored_requests(FIRST_TICK, Duration::ZERO)
            .unwrap();
        assert!(room.find_aura_status_entity(key(73)).is_none());
    }
}

#[test]
fn reused_target_wire_gets_a_new_attachment_without_inheriting_the_old_withdrawal() {
    let fixture = fixture();
    let input = &fixture["input"];
    let effect = orpheus_core::parse_guid(input["initial"].as_str().unwrap()).unwrap();
    let (mut fresh, _, _) = room(input);
    let (mut room, site, target) = room(input);
    let key = (site.entity, site, target, 72);
    room.prepare_spatial_frame(FIRST_TICK).unwrap();
    assert!(update(&mut room, site, &[target], effect));
    room.settle_authored_requests(FIRST_TICK, Duration::ZERO)
        .unwrap();
    let old_link = room.find_aura_status_entity(key).unwrap();
    let previous = room.sample_health_body(target).unwrap();
    let replacement = fresh.sample_health_body(target).unwrap();
    let state = fresh
        .world
        .entity_mut(replacement.entity)
        .take::<BotState>()
        .unwrap();
    assert!(room.world.despawn(previous.entity));
    let current = room.world.spawn(state).id();
    assert_eq!(
        room.actors_index_mut().by_wire.insert(target, current),
        Some(previous.entity)
    );
    let sample = room.capture_spatial_frame(FIRST_TICK).unwrap().unwrap();
    script(&mut room, site.entity).set_spatial_frame(sample);
    assert!(update(&mut room, site, &[target], effect));
    let mut changes = script(&mut room, site.entity).take_script_requests();
    assert_eq!(changes.len(), 2);
    let source = room.sample_health_body(site.entity).unwrap();
    // Deliberately settle the new attachment before the stale withdrawal.
    while let Some(request) = changes.pop() {
        room.settle_script_request(request, source, FIRST_TICK, Duration::ZERO)
            .unwrap();
    }
    assert_ne!(room.find_aura_status_entity(key).unwrap(), old_link);
    let snap = script(&mut room, target).component.snapshot().unwrap();
    assert_eq!(snap.instances.len(), 2);
    assert!(snap.instances.values().any(|row| row.graph == 72));
}
