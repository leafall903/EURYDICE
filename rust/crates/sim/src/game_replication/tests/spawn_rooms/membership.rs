use super::*;
use crate::{
    room_membership::RoomMembership, script_init::RoomPublication,
    script_wire::Value as ScriptValue,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Contract {
    input: Input,
    expected: Expected,
}

#[derive(Deserialize)]
struct Input {
    prompt_slot: u32,
    qualification_slot: u32,
    step_ms: u64,
    ticks: u32,
    damage: f64,
    outside_vertical_offset: f64,
}

// [stack contribution, owner prompt]
#[derive(Deserialize)]
struct Expected {
    prompt_disabled: [bool; 2],
    qualification_disabled: [bool; 2],
    inside: [bool; 2],
    outside: [bool; 2],
    healing_per_second: f64,
    pulse_ms: u64,
}

fn contract() -> Contract {
    serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/spawn-room-recipients-v1.json"
    ))
    .unwrap()
}

fn join(
    scene: &mut PreparedScene,
    viewer: &PlayerAppearance<'_>,
    frame: u32,
    now: Duration,
) -> WorldDelivery {
    let mut delivery = WorldDelivery::new(viewer.entity);
    delivery.start(scene, viewer, FIRST_TICK).unwrap();
    delivery.created.insert(viewer.entity);
    for _ in 0..24 {
        delivery.present(scene, frame).unwrap();
        delivery
            .queue_custom_mode_presentation(scene, frame, viewer.team, now)
            .unwrap();
        flush(&mut delivery);
    }
    let hero = scene.heroes().get(SOLDIER).unwrap().clone();
    delivery
        .switch(
            scene,
            viewer,
            frame,
            RETAIL_QUANTA,
            viewer.entity | 1,
            (&hero, SkinTheme::default()),
        )
        .unwrap();
    delivery
}

fn publications(scene: &mut PreparedScene, frame: u32) -> Vec<RoomPublication> {
    let sim = scene.simulation_mut();
    let facts = sim
        .pvp_objective()
        .map(|round| round.membership_objective())
        .unwrap_or_default();
    sim.world.resource_scope(
        |world, mut membership: bevy_ecs::change_detection::Mut<'_, RoomMembership>| {
            membership.sample(world, frame, facts, false).unwrap()
        },
    )
}

fn addressed(publication: &RoomPublication, id: BodyId) -> bool {
    publication
        .recipients
        .as_ref()
        .is_some_and(|targets| targets.contains(&id.entity))
}

fn status(scene: &PreparedScene, id: BodyId) -> [bool; 2] {
    let body = scene.simulation().player_body(id).unwrap();
    [
        scene.player_in_spawn_room(id.entity),
        body.runtime.as_ref().unwrap().spawn_room_prompt().is_some(),
    ]
}

fn clocks(scene: &PreparedScene) -> Vec<u64> {
    scene
        .simulation()
        .world
        .resource::<RoomMembership>()
        .placement_clocks()
}

// Exercise the authority's generation guard independently of the delivery
// allocator, which normally gives a replacement body a fresh wire.
fn replace_at_same_wire(scene: &mut PreparedScene, old: BodyId, team: u8, frame: u32) -> BodyId {
    let state = scene.simulation().player_body(old).unwrap();
    let id = BodyId {
        entity: old.entity,
        generation: old.generation + 1,
    };
    let pose = state.mover.pose();
    let hero = scene.heroes().get(state.hero).unwrap();
    let mover = scene
        .player_spawn_mover_at(hero.body, team, pose.position, pose.yaw)
        .unwrap();
    let runtime = scene
        .owner_body_runtime(
            hero,
            OwnerBodySpawn {
                controller: state.owner,
                entity: id.entity,
                body_filter: crate::match_scene::HERO_BIT | team_bit(team).unwrap(),
                slot: state.slot,
                frame,
                pose: mover.pose(),
                eye_position: None,
                quanta: RETAIL_QUANTA,
                skin: 0,
            },
        )
        .unwrap();
    let next = PlayerBodyState::new(
        id,
        state.owner,
        state.slot,
        team,
        hero.guid,
        mover,
        runtime,
        frame,
        None,
    )
    .with_body_template(hero.body);
    scene.simulation_mut().spawn_player_body(next).unwrap();
    assert!(scene.simulation().player_body(old).is_none());
    scene.simulation_mut().step_room_membership(frame).unwrap();
    id
}

#[test]
#[ignore = "tier:t3a-runtime: requires the generated 104319 spawn room placement bindings"]
fn practice_range_prompt_uses_its_own_live_provider_gate() {
    let Contract { input, expected } = contract();
    let runtime = crate::test_support::runtime::shared_runtime_104319();
    let map = runtime
        .maps()
        .game_map(
            crate::game_content::PRACTICE_RANGE_MAP,
            PRACTICE_RANGE_MODE,
            "Practice Range",
            false,
            &[6, 6],
        )
        .unwrap();
    let mut scene = runtime.scene_assets().prepare(map).unwrap();
    let viewer = PlayerAppearance {
        entity: OWNER,
        slot: 0,
        team: 0,
        card: &PlayerCard::default(),
    };
    let frame = FIRST_TICK + 1;
    let owner = join(&mut scene, &viewer, frame, Duration::ZERO);
    let id = owner.active_body_id().unwrap();
    assert_eq!(status(&scene, id), expected.inside);
    let primary = publications(&mut scene, frame)
        .into_iter()
        .find(|p| addressed(p, id))
        .unwrap();
    let mut other = primary.clone();
    other.source.entity ^= 1;
    other.started_ms += 1;
    assert_eq!(
        other
            .message
            .parameters
            .insert(input.prompt_slot, ScriptValue::Bool(false)),
        Some(ScriptValue::Bool(true))
    );

    // Overlap, cross the first boundary, then remove the last addressed source.
    // The room may resample more than once in the same frame.
    let mut check = |snapshot: &[RoomPublication], want| {
        let body = scene.simulation_mut().player_body_mut(id).unwrap();
        body.runtime
            .as_mut()
            .unwrap()
            .reconcile_room_membership(snapshot, frame, true)
            .unwrap();
        assert_eq!(status(&scene, id), want);
    };
    check(&[other.clone(), primary.clone()], expected.inside);
    check(std::slice::from_ref(&other), expected.prompt_disabled);
    other.recipients = Some(vec![OWNER]);
    check(&[other], expected.outside);
    let mut changed = primary.clone();
    assert_eq!(
        changed
            .message
            .parameters
            .insert(input.qualification_slot, ScriptValue::Bool(false)),
        Some(ScriptValue::Bool(true))
    );
    check(&[changed], expected.qualification_disabled);
    check(&[], expected.outside);
    check(&[primary], expected.inside);
}

#[test]
#[ignore = "tier:t3a-runtime: requires the generated 104319 spawn room placement bindings"]
fn nepal_crossing_and_replacement_keep_membership_per_recipient() {
    let Contract { input, expected } = contract();
    let runtime = crate::test_support::runtime::shared_runtime_104319();
    let map = runtime
        .maps()
        .game_map(
            0x0800_0000_0000_04B7,
            MODE_CONTROL,
            "Control",
            false,
            &[6, 6],
        )
        .unwrap();
    let mut scene = runtime
        .scene_assets()
        .prepare_custom(map, 0, START_IMMEDIATELY)
        .unwrap();
    let step = Duration::from_millis(input.step_ms);
    let mut frame = FIRST_TICK;
    let mut now = Duration::ZERO;
    let settle = |scene: &mut PreparedScene, frame: u32, now| {
        scene.advance_custom_mode(now, [1, 1]).unwrap();
        let (sim, queries) = scene.bot_simulation();
        sim.finish_tick(&queries, frame, now).unwrap();
    };
    for seconds in [0, 30, 60, 90] {
        frame += 1;
        now = Duration::from_secs(seconds);
        settle(&mut scene, frame, now);
    }
    let card = PlayerCard::default();
    let viewer = |entity, slot, team| PlayerAppearance {
        entity,
        slot,
        team,
        card: &card,
    };
    let owner = viewer(OWNER, 0, 0);
    let mut delivery = join(&mut scene, &owner, frame, now);
    let id = delivery.active_body_id().unwrap();
    assert_eq!(status(&scene, id), expected.inside);
    let ally = join(&mut scene, &viewer(OWNER + 0x100, 1, 0), frame, now)
        .active_body_id()
        .unwrap();
    let enemy = join(&mut scene, &viewer(OWNER + 0x200, 2, 1), frame, now)
        .active_body_id()
        .unwrap();
    let pose = scene.simulation().player_body(id).unwrap().mover.pose();
    let move_to = |scene: &mut PreparedScene, body, position| {
        let state = scene.simulation().player_body(body).unwrap();
        let mover = scene
            .player_spawn_mover_at(state.body_template, state.team, position, pose.yaw)
            .unwrap();
        scene.simulation_mut().player_body_mut(body).unwrap().mover = mover;
    };
    move_to(&mut scene, ally, pose.position);
    move_to(&mut scene, enemy, pose.position);
    let advance = |scene: &mut PreparedScene, frame: &mut u32, now: &mut Duration| {
        *frame += 1;
        *now += step;
        settle(scene, *frame, *now);
    };
    let hp = |scene: &PreparedScene, body| {
        scene
            .simulation()
            .player_body(body)
            .unwrap()
            .vitals()
            .unwrap()
            .total()
    };
    let full = hp(&scene, id);
    advance(&mut scene, &mut frame, &mut now);
    assert_eq!(hp(&scene, id), full);
    assert_eq!(status(&scene, id), expected.inside);
    assert_eq!(status(&scene, ally), expected.inside);
    assert_eq!(status(&scene, enemy), expected.outside);
    let inside = publications(&mut scene, frame);
    let source = inside
        .iter()
        .find(|p| addressed(p, id) && addressed(p, ally))
        .unwrap()
        .source;
    assert!(inside.iter().all(|p| !addressed(p, enemy)));

    // Move just one recipient out. No input commands arrive while the room ticks.
    let mut outside = pose.position;
    outside[1] += input.outside_vertical_offset;
    move_to(&mut scene, id, outside);
    advance(&mut scene, &mut frame, &mut now);
    let retained = publications(&mut scene, frame);
    assert!(
        retained
            .iter()
            .any(|p| p.source == source && addressed(p, ally))
    );
    assert!(
        retained
            .iter()
            .all(|p| !addressed(p, id) && !addressed(p, enemy))
    );
    for body in [id, ally, enemy] {
        scene
            .simulation_mut()
            .damage_player_body_by_wire(
                body,
                input.damage,
                Death {
                    time: now.as_secs_f64(),
                    frame,
                    killer: 0,
                },
                None,
            )
            .unwrap();
    }
    let wounded = [id, ally, enemy].map(|body| hp(&scene, body));
    assert!(wounded.iter().all(|&health| health < full));
    // The health branch settles whole pulses. Track the ally's independent
    // cadence before the owner returns, including frames with no settlement.
    let pulse_ticks = u32::try_from(expected.pulse_ms / input.step_ms).unwrap();
    assert_eq!(u64::from(pulse_ticks) * input.step_ms, expected.pulse_ms);
    assert_eq!(input.ticks, 2 * pulse_ticks);
    let pulse =
        expected.healing_per_second * Duration::from_millis(expected.pulse_ms).as_secs_f64();
    let mut pulses = Vec::new();
    for _ in 0..input.ticks {
        let before = hp(&scene, ally);
        advance(&mut scene, &mut frame, &mut now);
        let received = hp(&scene, ally) - before;
        if received != 0.0 {
            assert!(
                (received - pulse).abs() < 0.01,
                "frame {frame} healed {received}"
            );
            pulses.push(frame);
        }
    }
    assert_eq!(pulses.len(), 2);
    assert_eq!(pulses[1] - pulses[0], pulse_ticks);
    let next_pulse = pulses[1] + pulse_ticks;
    let gain = expected.healing_per_second * step.as_secs_f64() * f64::from(input.ticks);
    assert_eq!(status(&scene, id), expected.outside);
    assert_eq!(hp(&scene, id), wounded[0]);
    assert!((hp(&scene, ally) - wounded[1] - gain).abs() < 0.01);
    assert_eq!(hp(&scene, enemy), wounded[2]);
    move_to(&mut scene, id, pose.position);
    let before_return = hp(&scene, ally);
    advance(&mut scene, &mut frame, &mut now);
    let on_return = if frame == next_pulse { pulse } else { 0.0 };
    assert!((hp(&scene, ally) - before_return - on_return).abs() < 0.01);
    assert_eq!(status(&scene, id), expected.inside);

    let times = clocks(&scene);
    assert!(!times.is_empty());
    let ally_health = hp(&scene, ally);
    let hero = scene.heroes().get(CASSIDY).unwrap().clone();
    delivery
        .switch(
            &mut scene,
            &owner,
            frame,
            RETAIL_QUANTA,
            OWNER | 2,
            (&hero, SkinTheme::default()),
        )
        .unwrap();
    let replacement = delivery.active_body_id().unwrap();
    assert!(replacement.generation > id.generation);
    assert!(scene.simulation().player_body(id).is_none());
    assert!(!scene.player_in_spawn_room(id.entity));
    assert_eq!(status(&scene, replacement), expected.inside);
    let replaced = publications(&mut scene, frame);
    assert!(replaced.iter().any(|p| addressed(p, replacement)));
    assert!(
        replaced
            .iter()
            .all(|p| !addressed(p, id) && !addressed(p, enemy))
    );
    assert_eq!(status(&scene, ally), expected.inside);
    assert_eq!(status(&scene, enemy), expected.outside);

    // Same tick, same wire, same pose and hero, but a new ECS body on the
    // other team. It cannot inherit the retired generation's membership.
    let opponent = replace_at_same_wire(&mut scene, replacement, 1, frame);
    assert_eq!(status(&scene, opponent), expected.outside);
    assert!(
        publications(&mut scene, frame)
            .iter()
            .all(|p| !addressed(p, opponent))
    );
    let friendly = replace_at_same_wire(&mut scene, opponent, 0, frame);
    assert_eq!(status(&scene, friendly), expected.inside);
    assert_eq!(hp(&scene, ally), ally_health);
    assert_eq!(clocks(&scene), times);
    for _ in 0..pulse_ticks {
        let before = hp(&scene, ally);
        advance(&mut scene, &mut frame, &mut now);
        let received = hp(&scene, ally) - before;
        if frame == next_pulse || frame == next_pulse + pulse_ticks {
            assert!(
                (received - pulse).abs() < 0.01,
                "frame {frame} healed {received}"
            );
        } else {
            assert_eq!(received, 0.0, "unexpected healing at frame {frame}");
        }
        assert_eq!(status(&scene, friendly), expected.inside);
        assert_eq!(status(&scene, enemy), expected.outside);
        assert_eq!(hp(&scene, enemy), wounded[2]);
    }
    assert!((hp(&scene, ally) - ally_health - pulse).abs() < 0.01);
}
