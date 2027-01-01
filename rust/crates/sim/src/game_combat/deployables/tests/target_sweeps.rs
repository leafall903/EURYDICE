use super::*;
use crate::game_combat::{
    status_scripts::StatusScriptOp,
    tests::{fixture_bots_at, fixture_ground},
};
use crate::script_graph::RoomSpatialNeeds;

#[test]
fn owner_to_world_sweep_filters_and_publishes_capsule_intersections() {
    let contract: Json = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/script-owner-target-sweep-v1.json"
    )))
    .unwrap();
    let input = &contract["input"];
    let definition = input["pet_definition"].as_str().unwrap();
    let pet_definition = orpheus_core::parse_guid(definition).unwrap();
    let positions: Vec<Vec3> = serde_json::from_value(input["positions"].clone()).unwrap();
    let center: Vec3 = serde_json::from_value(input["owner_position"].clone()).unwrap();
    let output = input["output"].as_u64().unwrap() as u32;
    for case in ["segment", "tag", "condition", "mask", "bad_end"] {
        let mut state = input["state"].clone();
        let mut tags = json!([]);
        match case {
            "tag" => tags = json!([input["excluded_tag"]]),
            "condition" => state["m_filter"]["m_condition"] = json!(false),
            "mask" => state["m_filter"]["m_1E14CCA8"] = json!(0x8000_0000u32),
            "bad_end" => state["m_B3A77CD0"] = json!({"$":"STUConfigVarInt","m_value":1}),
            _ => {}
        }
        let header = json!({"m_nodesBitCount":2,"m_statesBitCount":2,
            "m_remoteSyncNodesBitCount":2,"m_syncVarsBitCount":2});
        let bundle = json!({
            "version":1,"bodies":{},"missing":[],
            "entities":{
                "0x02":{"name":"Target","graphs":[],"weapons":[],"target_tags":tags},
                (definition):{"name":"Sweep","components":["STUStatescriptComponent","STUPetComponent"],
                    "graphs":[{"graph":7,"m_75408640":0}],"weapons":[]}
            },
            "graphs":[
                {"index":7,"items":0,"header":header,"fields":{},"containers":{},"unknown_nodes":[],
                    "entries":[],"states":[],"remote":[],"sync_vars":[],"nodes":[]},
                {"index":8,"items":2,"header":header,"fields":{},"containers":{},"unknown_nodes":[],
                    "entries":[0],"states":[1],"remote":[],"sync_vars":[],
                    "nodes":[
                        {"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"client_only":false,
                            "server_only":false,"class":"STUStatescriptEntry","fields":{
                                "m_outPlug":{"$":"STUStatescriptOutputPlug","links":[[1,"m_beginPlug"]]}}},
                        {"pos":1,"uid":1,"rid":1,"remote":-1,"state":0,"client_only":false,
                            "server_only":false,"class":"STUStatescriptStateTrackTargets","fields":state}
                    ]}
            ]
        });
        let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
        let bots = fixture_bots_at(positions.iter().map(|&position| (1, position)));
        let actors: Vec<_> = bots.iter().map(|bot| bot.entity).collect();
        let mut room = RoomSimulation::new(bots).unwrap();
        room.enable_stock_bot_scripts(
            Arc::new(graphs),
            Arc::new(crate::script_codecs::CodecTable::from_json(r#"{"classes":{}}"#).unwrap()),
            0,
        );
        room.enable_spatial_queries(
            false,
            Arc::new(fixture_ground()),
            RoomSpatialNeeds::EntityTags,
        );
        let pet = next_pet_wire_id();
        room.spawn_room_pet(
            actors[0],
            1,
            pet,
            pet_definition,
            None,
            center,
            0,
            None,
            None,
            10,
        );
        assert!(room.pet(pet).is_some(), "{case}: pet creation failed");
        room.prepare_spatial_frame(10).unwrap();
        let instance = room.run_status_script(
            pet,
            StatusScriptOp::Attach {
                graph: 8,
                source: actors[0],
                parameters: None,
            },
        );
        let snapshot = room
            .pet(pet)
            .unwrap()
            .component
            .as_ref()
            .unwrap()
            .snapshot()
            .unwrap();
        if case == "bad_end" {
            assert!(instance.is_none());
            assert_eq!(snapshot.instances.len(), 1);
            continue;
        }
        let expected = if case == "segment" {
            "selected_position_indices"
        } else {
            "excluded_position_indices"
        };
        let indices: Vec<usize> =
            serde_json::from_value(contract["expected"][expected].clone()).unwrap();
        let selected = indices
            .into_iter()
            .map(|i| Value::Entity(actors[i]))
            .collect();
        let status = &snapshot.instances[&instance.unwrap()];
        assert_eq!(
            status.variables.get(&output),
            Some(&Value::Array(selected)),
            "{case}"
        );
        assert!(
            snapshot.diagnostics.is_empty(),
            "{case}: {:?}",
            snapshot.diagnostics
        );
    }
}
