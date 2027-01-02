use super::*;
use crate::{
    contact_world::ContactWorld,
    game_bots::{BOT_ENTITY, BOT_RESPAWN_TIME, Bot},
    game_pools::HealthPools,
    mover::Mover,
    mover_settings::MoverSettings,
};

fn test_mover(position: [f64; 3]) -> Mover {
    Mover::new(
        MoverSettings::default(),
        Arc::new(ContactWorld::new(Vec::new()).unwrap()),
        position,
        0,
        0x08,
    )
    .unwrap()
}

fn practice_target_room(pools: HealthPools) -> (RoomSimulation, u32) {
    let pos = [1.0, 0.0, 0.0];
    let mut bot = Bot::practice_target(
        BOT_ENTITY,
        1,
        2,
        "Target".into(),
        pools.total(),
        pos,
        0.0,
        Default::default(),
        0,
    );
    bot.slot = Some(0);
    let mut room = RoomSimulation::new(vec![bot]).unwrap();
    room.set_practice_target_bot(
        BOT_ENTITY,
        pos,
        0.0,
        vec![
            (1, 2, "Target".into(), pools),
            (3, 4, "Alternate".into(), pools),
        ],
    );
    (room, BOT_ENTITY)
}

#[test]
fn hero_body_target_kill_retires_and_respawns_with_fresh_wire() {
    let pools = HealthPools {
        health: 150.0,
        armour: 50.0,
        shields: 0.0,
    };
    let (mut room, old_wire) = practice_target_room(pools);
    let now = Duration::from_secs(10);
    let kill_source = Death {
        killer: 0xa000_0100,
        frame: 64,
        time: now.as_secs_f64(),
    };
    let damage = {
        let state = room.state_mut(old_wire).unwrap().unwrap();
        assert!(state.bot.spawn.hero_body);
        RoomSimulation::damage_bot_with_hit_options(
            state,
            500.0,
            kill_source,
            now,
            None,
            crate::vitals::DamageOptions::default(),
        )
    };
    assert!(damage.is_some());
    {
        let state = room.state_mut(old_wire).unwrap().unwrap();
        assert!(state.bot.dead);
        assert_eq!(state.respawn_at, Some(now + BOT_RESPAWN_TIME));
    }

    // Too early: bot must not respawn before its deadline.
    let early = room
        .respawn_due(65, now + BOT_RESPAWN_TIME - Duration::from_millis(1))
        .unwrap();
    assert!(early.is_empty());

    // At deadline: old body retires into retired_entity_ids, replacement spawns alive.
    let replacements = room.respawn_due(66, now + BOT_RESPAWN_TIME).unwrap();
    assert_eq!(replacements.len(), 1);
    let replacement = &replacements[0];
    assert_eq!(replacement.retired, old_wire);
    let fresh_wire = replacement.created.entity;
    assert_ne!(fresh_wire, old_wire);
    assert!(room.actors_index().retired_entity_ids.contains(&old_wire));
    assert_eq!(
        room.services().practice_target_bot.as_ref().unwrap().entity,
        fresh_wire
    );
    let fresh = room.state_mut(fresh_wire).unwrap().unwrap();
    assert!(!fresh.bot.dead);
    assert!(fresh.bot.spawn.hero_body);
    assert_eq!(fresh.vitals.total(), pools.total());
}

#[test]
fn hero_body_target_swap_rejects_invalid_index_and_clears_status_on_valid_swap() {
    let pools = HealthPools {
        health: 200.0,
        armour: 0.0,
        shields: 0.0,
    };
    let (mut room, old_wire) = practice_target_room(pools);
    assert!(!room.swap_practice_target_index(99, 10));
    assert_eq!(
        room.services().practice_target_bot.as_ref().unwrap().entity,
        old_wire
    );
    assert!(!room.actors_index().retired_entity_ids.contains(&old_wire));

    assert!(room.set_practice_target_hero(3, 10));
    let next_wire = room.services().practice_target_bot.as_ref().unwrap().entity;
    assert_ne!(next_wire, old_wire);
    assert!(room.actors_index().retired_entity_ids.contains(&old_wire));
    assert!(!room.tracks_scene_entity(old_wire));
    assert!(room.tracks_scene_entity(next_wire));
}

#[test]
fn boundary_death_clears_all_duplicate_and_revert_locks() {
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    let owner = 42u32;
    let body = BodyId {
        entity: 0xa000_0200,
        generation: 1,
    };
    let vitals = crate::vitals::Vitals::new(250.0, 0.0, 0.0);
    let mut player_state = PlayerBodyState::new(
        body,
        owner,
        0,
        0,
        0,
        test_mover([0.0, -50.0, 0.0]),
        None,
        10,
        None,
    );
    player_state.set_test_halted_vitals(vitals);
    room.spawn_player_body(player_state).unwrap();

    // Seed both an active duplicate and multiple pending revert entries for this owner.
    room.world.spawn(super::DuplicateStateComponent {
        owner,
        original_body: 0x0400_0000_0000_0001,
        expires_tick: 500,
        pre_duplicate_hp: 200.0,
        ult_charge_scale: 1.0,
        revert_floor_hp: Some(1.0),
        revert_invuln_ticks: 0,
    });
    for original_body in [0x0400_0000_0000_0002, 0x0400_0000_0000_0003] {
        room.world.spawn(super::PendingDuplicateRevertComponent {
            owner,
            original_body,
            revert_floor_hp: Some(1.0),
            revert_invuln_ticks: 0,
        });
    }

    let now = Duration::from_secs(5);
    let cause = Death {
        killer: 0,
        frame: 11,
        time: now.as_secs_f64(),
    };
    let outcome = room
        .apply_boundary_death(body.entity, cause, now)
        .unwrap()
        .expect("boundary death settles");
    assert!(outcome.killed);

    let remaining_dups = room
        .world
        .iter_entities()
        .filter(|e| {
            e.get::<super::DuplicateStateComponent>()
                .is_some_and(|d| d.owner == owner)
                || e.get::<super::PendingDuplicateRevertComponent>()
                    .is_some_and(|p| p.owner == owner)
        })
        .count();
    assert_eq!(remaining_dups, 0);

    let deaths = room.take_player_deaths();
    assert_eq!(deaths.len(), 1);
    assert_eq!(deaths[0].owner, owner);
    assert_eq!(deaths[0].body, body);

    // Repeating boundary death on the already-dead body must not emit a duplicate death.
    let repeat = room.apply_boundary_death(body.entity, cause, now).unwrap();
    assert!(repeat.is_none_or(|s| !s.killed));
    assert!(room.take_player_deaths().is_empty());
}
