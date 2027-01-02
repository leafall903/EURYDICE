use super::*;
use crate::{
    collision_index::TriangleIndex,
    contact_world::ContactWorld,
    game_replication::OwnerBodyRuntime,
    mover::VelocityChange,
    mover_modifiers::{KNOCKBACK_SCALE, Modifier, ModifierKey, Operation as ModifierOperation},
    mover_settings::{MoverCatalog, MoverSettings},
    script_init::Knockback,
    script_player::fixture_body_factory,
    script_wire::Value,
};
use serde_json::{Value as Json, json};

#[derive(serde::Deserialize)]
struct Contract {
    input: Input,
    expected: Expected,
}

#[derive(serde::Deserialize)]
struct Input {
    impulse: Vec3,
    radial: Json,
    target: Vec3,
    set_velocity: Vec3,
}

#[derive(serde::Deserialize)]
struct Expected {
    hit_health: f64,
    profiles: Vec<Profile>,
}

#[derive(serde::Deserialize)]
struct Profile {
    scale: f64,
    effective: Vec3,
}

fn contract() -> Contract {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/impulse-resistance-v1.json"
    ))
    .unwrap()
}

fn modifiers(scale: f64) -> BTreeMap<ModifierKey, Modifier> {
    BTreeMap::from([(
        ModifierKey {
            instance: 1,
            state: 1,
            slot: 0,
        },
        Modifier {
            index: KNOCKBACK_SCALE,
            operation: ModifierOperation::Set,
            value: scale,
            priority: 1.0,
        },
    )])
}

fn floor(_: f64, _: f64, top: f64, bottom: f64) -> Option<f64> {
    (bottom <= 0.0 && 0.0 <= top).then_some(0.0)
}

fn bot_room(input: &Input, scale: f64, tick: u32) -> (RoomSimulation, u32) {
    let mut bots = fixture_bots_at([(1, input.target)]);
    let wire = bots[0].entity;
    bots[0].attach_collision(
        &MoverSettings::default(),
        Arc::new(ContactWorld::new(Vec::new()).unwrap()),
        0x08,
        floor,
    );
    bots[0].track_movement_modifiers(tick - 1, &modifiers(scale));
    let mut room = RoomSimulation::new(bots).unwrap();
    room.enable_spatial_queries(false, Arc::new(fixture_ground()), RoomSpatialNeeds::Queries);
    (room, wire)
}

fn move_bot(room: &mut RoomSimulation, wire: u32, tick: u32, walking: bool) -> (Vec3, Vec3) {
    let bot = room.body_mut(wire).unwrap();
    if walking {
        bot.move_to_objective(tick, [4.0, 0.0, 8.0], 3.0);
    } else {
        bot.step_combat_motion(tick, &MoverSettings::default(), &mut floor)
            .unwrap();
    }
    (bot.position, bot.velocity)
}

#[test]
fn hitscan_queues_source_strength_and_preserves_damage_under_resistance() {
    let Contract { input, expected } = contract();
    let tick = FIXTURE_CONTEXT.tick;
    let movers = MoverCatalog::with_entries([
        (2, MoverSettings::default()),
        (
            crate::mover_settings::SOLDIER_BODY,
            MoverSettings::default(),
        ),
    ]);
    let ground = fixture_ground();
    let queries = BotQueries::new(false, &movers, &ground, None);
    let knockback = Knockback::from_authored(&input.radial, &mut |v| {
        Ok(Value::Float(v["m_value"].as_f64().unwrap()))
    })
    .unwrap();
    for Profile { scale, effective } in expected.profiles {
        let (mut room, target) = bot_room(&input, scale, tick);
        room.prepare_spatial_frame(tick).unwrap();
        let frame = &room.spatial().spatial_frame.as_ref().unwrap().1;
        assert_eq!(frame.actor_knockback_scale(target).unwrap_or(1.0), scale);
        let hit = room
            .hitscan(
                &queries,
                PosedHitscan {
                    ray_category: None,
                    source: 0xa000_0101,
                    origin: [0.0, 1.0, 0.0],
                    direction: [1.0, 0.0, 0.0],
                    command: Command {
                        frame: tick,
                        ..Command::default()
                    },
                    shot_frame: tick,
                    reach: 10.0,
                    hit: HitDefinition {
                        tags: crate::game_hitscan::DamageTags::EMPTY,
                        amount: 10.0,
                        loadout: None,
                        critical: 1.0,
                        falloff: None,
                    },
                    knockback: Some(knockback.clone()),
                },
                FIXTURE_CONTEXT,
                |_| true,
            )
            .unwrap()
            .unwrap();
        assert_eq!(hit.damage.target_facts.target, target);
        assert_eq!(room.body_healths().unwrap()[&target], expected.hit_health);
        if scale == 0.0 {
            assert!(room.services().combat_impulse_trace.is_empty());
        } else {
            assert_eq!(
                room.services().combat_impulse_trace,
                [(target, tick, input.impulse)]
            );
        }
        let (mut reference, wire) = bot_room(&input, 1.0, tick);
        reference
            .queue_combat_impulse(wire, tick, effective)
            .unwrap();
        let moved = move_bot(&mut room, target, tick + 1, false);
        assert_eq!(moved, move_bot(&mut reference, wire, tick + 1, false));
        assert_eq!(moved.0[0] > input.target[0], scale > 0.0);
    }
}

fn player_mover() -> Mover {
    Mover::new(
        MoverSettings::default(),
        Arc::new(ContactWorld::new(Vec::new()).unwrap()),
        [0.0; 3],
        0,
        0x18,
    )
    .unwrap()
}

#[test]
fn radial_script_contact_does_not_pre_scale_or_publish_fully_resisted_zero_damage() {
    let Contract { input, expected } = contract();
    let tracker = json!({
        "m_2BBEEAB8":1,"m_08285CD6":1,"m_DD792FF0":0,
        "m_8DCA77B6":{"$":"STU_B5A0CAF0"},
        "m_05BE62DD":{"$":"STUConfigVarVec3","m_value":{"X":4.0,"Y":1.0,"Z":0.0}},
        "m_radius":{"$":"STUConfigVarFloat","m_value":0.5},
        "m_filter":{"$":"STUConfigVarFilter","m_84065FD1":1073741823},
        "m_8A2905A0":{"$":"STUConfigVarDynamic","m_identifier":701,"m_60DB8F99":false}
    });
    let health = json!({
        "m_2BBEEAB8":1,"m_DD792FF0":3,"m_7B2B3F5C":0,"m_8B707686":0,
        "m_FA3ECC43":tracker["m_8A2905A0"],"m_modifyHealth":input.radial
    });
    let factory = super::local_sweep::local_sweep_factory(&tracker, &health);
    let (_, mut spawn) = fixture_body_factory();
    spawn.pose.position = [0.0; 3];
    let tick = spawn.frame;
    for Profile { scale, effective } in expected.profiles {
        let mut runtime = factory.start(spawn).unwrap();
        let (mut room, target) = bot_room(&input, scale, tick);
        room.spawn_player_body(PlayerBodyState::new(
            BodyId {
                entity: spawn.entity,
                generation: 1,
            },
            spawn.controller,
            0,
            0,
            SOLDIER,
            player_mover(),
            None,
            tick,
            None,
        ))
        .unwrap();
        room.prepare_spatial_frame(tick).unwrap();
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
        runtime.begin_state(instance, 1).unwrap();
        let snapshot = runtime.snapshot().unwrap();
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
        let requests = runtime.take_script_requests();
        assert_eq!(requests.len(), usize::from(scale > 0.0));
        let source = room.sample_health_body(spawn.entity).unwrap();
        for request in requests {
            room.settle_script_request(request, source, tick, Duration::ZERO)
                .unwrap();
        }
        assert_eq!(room.body_healths().unwrap()[&target], 100.0);
        if scale > 0.0 {
            assert_eq!(
                room.services().combat_impulse_trace,
                [(target, tick, input.impulse)]
            );
        }
        let (mut reference, wire) = bot_room(&input, 1.0, tick);
        reference
            .queue_combat_impulse(wire, tick, effective)
            .unwrap();
        assert_eq!(
            move_bot(&mut room, target, tick + 1, false),
            move_bot(&mut reference, wire, tick + 1, false)
        );
    }
}

fn player_pose(scale: f64, impulse: Vec3) -> (Vec3, Vec3) {
    let tick = FIXTURE_CONTEXT.tick;
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    let id = BodyId {
        entity: 9,
        generation: 1,
    };
    room.spawn_player_body(PlayerBodyState::new(
        id,
        8,
        0,
        0,
        SOLDIER,
        player_mover(),
        None,
        tick,
        None,
    ))
    .unwrap();
    room.queue_combat_impulse(id.entity, tick, impulse).unwrap();
    let mover = &mut room.player_body_mut(id).unwrap().mover;
    mover.track_modifiers(tick, &modifiers(scale));
    mover
        .step(
            &TriangleIndex::new([]).unwrap(),
            Command {
                frame: tick + 1,
                ..Command::default()
            },
            0.016,
            |_, _| {},
        )
        .unwrap();
    (mover.pose().position, mover.pose().velocity)
}

#[test]
fn combat_impulse_resolves_at_pose_for_players_bots_and_objective_walkers() {
    let Contract { input, expected } = contract();
    let tick = FIXTURE_CONTEXT.tick;
    for Profile { scale, effective } in expected.profiles {
        let pose = player_pose(scale, input.impulse);
        assert_eq!(pose, player_pose(1.0, effective));
        assert_eq!(pose.0[0] > 0.0, scale > 0.0);
        for walking in [false, true] {
            let (mut room, target) = bot_room(&input, 1.0, tick);
            for _ in 0..2 {
                room.queue_combat_impulse(target, tick, input.impulse)
                    .unwrap();
            }
            room.body_mut(target)
                .unwrap()
                .track_movement_modifiers(tick, &modifiers(scale));
            let (mut reference, wire) = bot_room(&input, 1.0, tick);
            reference
                .queue_combat_impulse(wire, tick, effective)
                .unwrap();
            let moved = move_bot(&mut room, target, tick + 1, walking);
            assert_eq!(moved, move_bot(&mut reference, wire, tick + 1, walking));
            assert_eq!(moved.0[0] > input.target[0], scale > 0.0);
        }
    }
}

#[test]
fn immune_target_rejects_impulse_and_resistance_does_not_scale_velocity_setters() {
    let input = contract().input;
    let tick = FIXTURE_CONTEXT.tick;
    let (mut room, target) = bot_room(&input, 0.0, tick);
    room.actor_status_mut(target).unwrap().cc_immune_until = Some(tick + 1);
    room.queue_combat_impulse(target, tick, input.impulse)
        .unwrap();
    assert!(room.services().combat_impulse_trace.is_empty());
    assert!(!room.body_mut(target).unwrap().has_combat_motion());
    let (mut reference, wire) = bot_room(&input, 1.0, tick);
    for (simulation, actor) in [(&mut room, target), (&mut reference, wire)] {
        simulation
            .body_mut(actor)
            .unwrap()
            .queue_status_velocity_changes(vec![(
                tick + 1,
                VelocityChange::SetVelocity(input.set_velocity),
            )]);
    }
    let moved = move_bot(&mut room, target, tick + 1, false);
    assert_eq!(moved, move_bot(&mut reference, wire, tick + 1, false));
    assert!(moved.0[2] > input.target[2]);
}
