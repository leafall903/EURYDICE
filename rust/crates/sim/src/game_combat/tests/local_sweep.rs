use super::*;
use crate::{
    contact_world::ContactWorld,
    game_content::PRACTICE_RANGE_MODE,
    game_heroes::Hero,
    game_pools::HealthPools,
    game_replication::OwnerBodyRuntime,
    mover_settings::{MoverCatalog, MoverSettings},
    script_codecs::CodecTable,
    script_graph::GraphStore,
    script_player::{PlayerBodyFactory, fixture_body_factory},
    script_wire::Value,
};
use serde_json::{Value as Json, json};

pub(super) fn local_sweep_factory(state: &Json, health: &Json) -> PlayerBodyFactory {
    let hero = Hero {
        guid: SOLDIER,
        body: 0x0400_0000_0000_0001,
        name: "Synthetic body".into(),
        en_name: None,
        role: "Damage".into(),
    };
    let header = json!({"m_nodesBitCount":4,"m_statesBitCount":4,
        "m_remoteSyncNodesBitCount":4,"m_syncVarsBitCount":4});
    let bundle = json!({
        "version":1,"missing":[],
        "bodies":{format!("0x{:016X}",hero.body):{
            "hero":format!("0x{:016X}",hero.guid),"name":hero.name,
            "graphs":[{"graph":43,"m_75408640":0}],"manager":42,"weapons":[null,42]
        }},
        "graphs":[
            {"index":42,"items":0,"header":header,"fields":{},"containers":{},"unknown_nodes":[],
                "entries":[],"states":[],"remote":[],"sync_vars":[],"nodes":[]},
            {"index":43,"items":2,"header":header,"fields":{},"containers":{},"unknown_nodes":[],
                "entries":[],"states":[0,1],"remote":[],"sync_vars":[],
                "nodes":[
                    {"pos":0,"uid":0,"rid":0,"remote":-1,"state":0,"client_only":false,
                        "server_only":false,"class":"STUStatescriptStateTrackTargets","fields":state},
                    {"pos":1,"uid":1,"rid":1,"remote":-1,"state":1,"client_only":false,
                        "server_only":false,"class":"STUStatescriptStateModifyHealth","fields":health}
                ]}
        ]
    });
    PlayerBodyFactory::from_body(
        Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap()),
        Arc::new(CodecTable::from_json(r#"{"classes":{}}"#).unwrap()),
        PRACTICE_RANGE_MODE,
        &hero,
        Some(HealthPools {
            health: 200.0,
            armour: 0.0,
            shields: 0.0,
        }),
        false,
    )
    .unwrap()
}

#[test]
fn owner_local_segment_rotates_both_ends_before_on_enter_damage() {
    let contract: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/local-target-segment-v1.json"
    ))
    .unwrap();
    let input = &contract["input"];
    let positions: Vec<Vec3> = serde_json::from_value(input["positions"].clone()).unwrap();
    let (_, mut spawn) = fixture_body_factory();
    spawn.pose.position = serde_json::from_value(input["origin"].clone()).unwrap();
    for (case, yaw) in [
        ("turned", 16384),
        ("reverse", 16384),
        ("forward", 0),
        ("point", 0),
    ] {
        let mut state = input["state"].clone();
        if case == "point" {
            state.as_object_mut().unwrap().remove("m_B3A77CD0");
        } else if case == "reverse" {
            state["m_05BE62DD"] = input["state"]["m_B3A77CD0"].clone();
            state["m_B3A77CD0"] = input["state"]["m_05BE62DD"].clone();
        }
        let output = u32::try_from(state["m_8A2905A0"]["m_identifier"].as_u64().unwrap()).unwrap();
        spawn.pose.yaw = yaw;
        let mut runtime = local_sweep_factory(&state, &input["health"])
            .start(spawn)
            .unwrap();
        let bots = fixture_bots_at(positions.iter().map(|&position| (1, position)));
        let targets: Vec<_> = bots.iter().map(|bot| bot.entity).collect();
        let mut room = RoomSimulation::new(bots).unwrap();
        room.enable_spatial_queries(false, Arc::new(fixture_ground()), RoomSpatialNeeds::Queries);
        room.enable_spatial_actor_rays(Arc::new(MoverCatalog::with_entries([
            (2, MoverSettings::default()),
            (
                crate::mover_settings::SOLDIER_BODY,
                MoverSettings::default(),
            ),
        ])));
        let mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).unwrap()),
            spawn.pose.position,
            yaw,
            0x18,
        )
        .unwrap();
        room.spawn_player_body(PlayerBodyState::new(
            BodyId {
                entity: spawn.entity,
                generation: 1,
            },
            spawn.controller,
            0,
            0,
            SOLDIER,
            mover,
            None,
            spawn.frame,
            None,
        ))
        .unwrap();
        room.prepare_spatial_frame(spawn.frame).unwrap();
        runtime.set_spatial_frame(Arc::clone(
            &room.spatial().spatial_frame.as_ref().unwrap().1,
        ));
        let instance = *runtime
            .snapshot()
            .unwrap()
            .instances
            .iter()
            .find(|(_, state)| state.graph == 43)
            .unwrap()
            .0;
        runtime.begin_state(instance, 0).unwrap();
        let expected_key = if case == "reverse" { "turned" } else { case };
        let expected: Vec<f64> =
            serde_json::from_value(contract["expected"][expected_key].clone()).unwrap();
        assert_eq!(targets.len(), expected.len());
        let Some(Value::Array(selected)) = runtime.snapshot().unwrap().instances[&instance]
            .variables
            .get(&output)
        else {
            panic!("missing tracked targets for {case}");
        };
        assert_eq!(
            selected.len(),
            expected.iter().filter(|&&hp| hp < 100.0).count(),
            "{case}"
        );
        for (&target, &hp) in targets.iter().zip(&expected) {
            assert_eq!(
                selected.contains(&Value::Entity(target)),
                hp < 100.0,
                "{case}"
            );
        }
        runtime.begin_state(instance, 1).unwrap();
        let snapshot = runtime.snapshot().unwrap();
        assert!(
            snapshot.diagnostics.is_empty(),
            "{case}: {:?}",
            snapshot.diagnostics
        );
        let source = room.sample_health_body(spawn.entity).unwrap();
        for request in runtime.take_script_requests() {
            room.settle_script_request(request, source, spawn.frame, Duration::ZERO)
                .unwrap();
        }
        let health = room.body_healths().unwrap();
        let actual: Vec<_> = targets.iter().map(|entity| health[entity]).collect();
        assert_eq!(actual, expected, "{case}");
    }
}
