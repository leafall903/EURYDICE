use super::*;
use crate::{
    game_content::{JUNKENSTEIN_MAP, JunkensteinCard},
    game_hitscan::TargetPose,
    script_enemy::EnemyTarget,
    world::ComponentValue,
};

#[derive(serde::Deserialize)]
struct Contract {
    input: Scenario,
    expected: Expected,
}

#[derive(serde::Deserialize)]
struct Scenario {
    standard_card: u32,
    endless_card: u32,
    stationary_defender: [f64; 3],
    maximum_frames: u32,
    late_join_frames: u32,
}

#[derive(serde::Deserialize)]
struct Expected {
    winning_team: u8,
    outcomes_per_viewer: usize,
    delivery_order: Vec<String>,
}

fn contract() -> Contract {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/encounter-gate-defeat-v1.json"
    ))
    .unwrap()
}

fn observing_peer(viewer: u32) -> WorldDelivery {
    let mut world = WorldDelivery::new(viewer);
    admit_observer(&mut world);
    world
}

fn admit_observer(world: &mut WorldDelivery) {
    world.started = Some(FIRST_TICK);
    let initial = world.mode.full(&crate::bits::BitWriter::new()).unwrap();
    assert!(world.mode.arrived(initial.last));
}

/// The room test temporarily supplies an unencodable remote action. The same
/// connection must be able to retry once the valid binding is restored.
pub(crate) fn verify_outcome_encoding_retry(
    sim: &mut RoomSimulation,
    restore: impl FnOnce(&mut RoomSimulation),
    reserve_on_failure: bool,
) {
    let mut peer = observing_peer(OWNER);
    let stamp = peer.mode.latest_data();
    assert!(peer.queue_encounter_state(sim).is_err());
    assert_eq!(peer.mode.latest_data() != stamp, reserve_on_failure);
    assert!(!peer.mode.data_in_flight());
    assert!(!peer.encounter_outcome_queued);
    assert!(!peer.encounter_result_queued);
    assert!(!peer.encounter_post_match_queued);
    assert!(peer.ready().is_empty());
    restore(sim);
    peer.queue_encounter_state(sim).unwrap();
    assert_eq!(peer.mode.latest_data(), stamp + 1);
    assert_eq!(peer.ready().len(), 1);
    assert_eq!(
        peer.ready()[0].tracked().update.operation,
        Some(Operation::Update(vec![
            sim.encounter_match_result().unwrap()
        ]))
    );
    assert!(peer.encounter_outcome_queued);
}

/// Compare an unacknowledged result with a fresh viewer after the live
/// winner variable changes. Both viewers begin at the same stream stamp.
pub(crate) fn verify_pending_outcome(
    sim: &mut RoomSimulation,
    advance: impl FnOnce(&mut RoomSimulation),
) {
    let mut slow = observing_peer(OWNER);
    slow.queue_encounter_state(sim).unwrap();
    assert_eq!(slow.ready().len(), 1);
    let pending = slow.ready()[0].tracked();
    assert!(slow.encounter_outcome_queued);
    slow.sent(&eligible(&slow));
    advance(sim);
    let mut late = observing_peer(OWNER + 0x100);
    late.queue_encounter_state(sim).unwrap();
    assert_eq!(late.ready().len(), 1);
    let fresh = late.ready()[0].tracked();
    assert_eq!(fresh.update, pending.update);
    late.sent(&eligible(&late));
    late.acknowledge(outcome(fresh, true), Duration::ZERO);
    slow.queue_encounter_state(sim).unwrap();
    assert!(slow.ready().is_empty());
    slow.acknowledge(outcome(Arc::clone(&pending), false), Duration::ZERO);
    assert_eq!(slow.ready().len(), 1);
    assert!(Arc::ptr_eq(&pending, &slow.ready()[0].tracked()));
    slow.sent(&eligible(&slow));
    slow.acknowledge(outcome(pending, true), Duration::ZERO);
    assert_eq!(slow.mode.delivered(), late.mode.delivered());
    for peer in [&mut late, &mut slow] {
        peer.queue_encounter_state(sim).unwrap();
        assert!(peer.ready().is_empty());
    }
}

/// Keep two independent connections across both VM events and room resets.
pub(crate) fn outcome_observer() -> impl FnMut(&RoomSimulation, Option<u8>) {
    let contract: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/encounter-winner-publication-v1.json"
    ))
    .unwrap();
    let losses = contract["input"]["outcome_loss_count"].as_u64().unwrap();
    assert!(losses > 0);
    let mut world = observing_peer(OWNER);
    let mut slow = observing_peer(OWNER + 0x100);
    move |sim, winner| {
        let stamp = world.mode.latest_data();
        world.queue_encounter_state(sim).unwrap();
        slow.queue_encounter_state(sim).unwrap();
        let Some(team) = winner else {
            for peer in [&world, &slow] {
                assert!(!peer.encounter_outcome_queued);
                assert!(!peer.encounter_result_queued);
                assert!(!peer.encounter_post_match_queued);
                assert!(!peer.mode.data_in_flight());
                assert_eq!(peer.mode.latest_data(), stamp);
                assert!(peer.ready().is_empty());
            }
            return;
        };
        assert!(world.encounter_outcome_queued);
        assert_eq!(world.ready().len(), 1);
        let record = world.ready()[0].tracked();
        let Some(Operation::Update(components)) = &record.update.operation else {
            panic!("outcome action lacks its native component");
        };
        assert_eq!(components.len(), 1);
        assert_eq!(components[0].index, 114);
        assert_eq!(
            components[0].fields[7],
            Some(ComponentValue::I32(i32::from(team)))
        );
        assert_eq!(slow.ready().len(), 1);
        let pending = slow.ready()[0].tracked();
        assert_eq!(pending.update, record.update);
        slow.sent(&eligible(&slow));
        world.sent(&eligible(&world));
        world.acknowledge(outcome(record, true), Duration::ZERO);
        for _ in 0..losses {
            for peer in [&mut world, &mut slow] {
                peer.queue_encounter_state(sim).unwrap();
                assert!(peer.ready().is_empty());
            }
            assert!(!world.mode.data_in_flight());
            assert!(slow.mode.data_in_flight());
            slow.acknowledge(outcome(Arc::clone(&pending), false), Duration::ZERO);
            assert_eq!(slow.ready().len(), 1);
            assert!(Arc::ptr_eq(&pending, &slow.ready()[0].tracked()));
            slow.sent(&eligible(&slow));
        }
        slow.acknowledge(outcome(pending, true), Duration::ZERO);
        for peer in [&mut world, &mut slow] {
            assert_eq!(peer.mode.delivered(), stamp + 1);
            peer.queue_encounter_state(sim).unwrap();
            assert!(peer.ready().is_empty());
            peer.clear();
            assert!(!peer.encounter_outcome_queued);
            admit_observer(peer);
        }
    }
}

fn receive_recap(scene: &PreparedScene, viewer: u32, expected: &Expected) -> f32 {
    let mut world = observing_peer(viewer);
    let mut samples = Vec::new();
    let mut order = Vec::new();
    for _ in 0..16 {
        let previous = (
            world.encounter_result_queued,
            world.encounter_post_match_queued,
        );
        world.queue_encounter_presentation(scene).unwrap();
        let Some(record) = world.ready().first().map(|ready| ready.tracked()) else {
            break;
        };
        assert_eq!(world.ready().len(), 1);
        assert_eq!(record.update.entity, GAME_MODE_ENTITY);
        let mut drop_once = false;
        if let Some(Operation::Update(components)) = &record.update.operation {
            for result in components.iter().filter(|component| component.index == 114) {
                assert_eq!(
                    result.fields[7],
                    Some(ComponentValue::I32(i32::from(expected.winning_team)))
                );
                let Some(ComponentValue::F32(seconds)) = result.fields[9] else {
                    panic!("outcome has no native match time");
                };
                assert!(seconds.is_finite() && seconds > 0.0);
                samples.push(seconds);
                order.push("outcome");
                drop_once = true;
            }
        }
        if !previous.0 && world.encounter_result_queued {
            order.push("summary");
        }
        if !previous.1 && world.encounter_post_match_queued {
            order.push("post_match");
        }
        world.sent(&eligible(&world));
        world.queue_encounter_presentation(scene).unwrap();
        assert!(
            world.ready().is_empty(),
            "a pending mode record reserves its slot"
        );
        if drop_once {
            world.acknowledge(outcome(Arc::clone(&record), false), Duration::ZERO);
            assert_eq!(world.ready().len(), 1);
            assert!(Arc::ptr_eq(&record, &world.ready()[0].tracked()));
            world.sent(&eligible(&world));
        }
        world.acknowledge(outcome(record, true), Duration::ZERO);
        assert!(!world.mode.data_in_flight());
    }
    assert_eq!(order, expected.delivery_order);
    assert_eq!(samples.len(), expected.outcomes_per_viewer);
    world.clear();
    assert!(!world.encounter_outcome_queued);
    assert!(!world.encounter_result_queued);
    assert!(!world.encounter_post_match_queued);
    samples[0]
}

fn run_defeat(card_index: u32, contract: &Contract) {
    let input = &contract.input;
    let expected = &contract.expected;
    let pack = crate::test_support::runtime::shared_runtime_104319();
    let card = JunkensteinCard::from_index(card_index).unwrap();
    let map = pack
        .maps()
        .game_map(
            JUNKENSTEIN_MAP,
            card.mode,
            "Junkenstein's Revenge",
            false,
            &[card.players, 0],
        )
        .unwrap();
    let mut scene = pack
        .scene_assets()
        .prepare_junkenstein(map, card, 0)
        .unwrap();
    let defender = EnemyTarget {
        entity: OWNER | 1,
        team: scene.simulation().encounter_defender_team().unwrap(),
        hero: Some(CASSIDY),
        alive: true,
        pose: TargetPose {
            feet: input.stationary_defender,
            height: 1.8,
            radius: 0.35,
            eye: 1.55,
        },
        filter_flags: None,
        tags: Default::default(),
        health: None,
        velocity: None,
        script_state: Default::default(),
    };
    scene.set_junkenstein_defenders(Arc::from([defender.entity]));
    let mut named_actor = false;
    let mut damage = None;
    let mut breach = None;
    let mut winner_frame = None;
    let mut recap = None;
    assert!(scene.simulation().encounter_active());
    assert!(scene.encounter_match_result().is_none());
    for frame in 0..input.maximum_frames {
        let tick = FIRST_TICK + frame;
        scene.try_step_encounter(tick, [CASSIDY]).unwrap();
        let health = scene.simulation().gate_health().unwrap();
        if health.consumed > 0.0 {
            damage.get_or_insert(frame);
        }
        if health.remaining <= 0.0 {
            breach.get_or_insert(frame);
        }
        if !named_actor {
            for actor in scene.bots().unwrap() {
                if scene
                    .simulation()
                    .encounter_possessor(actor.entity)
                    .is_some()
                {
                    assert_eq!(
                        scene.simulation().encounter_enemy_hero(actor.entity),
                        Some(actor.spawn.hero)
                    );
                    assert!(!actor.spawn.name.trim().is_empty());
                    named_actor = true;
                    break;
                }
            }
        }
        if let Some(winner) = scene.simulation_mut().take_match_winner() {
            assert!(winner_frame.replace(frame).is_none());
            assert_eq!(winner, expected.winning_team);
            assert!(scene.simulation().encounter_ended());
            assert!(damage.unwrap() <= breach.unwrap() && breach.unwrap() <= frame);
        }
        if let Some((started, first_time)) = recap {
            if frame == started + input.late_join_frames {
                let late_time = receive_recap(&scene, OWNER + 0x100, expected);
                assert_eq!(late_time, first_time);
                assert!(named_actor);
                return;
            }
        } else if scene.encounter_post_match_wire().unwrap().is_some() {
            assert!(winner_frame.is_some());
            assert!(scene.encounter_result_wire().unwrap().is_some());
            recap = Some((frame, receive_recap(&scene, OWNER, expected)));
        }
        let (room, queries) = scene.bot_simulation();
        room.activate_combat();
        room.set_external_targets(vec![defender.clone()]);
        room.finish_tick(
            &queries,
            tick,
            Duration::from_millis(u64::from(frame) * FRAME_MS),
        )
        .unwrap();
        // The fixed target never attacks or replaces a real player body.
        drop(room.take_external_enemy_damage());
    }
    panic!(
        "card {card_index}: damage={damage:?} breach={breach:?} winner={winner_frame:?} recap={recap:?}"
    );
}

#[test]
#[ignore = "tier:t3a-runtime: requires prepared 104319 encounter scripts, NPCs and collision"]
fn prepared_standard_gate_breach_reports_one_result_to_retried_and_late_viewers() {
    let case = contract();
    run_defeat(case.input.standard_card, &case);
}

#[test]
#[ignore = "tier:t3a-runtime: requires prepared 104319 encounter scripts, NPCs and collision"]
fn prepared_endless_gate_breach_reports_one_result_to_retried_and_late_viewers() {
    let case = contract();
    run_defeat(case.input.endless_card, &case);
}
