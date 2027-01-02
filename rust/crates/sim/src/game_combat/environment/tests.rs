use std::{sync::Arc, time::Duration};

use serde_json::json;

use crate::{
    contact_world::ContactWorld,
    game_bots::BOT_RESPAWN_TIME,
    game_combat::{
        PlayerBodyState, RoomSimulation,
        tests::{fixture_bots, fixture_ground},
    },
    game_content::PRACTICE_RANGE_MODE,
    game_heroes::Hero,
    game_instance::RETAIL_QUANTA,
    game_pools::HealthPools,
    game_replication::BodyId,
    map_environment::EnvironmentCatalog,
    match_scene::team_bit,
    mover::Mover,
    mover_settings::{MoverCatalog, MoverSettings},
    scene_assets::BotQueries,
    script_codecs::CodecTable,
    script_graph::GraphStore,
    script_player::{OwnerBodySpawn, PlayerBodyFactory},
    world::{Movement, Operation},
};

fn environment_player(pools: HealthPools) -> (Hero, PlayerBodyFactory) {
    let hero = Hero {
        guid: 0x02e0_0000_00e9_7001,
        body: 0x0400_0000_00e9_7002,
        name: "Environment fixture".into(),
        en_name: None,
        role: "Damage".into(),
    };
    let root = 42;
    let bundle = json!({
        "version": 1, "missing": [],
        "graphs": [{
            "index": root, "items": 0, "nodes": [], "states": [], "entries": [], "remote": [],
            "sync_vars": [], "containers": {}, "unknown_nodes": [], "fields": {},
            "header": {"m_nodesBitCount": 4, "m_statesBitCount": 4,
                "m_remoteSyncNodesBitCount": 4, "m_syncVarsBitCount": 4}
        }],
        "bodies": {format!("0x{:016X}", hero.body): {
            "hero": format!("0x{:016X}", hero.guid), "name": &hero.name,
            "graphs": [{"graph": root, "m_75408640": 0}], "manager": root, "weapons": [null, root]
        }}
    });
    let factory = PlayerBodyFactory::from_body(
        Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap()),
        Arc::new(CodecTable::from_json(r#"{"classes":{}}"#).unwrap()),
        PRACTICE_RANGE_MODE,
        &hero,
        Some(pools),
        false,
    )
    .unwrap();
    (hero, factory)
}

fn environment_mover(position: [f64; 3]) -> Mover {
    Mover::new(
        MoverSettings::default(),
        Arc::new(ContactWorld::new(Vec::new()).unwrap()),
        position,
        0,
        0x18,
    )
    .unwrap()
}

#[test]
fn environment_volumes_settle_source_free_deaths_once_and_preserve_safe_lower_positions() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/room-environment-settlement-v1.json"
    ))
    .unwrap();
    assert_eq!(fixture["schema_version"], 1);
    assert_eq!(
        fixture["case_id"],
        "room-environment-settlement.synthetic.v1"
    );
    assert_eq!(fixture["evidence"], "synthetic-native");
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let catalog =
        EnvironmentCatalog::from_json(&serde_json::to_string(&fixture["environment"]).unwrap())
            .unwrap();
    let map =
        u64::from_str_radix(input["map"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
    let environment = catalog.for_map(map);
    let safe: [f64; 3] = serde_json::from_value(input["safe_lower_position"].clone()).unwrap();
    let lethal: [f64; 3] = serde_json::from_value(input["lethal_position"].clone()).unwrap();
    assert_eq!(safe[1], lethal[1]);
    assert!(!environment.lethal_at(safe));
    assert!(environment.lethal_at(lethal));
    let safe_tick = u32::try_from(input["safe_tick"].as_u64().unwrap()).unwrap();
    let kill_tick = u32::try_from(input["kill_tick"].as_u64().unwrap()).unwrap();
    let safe_now = Duration::from_millis(input["safe_time_ms"].as_u64().unwrap());
    let now = Duration::from_millis(input["kill_time_ms"].as_u64().unwrap());
    let deadline = now + BOT_RESPAWN_TIME;
    let pools = HealthPools {
        health: input["health"].as_f64().unwrap(),
        armour: input["armour"].as_f64().unwrap(),
        shields: input["shields"].as_f64().unwrap(),
    };
    let (hero, factory) = environment_player(pools);
    let ground = fixture_ground();
    let movers = MoverCatalog::with_entries([
        (
            crate::mover_settings::SOLDIER_BODY,
            crate::mover_settings::MoverSettings::default(),
        ),
        (
            0x0400_0000_0000_1403,
            crate::mover_settings::MoverSettings::default(),
        ),
        (
            0x0000_0000_0000_0002,
            crate::mover_settings::MoverSettings::default(),
        ),
    ]);
    let queries = BotQueries::new(false, &movers, &ground, None);
    let owner = 0xa000_0100;
    let id = BodyId {
        entity: owner + 1,
        generation: 1,
    };

    for combat_active in [false, true] {
        for halted in [false, true] {
            let bots = fixture_bots();
            let target = bots[0].entity;
            let mut room = RoomSimulation::new(bots).unwrap();
            room.config_mut().combat_active = combat_active;
            room.set_environment(environment.clone());
            let spawn = OwnerBodySpawn {
                controller: owner,
                entity: id.entity,
                skin: 0,
                body_filter: team_bit(0).unwrap(),
                slot: 0,
                frame: safe_tick,
                pose: Movement {
                    position: safe,
                    ..Movement::default()
                },
                eye_position: None,
                quanta: RETAIL_QUANTA,
            };
            room.spawn_player_body(PlayerBodyState::new(
                id,
                owner,
                0,
                0,
                hero.guid,
                environment_mover(safe),
                Some(Box::new(factory.start(spawn).unwrap())),
                safe_tick,
                None,
            ))
            .unwrap();
            if halted {
                assert!(room.clear_player_runtime(id));
                assert!(room.player_body(id).unwrap().runtime.is_none());
            }
            assert!(
                room.finish_tick(&queries, safe_tick, safe_now)
                    .unwrap()
                    .is_empty()
            );
            assert!(room.player_body(id).unwrap().alive());
            assert_eq!(room.player_body(id).unwrap().mover.pose().position, safe);
            assert!(room.take_player_deaths().is_empty());
            assert!(room.take_scripted_health().is_empty());

            room.player_body_mut(id).unwrap().mover = environment_mover(lethal);
            room.body_mut(target).unwrap().position = lethal;
            assert!(
                room.finish_tick(&queries, kill_tick, now)
                    .unwrap()
                    .is_empty()
            );
            let player = room.player_body(id).unwrap();
            assert!(!player.alive());
            let player_death = player.vitals().unwrap().death().unwrap();
            assert_eq!(
                player_death.killer,
                expected["source"].as_u64().unwrap() as u32
            );
            assert_eq!(player_death.frame, kill_tick);
            assert_eq!(player_death.time, now.as_secs_f64());
            assert_eq!(player.vitals().unwrap().total(), 0.0);
            let deaths = room.take_player_deaths();
            assert_eq!(
                deaths.len(),
                expected["death_count"].as_u64().unwrap() as usize
            );
            assert_eq!(deaths[0].owner, owner);
            assert_eq!(deaths[0].body, id);
            assert_eq!(deaths[0].source, 0);
            assert_eq!(
                deaths[0].killed_by,
                expected["killed_by"].as_bool().unwrap()
            );
            let updates = room.take_scripted_health();
            assert_eq!(updates.len(), 2);
            assert!(updates.iter().any(|update| update.entity == id.entity));
            assert!(updates.iter().any(|update| update.entity == target));
            let (bot_death, respawn_at) = room.observed_bot_death(target).unwrap().unwrap();
            assert_eq!(bot_death.killer, 0);
            assert_eq!(bot_death.frame, kill_tick);
            assert_eq!(respawn_at, deadline);

            assert!(
                room.finish_tick(&queries, kill_tick + 1, now + Duration::from_millis(1))
                    .unwrap()
                    .is_empty()
            );
            assert!(room.take_player_deaths().is_empty());
            assert!(room.take_scripted_health().is_empty());
            assert_eq!(
                room.observed_bot_death(target).unwrap().unwrap().1,
                deadline
            );
            assert!(
                room.finish_tick(&queries, kill_tick + 2, deadline - Duration::from_nanos(1))
                    .unwrap()
                    .is_empty()
            );
            let replacements = room.finish_tick(&queries, kill_tick + 3, deadline).unwrap();
            assert_eq!(
                replacements.len(),
                expected["replacement_count"].as_u64().unwrap() as usize
            );
            let replacement = &replacements[0];
            assert_eq!(replacement.retired, target);
            assert_ne!(replacement.created.entity, target);
            assert!(matches!(
                &replacement.created.operation,
                Some(Operation::Create(_))
            ));
            assert!(room.sample_health_body(target).is_none());
            assert_eq!(
                room.body_healths().unwrap()[&replacement.created.entity],
                expected["fresh_bot_health"].as_f64().unwrap()
            );
            assert!(
                room.finish_tick(&queries, kill_tick + 4, deadline + Duration::from_nanos(1))
                    .unwrap()
                    .is_empty()
            );
            assert!(room.take_player_deaths().is_empty());
            assert!(!room.player_body(id).unwrap().alive());
        }
    }
}

#[test]
fn room_healing_eligibility_contract_is_map_independent_and_respects_status_and_settings() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/room-healing-eligibility-v1.json"
    ))
    .expect("parse room-healing-eligibility-v1.json");
    let cases = fixture["cases"].as_array().expect("cases array");
    assert!(cases.len() >= 7);

    let program = orpheus_workshop::parse_workshop(
        r#"rule("noop") { event { Ongoing - Global; } actions { Wait(1, Ignore Condition); } }"#,
    )
    .expect("parse workshop program");

    for case in cases {
        let id = case["id"].as_str().unwrap();
        let map_hex = case["map_guid"].as_str().unwrap();
        let map_guid = u64::from_str_radix(map_hex.trim_start_matches("0x"), 16).unwrap();
        let workshop_program = case["workshop_program"].as_bool().unwrap();
        let disable_practice_spawn_heal = case["disable_practice_spawn_heal"].as_bool().unwrap();
        let alive = case["alive"].as_bool().unwrap();
        let anti_heal = case["anti_heal"].as_bool().unwrap();
        let expected_room = case["expected_room_healing_allowed"].as_bool().unwrap();
        let expected_player = case["expected_player_healing_allowed"].as_bool().unwrap();

        let mut room = RoomSimulation::new(Vec::new()).unwrap();
        room.config_mut().map_guid = Some(map_guid);
        room.set_disable_practice_spawn_heal(disable_practice_spawn_heal);
        if workshop_program {
            room.attach_workshop_program(program.clone());
        }

        let wire = 0xa000_0101;
        let frame = 10;
        let (hero, factory) = environment_player(HealthPools {
            health: 200.0,
            armour: 0.0,
            shields: 0.0,
        });
        let spawn = OwnerBodySpawn {
            controller: 0xa000_0100,
            entity: wire,
            skin: 0,
            body_filter: team_bit(0).unwrap(),
            slot: 0,
            frame,
            pose: Default::default(),
            eye_position: None,
            quanta: RETAIL_QUANTA,
        };
        let body_state = PlayerBodyState::new(
            BodyId {
                entity: wire,
                generation: 1,
            },
            0xa000_0100,
            0,
            0,
            hero.guid,
            environment_mover([0.0, 0.0, 0.0]),
            Some(Box::new(factory.start(spawn).unwrap())),
            frame,
            None,
        );
        room.spawn_player_body(body_state).unwrap();
        assert!(room.set_actor_anti_heal_until(wire, anti_heal.then_some(frame + 20)));

        assert_eq!(
            room.spawn_room_healing_allowed(),
            expected_room,
            "case {id}: room healing mismatch"
        );
        assert_eq!(
            room.player_spawn_room_healing_allowed(wire, alive, frame),
            expected_player,
            "case {id}: player healing mismatch"
        );
    }
}

#[test]
fn actor_dropping_below_barred_height_triggers_boundary_death() {
    let barred_height = -10.0;
    let map = 0x0800_0000_0000_00D4_u64;
    let catalog = EnvironmentCatalog::from_json(
        &json!({
            "version": 1,
            "maps": {
                (format!("0x{map:016X}")): {
                    "barred_height": barred_height,
                    "lethal_volumes": []
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let environment = catalog.for_map(map);
    let ground = fixture_ground();
    let movers = MoverCatalog::with_entries([
        (
            crate::mover_settings::SOLDIER_BODY,
            crate::mover_settings::MoverSettings::default(),
        ),
        (
            0x0400_0000_0000_1403,
            crate::mover_settings::MoverSettings::default(),
        ),
        (
            0x0000_0000_0000_0002,
            crate::mover_settings::MoverSettings::default(),
        ),
    ]);
    let queries = BotQueries::new(false, &movers, &ground, None);
    let pools = HealthPools {
        health: 200.0,
        armour: 0.0,
        shields: 0.0,
    };
    let (hero, factory) = environment_player(pools);
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_environment(environment);

    let owner = 0xa000_0200;
    let wire = 0xa000_0201;
    let id = BodyId {
        entity: wire,
        generation: 1,
    };
    let mover = environment_mover([0.0, barred_height - 0.1, 0.0]);
    let (capsule_height, _radius) = mover.capsule();
    assert!(capsule_height > 0.2);

    let spawn = OwnerBodySpawn {
        controller: owner,
        entity: wire,
        skin: 0,
        body_filter: team_bit(0).unwrap(),
        slot: 0,
        frame: 1,
        pose: Movement::default(),
        eye_position: None,
        quanta: RETAIL_QUANTA,
    };
    room.spawn_player_body(PlayerBodyState::new(
        id,
        owner,
        0,
        0,
        hero.guid,
        mover,
        Some(Box::new(factory.start(spawn).unwrap())),
        1,
        None,
    ))
    .unwrap();

    // Feet are slightly below barred_height, but capsule center is still above it -> alive.
    let safe_now = Duration::from_millis(16);
    assert!(room.finish_tick(&queries, 1, safe_now).unwrap().is_empty());
    assert!(room.player_body(id).unwrap().alive());
    assert!(room.take_player_deaths().is_empty());

    // Drop capsule center strictly below barred_height -> boundary death fires.
    let kill_y = barred_height - capsule_height * 0.5 - 0.1;
    room.player_body_mut(id).unwrap().mover = environment_mover([0.0, kill_y, 0.0]);
    let kill_now = Duration::from_millis(32);
    assert!(room.finish_tick(&queries, 2, kill_now).unwrap().is_empty());
    let player = room.player_body(id).unwrap();
    assert!(!player.alive());
    let death = player.vitals().unwrap().death().unwrap();
    assert_eq!(death.killer, 0);
    assert_eq!(death.frame, 2);
    assert_eq!(death.time, kill_now.as_secs_f64());
    assert_eq!(player.vitals().unwrap().total(), 0.0);
    let deaths = room.take_player_deaths();
    assert_eq!(deaths.len(), 1);
    assert_eq!(deaths[0].body, id);
    assert_eq!(deaths[0].owner, owner);
    assert_eq!(deaths[0].source, 0);
}

fn push_credit_test_room() -> (RoomSimulation, BodyId, BodyId, u32) {
    let barred_height = -10.0;
    let map = crate::game_content::MapEntry {
        guid: 0x0800_0000_0000_7777,
        name: "Push credit pit fixture".into(),
        en_name: None,
        modes: Vec::new(),
        environment: 0,
    };
    let catalog = EnvironmentCatalog::from_json(
        &json!({
            "version": 1,
            "maps": {
                format!("0x{:016X}", map.guid): {
                    "barred_height": barred_height,
                    "lethal_volumes": []
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let bots = fixture_bots();
    let victim_bot = bots[0].entity;
    let mut room = RoomSimulation::new(bots).unwrap();
    room.config_mut().combat_active = true;
    room.set_environment(catalog.for_map(map));
    let pools = HealthPools {
        health: 200.0,
        armour: 0.0,
        shields: 0.0,
    };
    let (hero, factory) = environment_player(pools);
    let spawn_attacker = |room: &mut RoomSimulation, owner: u32, wire: u32, slot: u8, team: u8| {
        let id = BodyId {
            entity: wire,
            generation: 1,
        };
        let spawn = OwnerBodySpawn {
            controller: owner,
            entity: wire,
            skin: 0,
            body_filter: team_bit(team).unwrap(),
            slot,
            frame: 1,
            pose: Movement::default(),
            eye_position: None,
            quanta: RETAIL_QUANTA,
        };
        room.spawn_player_body(PlayerBodyState::new(
            id,
            owner,
            slot,
            team,
            hero.guid,
            environment_mover([0.0, 0.0, 0.0]),
            Some(Box::new(factory.start(spawn).unwrap())),
            1,
            None,
        ))
        .unwrap();
        id
    };
    let attacker_a = spawn_attacker(&mut room, 0xa000_0300, 0xa000_0301, 0, 0);
    let attacker_b = spawn_attacker(&mut room, 0xa000_0400, 0xa000_0401, 1, 0);
    (room, attacker_a, attacker_b, victim_bot)
}

#[test]
fn push_credit_environmental_kill_preserves_loadout_and_tags_before_landing() {
    use crate::mover_posture::IN_AIR;
    let (mut room, attacker_a, attacker_b, victim) = push_credit_test_room();
    const SYNTH_LOADOUT: u64 = 0x0b90_0000_0000_9999;
    const SYNTH_TAG: u64 = 0x0c00_0000_0000_1111;

    // Attacker A dealt ordinary non-knockback damage first.
    room.record_recent_attacker(attacker_a.entity, victim, 100);
    assert_eq!(
        room.recent_attacker_for_environmental_kill(victim, 105),
        Some(attacker_a.entity)
    );

    // Attacker B applies displacement knockback with loadout and tags.
    let mut tags = crate::game_hitscan::DamageTags::EMPTY;
    assert!(tags.push(SYNTH_TAG));
    room.queue_attributed_impulse(
        attacker_b.entity,
        victim,
        110,
        [12.0, 6.0, 0.0],
        Some(SYNTH_LOADOUT),
        tags,
    )
    .unwrap();

    // PushCreditComponent takes precedence over the 10s any-damage window.
    let credit = room
        .push_credit_for_environmental_kill(victim, 120)
        .expect("push credit must be active");
    assert_eq!(credit.source, attacker_b.entity);
    assert_eq!(credit.loadout, Some(SYNTH_LOADOUT));
    assert_eq!(credit.tags, tags);
    assert_eq!(
        room.recent_attacker_for_environmental_kill(victim, 120),
        Some(attacker_b.entity)
    );

    // Victim becomes airborne and falls straight into the pit before landing.
    let state = room.state_mut(victim).unwrap().unwrap();
    state.bot.movement_flags |= IN_AIR;
    state.bot.position = [0.0, -12.0, 0.0];
    room.settle_environment(130, Duration::from_secs(2))
        .unwrap();

    let death = room
        .state_mut(victim)
        .unwrap()
        .unwrap()
        .vitals
        .death()
        .expect("victim must die in lethal volume");
    assert_eq!(death.killer, attacker_b.entity);
    assert!(
        room.push_credit_for_environmental_kill(victim, 130)
            .is_none(),
        "death must clear push credit for next life"
    );
}

#[test]
fn safe_landing_clears_push_credit_so_later_cliff_jump_is_self_death() {
    use crate::mover_posture::IN_AIR;
    let (mut room, attacker_a, _attacker_b, victim) = push_credit_test_room();
    const SYNTH_LOADOUT: u64 = 0x0b90_0000_0000_8888;

    // Damage + knockback boop from attacker_a.
    room.record_recent_attacker(attacker_a.entity, victim, 100);
    room.queue_attributed_impulse(
        attacker_a.entity,
        victim,
        100,
        [8.0, 5.0, 0.0],
        Some(SYNTH_LOADOUT),
        crate::game_hitscan::DamageTags::EMPTY,
    )
    .unwrap();

    // Victim is knocked airborne (safe height).
    room.state_mut(victim).unwrap().unwrap().bot.movement_flags |= IN_AIR;
    room.settle_environment(105, Duration::from_millis(1680))
        .unwrap();
    assert!(
        room.push_credit_for_environmental_kill(victim, 105)
            .is_some(),
        "credit must stay active while airborne"
    );

    // Victim lands safely on flat ground.
    room.state_mut(victim).unwrap().unwrap().bot.movement_flags &= !IN_AIR;
    room.settle_environment(115, Duration::from_millis(1840))
        .unwrap();
    assert!(
        room.push_credit_for_environmental_kill(victim, 115)
            .is_none(),
        "safe landing must clear push credit"
    );
    assert_eq!(
        room.recent_attacker_for_environmental_kill(victim, 115),
        None,
        "safe landing must also clear the pusher's matching recent-attacker entry"
    );

    // Later self-inflicted cliff jump must NOT credit the old pusher.
    room.state_mut(victim).unwrap().unwrap().bot.position = [0.0, -12.0, 0.0];
    room.settle_environment(130, Duration::from_secs(2))
        .unwrap();
    let death = room
        .state_mut(victim)
        .unwrap()
        .unwrap()
        .vitals
        .death()
        .expect("victim must die in lethal volume");
    assert_eq!(death.killer, 0);
}

#[test]
fn self_jump_clears_push_credit_and_followup_preserves_loadout() {
    use crate::mover_posture::JUMPED;
    let (mut room, attacker_a, _attacker_b, victim) = push_credit_test_room();
    const SYNTH_LOADOUT: u64 = 0x0b90_0000_0000_7777;

    // First push carries loadout; follow-up push from same instigator omits it.
    room.queue_attributed_impulse(
        attacker_a.entity,
        victim,
        100,
        [4.0, 2.0, 0.0],
        Some(SYNTH_LOADOUT),
        crate::game_hitscan::DamageTags::EMPTY,
    )
    .unwrap();
    room.queue_attributed_impulse(
        attacker_a.entity,
        victim,
        102,
        [5.0, 2.0, 0.0],
        None,
        crate::game_hitscan::DamageTags::EMPTY,
    )
    .unwrap();
    let credit = room
        .push_credit_for_environmental_kill(victim, 102)
        .expect("follow-up push must stay active");
    assert_eq!(credit.loadout, Some(SYNTH_LOADOUT));

    // A fresh self-jump clears push credit.
    room.state_mut(victim).unwrap().unwrap().bot.movement_flags |= JUMPED;
    room.step_push_credits(104);
    assert!(
        room.push_credit_for_environmental_kill(victim, 104)
            .is_none(),
        "self-jump must clear push credit"
    );
}

#[test]
fn allied_or_self_impulse_does_not_record_push_credit() {
    let (mut room, attacker_a, attacker_b, _victim) = push_credit_test_room();
    room.queue_attributed_impulse(
        attacker_a.entity,
        attacker_a.entity,
        100,
        [0.0, 4.0, 0.0],
        Some(1),
        crate::game_hitscan::DamageTags::EMPTY,
    )
    .unwrap();
    room.queue_attributed_impulse(
        attacker_a.entity,
        attacker_b.entity,
        100,
        [4.0, 2.0, 0.0],
        Some(2),
        crate::game_hitscan::DamageTags::EMPTY,
    )
    .unwrap();
    assert!(
        room.push_credit_for_environmental_kill(attacker_a.entity, 100)
            .is_none()
    );
    assert!(
        room.push_credit_for_environmental_kill(attacker_b.entity, 100)
            .is_none()
    );
}
