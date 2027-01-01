use super::*;
use crate::{
    commands::{FIRE, SECONDARY},
    game_heroes::HeroCatalog,
    script_player::fixture_body_factory,
};

#[derive(serde::Deserialize)]
struct Contract {
    input: Timing,
    expected: Expected,
}

#[derive(serde::Deserialize)]
struct Timing {
    pick_offset: u32,
    follow_up_offset: u32,
    first_command_offset: u32,
}

#[derive(serde::Deserialize)]
struct Expected {
    recovered_fire_frames: usize,
}

fn contract() -> Contract {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/owner-command-handoff-v1.json"
    ))
    .unwrap()
}

fn viewer(card: &PlayerCard) -> PlayerAppearance<'_> {
    PlayerAppearance {
        entity: OWNER,
        slot: 0,
        team: 0,
        card,
    }
}

fn setup() -> (PreparedScene, WorldDelivery) {
    let catalog = serde_json::json!({
        format!("0x{SOLDIER:016X}"): {
            "name": "First", "class": "Damage", "body": "0x0400000000000001"
        },
        format!("0x{CASSIDY:016X}"): {
            "name": "Replacement", "class": "Damage", "body": "0x0400000000000001"
        }
    });
    let mut scene = PreparedScene::fixture_for_owner_admission(
        HeroCatalog::from_json(&catalog.to_string()).unwrap(),
    );
    let (factory, _) = fixture_body_factory();
    scene.owner_body_factory = Some(Arc::new(move |_, spawn, setup| {
        Ok(Some(Box::new(factory.start_with_setup(spawn, setup)?)))
    }));
    let mut world = WorldDelivery::new(OWNER);
    world.started = Some(FIRST_TICK);
    world.created.insert(OWNER);
    world
        .controller
        .full_owner(FIRST_TICK, |_| Ok(crate::bits::BitWriter::new()))
        .unwrap();
    world.queue_game_message(FIRST_TICK, Duration::ZERO, pick_hero(OWNER, SOLDIER));
    pump(&mut world, &mut scene, 1, 1);
    assert_eq!(world.body.unwrap().hero, SOLDIER);
    (scene, world)
}

fn pump(world: &mut WorldDelivery, scene: &mut PreparedScene, budget: usize, expected: usize) {
    let card = PlayerCard::default();
    assert_eq!(
        world
            .advance_input(scene, &viewer(&card), RETAIL_QUANTA, budget)
            .unwrap(),
        (expected, false)
    );
    assert!(world.owner_script_fault.is_none());
}

fn command(frame: u32, buttons: u32) -> Command {
    Command {
        buttons,
        ..forward(frame)
    }
}

#[test]
fn same_burst_pick_rechecks_stale_fire_before_the_first_mover_pose() {
    let timing = contract().input;
    let pick = FIRST_TICK + timing.pick_offset;
    let next = FIRST_TICK + timing.follow_up_offset;
    for include_fresh in [false, true] {
        let (mut scene, mut world) = setup();
        let old = world.active_body_id().unwrap();
        let mut batch = vec![command(pick - 1, FIRE), command(pick, FIRE)];
        if include_fresh {
            batch.push(command(next, SECONDARY));
        }
        world.queue_game_message(pick, Duration::ZERO, pick_hero(OWNER, CASSIDY));
        world.queue_commands(pick, &batch);
        pump(&mut world, &mut scene, 1, 1);
        let new = world.active_body_id().unwrap();
        assert!(new.generation > old.generation);
        assert_eq!(world.body.unwrap().hero, CASSIDY);
        assert_eq!(world.input.processed, None);
        assert_eq!(world.input.first_admitted, include_fresh.then_some(next));
        assert_eq!(world.input.admitted, include_fresh.then_some(next));
        assert_eq!(world.command_ack(pick), pick);
        assert_eq!(world.has_input_work(), include_fresh);
        // The retransmission must obey the same boundary as the queued burst.
        world.queue_commands(next, &[command(pick, FIRE), command(next, SECONDARY)]);
        for frame in pick + 1..next {
            pump(&mut world, &mut scene, 1, 1);
            let state = scene.simulation().player_body(new).unwrap();
            assert_eq!(state.frame, frame);
            assert_eq!(state.mover.pose().frame, None);
            assert_eq!(state.pending_pressed_buttons, 0);
            assert_eq!(world.input.processed, None);
        }
        pump(&mut world, &mut scene, 1, 1);
        pump(&mut world, &mut scene, 16, 0);
        let state = scene.simulation().player_body(new).unwrap();
        assert_eq!(state.mover.pose().frame, Some(next));
        assert_eq!(state.last_buttons, SECONDARY);
        assert_eq!(state.pending_pressed_buttons, SECONDARY);
        assert_eq!(state.pending_released_buttons, 0);
        assert_eq!(world.command_ack(next + 1), next);
    }
}

#[test]
fn rejected_hero_startup_keeps_the_old_clock_fire_and_release() {
    let timing = contract().input;
    let pick = FIRST_TICK + timing.pick_offset;
    let (mut scene, mut world) = setup();
    let old = world.active_body_id().unwrap();
    scene.owner_body_factory = Some(Arc::new(|_, _, _| {
        Err(io::Error::other("rejected startup"))
    }));
    world.queue_game_message(pick, Duration::ZERO, pick_hero(OWNER, CASSIDY));
    world.queue_commands(pick, &[command(pick, FIRE), command(pick + 1, 0)]);
    pump(&mut world, &mut scene, 1, 1);
    assert_eq!(world.active_body_id(), Some(old));
    assert_eq!(world.input.first_admitted, Some(pick));
    let steps = usize::try_from(timing.pick_offset).unwrap();
    pump(&mut world, &mut scene, steps, steps);
    assert_eq!(
        scene.simulation().player_body(old).unwrap().last_buttons,
        FIRE
    );
    pump(&mut world, &mut scene, 1, 1);
    let state = scene.simulation().player_body(old).unwrap();
    assert_eq!(state.last_buttons, 0);
    assert_eq!(state.pending_pressed_buttons, FIRE);
    assert_eq!(state.pending_released_buttons, FIRE);
    assert_eq!(world.input.processed, Some(pick + 1));
}

#[test]
fn processed_input_continues_across_a_pick_without_replaying_the_old_mover() {
    let Contract { input, expected } = contract();
    let first = FIRST_TICK + input.first_command_offset;
    let pick = FIRST_TICK + input.pick_offset;
    let next = FIRST_TICK + input.follow_up_offset;
    let (mut scene, mut world) = setup();
    world.queue_commands(first, &[command(first, FIRE)]);
    pump(&mut world, &mut scene, 1, 1);
    world.queue_game_message(pick, Duration::ZERO, pick_hero(OWNER, CASSIDY));
    world.queue_commands(pick, &[command(first, FIRE), command(first + 1, FIRE)]);
    pump(&mut world, &mut scene, 1, 1);
    let new = world.active_body_id().unwrap();
    assert_eq!(world.body.unwrap().hero, CASSIDY);
    let state = scene.simulation().player_body(new).unwrap();
    assert_eq!(state.last_buttons, 0);
    assert_eq!(state.frame, first);
    pump(&mut world, &mut scene, 1, 1);
    pump(&mut world, &mut scene, 16, 0);
    assert_eq!(world.command_ack(next), first + 1);
    world.queue_commands(next, &[command(next, SECONDARY)]);
    for _ in 0..expected.recovered_fire_frames {
        pump(&mut world, &mut scene, 1, 1);
        assert_eq!(
            scene.simulation().player_body(new).unwrap().last_buttons,
            FIRE
        );
        assert_eq!(world.command_ack(next), first + 1);
    }
    pump(&mut world, &mut scene, 1, 1);
    let state = scene.simulation().player_body(new).unwrap();
    assert_eq!(state.last_buttons, SECONDARY);
    assert_eq!(state.pending_pressed_buttons, FIRE | SECONDARY);
    assert_eq!(state.pending_released_buttons, FIRE);
    assert_eq!(world.command_ack(next), next);
}

fn split_release() -> (PreparedScene, WorldDelivery, BodyId, u32) {
    let Contract { input, expected } = contract();
    let first = FIRST_TICK + input.first_command_offset;
    let release = FIRST_TICK + input.follow_up_offset;
    let (mut scene, mut world) = setup();
    let old = world.active_body_id().unwrap();
    world.queue_commands(first, &[command(first, FIRE)]);
    pump(&mut world, &mut scene, 1, 1);
    world.queue_commands(
        release,
        &[command(release, 0), command(release + 1, SECONDARY)],
    );
    pump(&mut world, &mut scene, 1, 1);
    assert!(world.input.has_partial_command());
    assert_eq!(world.input.processed, Some(first));
    assert_eq!(
        release - first - 2,
        u32::try_from(expected.recovered_fire_frames).unwrap()
    );
    (scene, world, old, release)
}

fn finish_release(scene: &mut PreparedScene, world: &mut WorldDelivery, old: BodyId, release: u32) {
    assert_eq!(world.active_body_id(), Some(old));
    for _ in 0..contract().expected.recovered_fire_frames {
        pump(world, scene, 1, 1);
        assert_eq!(
            scene.simulation().player_body(old).unwrap().last_buttons,
            FIRE
        );
    }
    pump(world, scene, 1, 1);
    let state = scene.simulation().player_body(old).unwrap();
    assert_eq!(state.last_buttons, 0);
    assert_eq!(state.pending_released_buttons, FIRE);
    assert_eq!(world.input.processed, Some(release));
    assert!(world.has_input_work());
    assert!(!world.input.has_partial_command());
}

fn check_replacement(
    scene: &mut PreparedScene,
    world: &mut WorldDelivery,
    old: BodyId,
    release: u32,
) {
    let new = world.active_body_id().unwrap();
    assert!(new.generation > old.generation);
    assert!(scene.simulation().player_body(old).is_none());
    assert_eq!(scene.simulation().player_body(new).unwrap().last_buttons, 0);
    pump(world, scene, 1, 1);
    let state = scene.simulation().player_body(new).unwrap();
    assert_eq!(state.last_buttons, SECONDARY);
    assert_eq!(state.pending_pressed_buttons, SECONDARY);
    assert_eq!(state.pending_released_buttons, 0);
    assert_eq!(world.input.processed, Some(release + 1));
    assert!(!world.has_input_work());
}

#[test]
fn assembly_selection_waits_for_the_old_movers_release_but_not_unstarted_commands() {
    let (mut scene, mut world, old, release) = split_release();
    world.assembly_choice = Some(CASSIDY);
    world.custom_mode_view = Some((MatchPhase::Setup, 0));
    let select = |world: &mut WorldDelivery, scene: &mut PreparedScene| {
        world
            .advance_assembly_selection(
                scene,
                &viewer(&PlayerCard::default()),
                release,
                RETAIL_QUANTA,
                Duration::ZERO,
            )
            .unwrap();
    };
    select(&mut world, &mut scene);
    assert_eq!(world.assembly_choice, Some(CASSIDY));
    finish_release(&mut scene, &mut world, old, release);
    select(&mut world, &mut scene);
    assert_eq!(world.assembly_choice, None);
    assert_eq!(world.body.unwrap().hero, CASSIDY);
    check_replacement(&mut scene, &mut world, old, release);
}

#[cfg(feature = "lua-mods")]
fn request_mod_change(scene: &mut PreparedScene, text: &str, tick: u32) {
    use crate::mod_script::ModHost;
    let script = r#"
        return {
            abi = 3,
            info = { name = "Fixture", version = "1.0", author = "Test", description = "Input" },
            on_chat = function(ctx, sender, text, world)
                if text == "gold" then
                    return {{ kind = "set_weapon_skin", entity = ctx.sender_entity, golden = true }}
                end
                return {{ kind = "set_hero", entity = ctx.sender_entity, hero = text }}
            end
        }
    "#;
    let host = ModHost::from_source("input.lua", script).unwrap();
    let (map, mode) = (scene.map().map_guid, scene.map().mode_guid);
    let room = scene.simulation_mut();
    room.attach_mod_host(Arc::new(Mutex::new(host)), map, mode);
    let replies = room.mod_dispatch_chat_from(Some(OWNER), "Fixture", text, tick, Duration::ZERO);
    assert!(replies.is_empty());
}

#[cfg(feature = "lua-mods")]
#[test]
fn mod_hero_and_skin_changes_wait_without_consuming_the_request_during_recovery() {
    for skin in [false, true] {
        let (mut scene, mut world, old, release) = split_release();
        let target = format!("0x{CASSIDY:016X}");
        request_mod_change(&mut scene, if skin { "gold" } else { &target }, release);
        let change = |world: &mut WorldDelivery, scene: &mut PreparedScene| {
            let card = PlayerCard::default();
            let viewer = viewer(&card);
            if skin {
                world.advance_mod_skin_override(
                    scene,
                    &viewer,
                    release,
                    RETAIL_QUANTA,
                    Duration::ZERO,
                )
            } else {
                world.advance_mod_hero_switch(
                    scene,
                    &viewer,
                    release,
                    RETAIL_QUANTA,
                    Duration::ZERO,
                )
            }
            .unwrap();
        };
        change(&mut world, &mut scene);
        finish_release(&mut scene, &mut world, old, release);
        change(&mut world, &mut scene);
        assert_eq!(
            world.body.unwrap().hero,
            if skin { SOLDIER } else { CASSIDY }
        );
        assert_eq!(world.body.unwrap().skin.golden, skin);
        check_replacement(&mut scene, &mut world, old, release);
    }
}

#[cfg(feature = "lua-mods")]
#[test]
fn rejected_mod_hero_startup_preserves_the_original_wheel_queue() {
    let (mut scene, mut world) = setup();
    let old = world.active_body_id().unwrap();
    let tick = FIRST_TICK + 1;
    request_mod_change(&mut scene, &format!("0x{CASSIDY:016X}"), tick);
    assert!(world.input.push(InputWork::WheelAction {
        body: old,
        action: ClientWheelAction::synthetic(1),
        command_frame: None,
    }));
    let attempted = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&attempted);
    scene.owner_body_factory = Some(Arc::new(move |_, _, _| {
        flag.store(true, Ordering::Relaxed);
        Err(io::Error::other("rejected mod startup"))
    }));
    world
        .advance_mod_hero_switch(
            &mut scene,
            &viewer(&PlayerCard::default()),
            tick,
            RETAIL_QUANTA,
            Duration::ZERO,
        )
        .unwrap();
    assert!(attempted.load(Ordering::Relaxed));
    assert_eq!(world.active_body_id(), Some(old));
    assert!(
        matches!(world.input.work.front(), Some(InputWork::WheelAction { body, .. }) if *body == old)
    );
}
