use super::*;
use crate::{
    commands::Command,
    game_combat::{RoomSpatialNeeds, tests::fixture_ground},
    script_runtime::FRAME_MS,
};

fn timed_retirement(seconds: &Json) -> Arc<GraphStore> {
    let data = json!({"version":1,"bodies":{},"missing":[],"graphs":[{
        "index":1,"items":3,"entries":[0],"states":[1],"remote":[],"sync_vars":[],
        "containers":{},"unknown_nodes":[],"fields":{},
        "header":{"m_nodesBitCount":2,"m_statesBitCount":2,"m_remoteSyncNodesBitCount":2,"m_syncVarsBitCount":2},
        "nodes":[
            {"pos":0,"rid":0,"uid":0,"remote":-1,"state":null,"server_only":false,"client_only":false,
             "class":"STUStatescriptEntry","fields":{"m_outPlug":{"$":"Plug","links":[[1,"m_beginPlug"]]}}},
            {"pos":1,"rid":1,"uid":1,"remote":-1,"state":0,"server_only":false,"client_only":false,
             "class":"STUStatescriptStateWait","fields":{"m_2BBEEAB8":1,
                 "m_timeout":{"$":"STUConfigVarFloat","m_value":seconds},
                 "m_onFinishedPlug":{"$":"Plug","links":[[2,"m_inPlug"]]}}},
            {"pos":2,"rid":2,"uid":2,"remote":-1,"state":null,"server_only":false,"client_only":false,
             "class":"STU_523EE38D","fields":{"m_ADEB6E05":1,"m_entity":{"$":"STU_B5A0CAF0"}}}
        ]
    }]});
    Arc::new(GraphStore::from_json(&serde_json::to_vec(&data).unwrap()).unwrap())
}

#[test]
fn retained_body_keeps_its_live_timer_until_the_room_reaches_the_authored_exit() {
    let case: Json = serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/pet-transfer-clock-v1.json"
    ))
    .unwrap();
    let start = case["room_frame"].as_u64().unwrap() as u32;
    let due = start + case["timeout_frames"].as_u64().unwrap() as u32;
    let leads: Vec<u32> = serde_json::from_value(case["command_leads"].clone()).unwrap();
    for lead in leads {
        let mut room = RoomSimulation::new(Vec::new()).unwrap();
        let graphs = timed_retirement(&case["timeout_seconds"]);
        room.set_script_graphs(Arc::clone(&graphs), 1);
        room.enable_spatial_queries(false, Arc::new(fixture_ground()), RoomSpatialNeeds::Queries);
        let owner = 0xa000_0101;
        let mut world = EmptyWorld;
        let mut component = Component::start(
            graphs,
            owner,
            Variables::new(),
            vec![Root::new(1, 1)],
            start,
            &mut world,
            MAX_INIT_WORK,
        )
        .unwrap();
        let command = Command {
            frame: start + lead,
            ..Command::default()
        };
        component.advance_command(command, &mut world).unwrap();
        let handed_off = component.now_ms();
        room.retain_unpossessed_entity_pet(
            owner,
            1,
            0,
            0x0400_0000_0000_0001,
            [0.0; 3],
            [0.0; 3],
            0,
            component,
            start,
        );
        let created = room.take_created();
        assert_eq!(created.len(), 1);
        let wire = created[0].entity;
        assert_ne!(wire, owner);
        for tick in start + 1..=due + 1 {
            room.prepare_spatial_frame(tick).unwrap();
            room.advance_deployables(tick);
            if tick <= due {
                let entity = room.actors_index().pet_entities[&wire];
                let pet = room.world.get::<RoomPet>(entity).unwrap();
                let script = pet.component.as_ref().expect("retained VM");
                let snapshot = script.snapshot().unwrap();
                assert_eq!(snapshot.entity, wire);
                assert!(
                    snapshot.diagnostics.is_empty(),
                    "{:?}",
                    snapshot.diagnostics
                );
                assert_eq!(
                    script.now_ms(),
                    handed_off.max((u64::from(tick) + 1) * FRAME_MS - 1)
                );
                assert_eq!(pet.retirement_requested, tick == due);
            }
            room.settle_authored_requests(tick, Duration::from_millis(u64::from(tick) * FRAME_MS))
                .unwrap();
            assert_eq!(room.active_room_pets(), usize::from(tick < due));
            let retired = room.take_retired_enemies();
            if tick == due {
                assert_eq!(retired, [wire]);
            } else {
                assert!(retired.is_empty(), "lead {lead} tick {tick}");
            }
        }
    }
}
