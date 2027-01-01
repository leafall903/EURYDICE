use super::*;
use crate::{
    game_combat_messages::CombatNotice,
    script_graph::{GraphStore, RoomSpatialNeeds},
    script_player::fixture_body_factory_with_nodes,
};
use serde_json::{Value as Json, json};

fn contract() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/room-confirmed-elimination-v1.json"
    )))
    .unwrap()
}

fn spawn_listener(room: &mut RoomSimulation, slot: u8, generation: u64) -> BodyId {
    let input = &contract()["input"];
    let parameter = |key: &str, variable: u32| {
        json!({
            "m_B5051BCE":input[key],
            "m_out_Var":{"$":"STUConfigVarDynamic","m_60DB8F99":1,"m_identifier":variable}
        })
    };
    let entry = json!({
        "pos":0, "uid":0, "rid":0, "remote":-1, "state":null,
        "class":"STUStatescriptEntryGameMessage",
        "client_only":false, "server_only":false,
        "fields":{
            "m_gameMessage":{"m_gameMessage":input["topic"]},
            "m_params":[parameter("target_parameter",701),parameter("final_blow_parameter",702)]
        }
    });
    let (factory, mut spawn) = fixture_body_factory_with_nodes(vec![entry]);
    spawn.slot = slot;
    spawn.controller += u32::from(slot) * 0x100;
    spawn.entity += u32::from(slot) * 0x100 + u32::try_from(generation - 1).unwrap();
    let id = BodyId {
        entity: spawn.entity,
        generation,
    };
    let mover = Mover::new(
        MoverSettings::default(),
        Arc::new(ContactWorld::new(Vec::new()).unwrap()),
        spawn.pose.position,
        0,
        0x08,
    )
    .unwrap();
    room.spawn_player_body(PlayerBodyState::new(
        id,
        spawn.controller,
        spawn.slot,
        0,
        SOLDIER,
        mover,
        Some(Box::new(factory.start(spawn).unwrap())),
        spawn.frame,
        None,
    ))
    .unwrap();
    id
}

fn room_with_targets() -> (RoomSimulation, [u32; 2]) {
    let bots = fixture_bots();
    let targets = [bots[0].entity, bots[1].entity];
    let mut room = RoomSimulation::new(bots).unwrap();
    let graphs = GraphStore::from_json(
        br#"{"version":1,"bodies":{},"entities":{},"graphs":[],"missing":[]}"#,
    )
    .unwrap();
    room.load_bot_target_tags(&graphs);
    room.enable_spatial_queries(
        false,
        Arc::new(fixture_ground()),
        RoomSpatialNeeds::EntityFacts,
    );
    room.enable_authored_elimination_feedback();
    (room, targets)
}

fn check_listener(room: &RoomSimulation, body: BodyId, victim: Option<u32>) {
    let projection = room.player_body(body).unwrap().projection().unwrap();
    let vars = &projection.snapshot.variables;
    assert_eq!(vars.get(&701), victim.map(Value::Entity).as_ref());
    let final_blow = contract()["expected"]["final_blow"].as_bool().unwrap();
    assert_eq!(
        vars.get(&702),
        victim.map(|_| Value::Bool(final_blow)).as_ref()
    );
}

fn hit(room: &mut RoomSimulation, body: BodyId, target: u32, amount: f64) -> bool {
    room.apply_bot_impact(
        body.entity,
        FIXTURE_CONTEXT.tick,
        FIXTURE_CONTEXT,
        &fixture_impact(target, amount),
    )
    .unwrap()
    .is_some()
}

#[test]
fn settled_final_blows_reach_only_the_killer_body_and_keep_assist_cues() {
    let (mut room, [first, second]) = room_with_targets();
    let killer = spawn_listener(&mut room, 0, 1);
    let contributor = spawn_listener(&mut room, 1, 1);
    let support = spawn_listener(&mut room, 2, 1);
    room.activate_combat();
    room.prepare_spatial_frame(FIXTURE_CONTEXT.tick).unwrap();
    let support_owner = room.player_body(support).unwrap().owner;
    room.services_mut().scoreboard.record_offensive_assist_link(
        support_owner,
        first,
        RoomSimulation::sim_now_secs(FIXTURE_CONTEXT.tick),
    );
    assert!(hit(&mut room, contributor, first, 25.0));
    check_listener(&room, contributor, None);
    assert!(hit(&mut room, killer, first, 100.0));
    check_listener(&room, killer, Some(first));
    check_listener(&room, contributor, None);
    check_listener(&room, support, None);
    let cues = room.take_player_cues();
    for (listener, expected_assist) in [(contributor, false), (support, true)] {
        assert!(cues.iter().any(|cue| cue.listener == listener
            && matches!(cue.notice, CombatNotice::Elimination {victim, assist, ..}
                if victim == first && assist == expected_assist)));
    }

    assert!(hit(&mut room, killer, second, 125.0));
    check_listener(&room, killer, Some(second));
    assert!(!hit(&mut room, killer, first, 125.0));
    check_listener(&room, killer, Some(second));
}

#[test]
fn retired_source_and_self_damage_cannot_credit_a_replacement_body() {
    let (mut room, [first, _]) = room_with_targets();
    let retired = spawn_listener(&mut room, 0, 1);
    let replacement = spawn_listener(&mut room, 0, 2);
    room.activate_combat();
    room.prepare_spatial_frame(FIXTURE_CONTEXT.tick).unwrap();
    assert!(room.player_body(retired).is_none());
    assert!(hit(&mut room, retired, first, 125.0));
    assert!(room.authored_elimination_target(first).is_some());
    check_listener(&room, replacement, None);
    assert!(
        room.settle_health(
            replacement.entity,
            HealthEffect::Damage(400.0),
            Death {
                killer: replacement.entity,
                frame: FIXTURE_CONTEXT.tick,
                time: FIXTURE_CONTEXT.now.as_secs_f64(),
            },
            FIXTURE_CONTEXT.now,
        )
        .unwrap()
    );
    assert!(!room.player_body(replacement).unwrap().alive());
    check_listener(&room, replacement, None);
}
