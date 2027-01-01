use super::*;
use crate::{
    game_clock::TICK_PERIOD,
    game_content::{JUNKENSTEIN_MAP, JunkensteinCard, MapCatalog},
    vitals::Death,
};

const DVA_HERO: u64 = 0x02e0_0000_0000_007a;
const DVA_MEKA_BODY: u64 = 0x0400_0000_0000_0407;
const DVA_PILOT_BODY: u64 = 0x0400_0000_0000_040a;
const DVA_PILOT_GRAPH: u32 = 618;
const DVA_CAMERA_ATTACH_STATE: u16 = 8;

fn has_pilot_camera_lock(body: &PlayerBodyState) -> bool {
    let Some(snapshot) = body.runtime.as_ref().and_then(|rt| rt.snapshot()) else {
        return false;
    };
    snapshot.instances.values().any(|instance| {
        instance.graph == DVA_PILOT_GRAPH
            && instance
                .states
                .get(&DVA_CAMERA_ATTACH_STATE)
                .is_some_and(|state| state.active)
    })
}

#[test]
#[ignore = "tier:t3a-runtime: requires local 104319 runtime"]
fn prepared_dva_spawns_into_meka_without_black_screen_in_practice_and_junkenstein() {
    let runtime_dir = crate::test_support::runtime::shared_runtime_104319()
        .root_dir()
        .to_path_buf();
    let assets = crate::test_support::runtime::shared_runtime_104319().scene_assets();

    // 1. Practice Range spawn: Pilot D.Va immediately swaps pre-wire to MEKA (600 HP).
    let mut practice = assets.prepare(GameMap::practice_range()).unwrap();
    let viewer = PlayerAppearance {
        entity: OWNER,
        slot: 0,
        team: 0,
        card: &PlayerCard::default(),
    };
    let (mut world, id, mut tick) =
        select_practice_hero(&mut practice, &viewer, DVA_HERO, &mut GameEgress::default());
    {
        let body = practice.simulation().player_body(id).unwrap();
        assert_eq!(
            body.body_template, DVA_MEKA_BODY,
            "D.Va should spawn pre-wire into MEKA (0x0407), got {:016X}",
            body.body_template
        );
        let max_hp = body.vitals().map_or(0.0, |v| v.maximum());
        assert!(
            (max_hp - 600.0).abs() < 1e-3,
            "D.Va MEKA should have 600 total HP (300 HP + 300 Armor), got {max_hp}"
        );
        assert!(
            !has_pilot_camera_lock(body),
            "MEKA body must not hold Pilot D.Va camera-attach state 8"
        );
    }

    // 2. Lethal damage (0 HP MEKA): ejects to Pilot D.Va (150 HP) without recording a player death
    //    or spawning a Self-Destruct bomb, and Pilot D.Va stays out of MEKA without black screen.
    tick += 1;
    let now = TICK_PERIOD * tick;
    let damaged = practice
        .simulation_mut()
        .apply_test_damage(
            id.entity,
            700.0,
            Death {
                time: now.as_secs_f64(),
                frame: tick,
                killer: 0,
            },
            now,
        )
        .unwrap();
    assert!(damaged, "lethal test damage should apply to MEKA");
    assert!(
        practice.simulation_mut().take_player_deaths().is_empty(),
        "0-HP MEKA destruction must eject to Pilot instead of killing the player"
    );
    world
        .advance_body_swap(&mut practice, &viewer, tick, RETAIL_QUANTA, now)
        .unwrap();
    let pilot_id = world
        .active_body_id()
        .expect("active Pilot D.Va body after demech");
    assert_ne!(pilot_id, id);
    assert_eq!(
        practice.simulation().active_room_pets(),
        0,
        "0-HP MEKA destruction must not leave an unpossessed MEKA pet"
    );
    {
        let pilot = practice.simulation().player_body(pilot_id).unwrap();
        assert_eq!(
            pilot.body_template, DVA_PILOT_BODY,
            "demech should transfer to Pilot D.Va (0x040A), got {:016X}",
            pilot.body_template
        );
        let max_hp = pilot.vitals().map_or(0.0, |v| v.maximum());
        assert!(
            (max_hp - 150.0).abs() < 1e-3,
            "Pilot D.Va should have 150 HP, got {max_hp}"
        );
        assert!(
            !has_pilot_camera_lock(pilot),
            "ejected Pilot D.Va must not activate Graph 618 state 8 camera lock"
        );
    }
    // Advance several frames: Pilot must NOT auto-respawn a free MEKA.
    for _ in 0..5 {
        tick += 1;
        let step_now = TICK_PERIOD * tick;
        practice
            .simulation_mut()
            .prepare_movement_frame(tick)
            .unwrap();
        practice
            .simulation_mut()
            .prepare_spatial_frame(tick)
            .unwrap();
        world
            .advance_body_swap(&mut practice, &viewer, tick, RETAIL_QUANTA, step_now)
            .unwrap();
    }
    assert_eq!(
        practice
            .simulation()
            .player_body(world.active_body_id().unwrap())
            .unwrap()
            .body_template,
        DVA_PILOT_BODY,
        "Pilot D.Va must remain on foot after ejecting instead of re-spawning MEKA"
    );

    // 3. Self-Destruct (Q / button 37) on a fresh Practice Range MEKA: allow Graph 630's 1.0s
    //    cockpit entry lock (630:57 -> 56) and 0.1s startup wait (630:52) to complete, charge
    //    ult to 100%, press Q, and verify immediate eject MEKA -> Pilot D.Va + 1 Self-Destruct bomb.
    let mut ult_scene = assets.prepare(GameMap::practice_range()).unwrap();
    let (mut ult_world, _, mut ult_tick) = charged_meka(&mut ult_scene, &viewer);
    let ult_mask = crate::script_runtime::held_button_mask(37).unwrap();
    let mut ejected_by_ult = false;
    for step in 0..20 {
        ult_tick += 1;
        let step_now = TICK_PERIOD * ult_tick;
        let command = Command {
            frame: ult_tick,
            buttons: if step < 3 { ult_mask } else { 0 },
            ..Command::default()
        };
        advance_meka_command(&mut ult_scene, &viewer, &mut ult_world, command);
        ult_world
            .advance_body_swap(&mut ult_scene, &viewer, ult_tick, RETAIL_QUANTA, step_now)
            .unwrap();
        if let Some(current_id) = ult_world.active_body_id() {
            if ult_scene
                .simulation()
                .player_body(current_id)
                .is_some_and(|b| b.body_template == DVA_PILOT_BODY)
            {
                ejected_by_ult = true;
                break;
            }
        }
    }
    assert!(
        ejected_by_ult,
        "D.Va Self-Destruct (button 37) should eject MEKA -> Pilot D.Va"
    );
    assert_eq!(
        ult_scene.simulation().active_room_pets(),
        1,
        "D.Va Self-Destruct eject should retain the unpossessed MEKA (.003) entity running 0x0b2f"
    );

    // 4. Junkenstein's Revenge spawn: D.Va also swaps pre-wire into MEKA with 600 HP and no camera lock.
    let card = JunkensteinCard::from_index(0x3c).unwrap();
    let junkenstein_map = MapCatalog::load(runtime_dir.join("data/game_maps_174.json"))
        .unwrap()
        .game_map(
            JUNKENSTEIN_MAP,
            card.mode,
            "Junkenstein's Revenge",
            false,
            &[4, 0],
        )
        .unwrap();
    let mut junkenstein = assets
        .prepare_junkenstein(junkenstein_map, card, 0)
        .unwrap();
    let (_j_world, j_id, _j_tick) = select_practice_hero(
        &mut junkenstein,
        &viewer,
        DVA_HERO,
        &mut GameEgress::default(),
    );
    let j_body = junkenstein.simulation().player_body(j_id).unwrap();
    assert_eq!(j_body.body_template, DVA_MEKA_BODY);
    assert!((j_body.vitals().map_or(0.0, |v| v.maximum()) - 600.0).abs() < 1e-3);
    assert!(!has_pilot_camera_lock(j_body));
}

fn advance_meka_command(
    scene: &mut PreparedScene,
    viewer: &PlayerAppearance<'_>,
    world: &mut WorldDelivery,
    command: Command,
) {
    let tick = command.frame;
    scene.simulation_mut().prepare_movement_frame(tick).unwrap();
    scene.simulation_mut().prepare_spatial_frame(tick).unwrap();
    world.queue_commands(tick, &[command]);
    world
        .advance_input(scene, viewer, RETAIL_QUANTA, 16)
        .unwrap();
}

fn charged_meka(
    scene: &mut PreparedScene,
    viewer: &PlayerAppearance<'_>,
) -> (WorldDelivery, BodyId, u32) {
    let (mut world, _, mut tick) =
        select_practice_hero(scene, viewer, DVA_HERO, &mut GameEgress::default());
    for _ in 0..70 {
        tick += 1;
        advance_meka_command(
            scene,
            viewer,
            &mut world,
            Command {
                frame: tick,
                ..Command::default()
            },
        );
        world
            .advance_body_swap(scene, viewer, tick, RETAIL_QUANTA, TICK_PERIOD * tick)
            .unwrap();
    }
    let active = world.active_body_id().unwrap();
    scene
        .simulation_mut()
        .player_body_mut(active)
        .unwrap()
        .runtime
        .as_mut()
        .unwrap()
        .set_ult_charge_percent(100.0)
        .unwrap();
    (world, active, tick)
}

fn center_hazard(scene: &mut PreparedScene, body: BodyId, radius: f64) {
    let map = scene.map().map_guid;
    let feet = scene
        .simulation()
        .player_body(body)
        .unwrap()
        .mover
        .pose()
        .position;
    let catalog = crate::map_environment::EnvironmentCatalog::from_json(
        &json!({
            "version": 1,
            "maps": { format!("0x{map:016X}"): {
                "lethal_volumes": [{
                    "min": feet.map(|v| v - radius),
                    "max": feet.map(|v| v + radius)
                }]
            }}
        })
        .to_string(),
    )
    .unwrap();
    scene.simulation_mut().set_environment(catalog.for_map(map));
}

#[test]
#[ignore = "tier:t3a-runtime: requires local 104319 runtime"]
fn prepared_boundary_death_beats_queued_transfer_without_blocking_reselection_or_leave() {
    let case: Json = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/boundary-body-transfer-v1.json"
    )))
    .unwrap();
    assert_eq!(case["case_id"], "boundary-body-transfer-v1");
    let input = &case["input"];
    let expected = &case["expected"];
    let assets = crate::test_support::runtime::shared_runtime_104319().scene_assets();
    let viewer = PlayerAppearance {
        entity: OWNER,
        slot: 0,
        team: 0,
        card: &PlayerCard::default(),
    };
    let ult = crate::script_runtime::held_button_mask(37).unwrap();
    let command = |frame, step| Command {
        frame,
        buttons: if step < 3 { ult } else { 0 },
        ..Command::default()
    };
    // Measure the first successful transfer on a safe body. Replay the same
    // input through the same command, inserting a hazard before combat settles.
    let transfer_step = {
        let mut scene = assets.prepare(GameMap::practice_range()).unwrap();
        let (mut world, id, mut tick) = charged_meka(&mut scene, &viewer);
        let step = (0..20)
            .find(|&step| {
                tick += 1;
                let now = TICK_PERIOD * tick;
                advance_meka_command(&mut scene, &viewer, &mut world, command(tick, step));
                let (room, queries) = scene.bot_simulation();
                room.finish_tick(&queries, tick, now).unwrap();
                world
                    .advance_body_swap(&mut scene, &viewer, tick, RETAIL_QUANTA, now)
                    .unwrap();
                world.active_body_id() != Some(id)
            })
            .expect("live script requested a transfer");
        let pilot = world.active_body_id().unwrap();
        assert_eq!(
            scene.simulation().player_body(pilot).unwrap().body_template,
            DVA_PILOT_BODY
        );
        assert_eq!(
            scene.simulation().active_room_pets(),
            expected["safe_detached_bodies"].as_u64().unwrap() as usize
        );
        assert!(scene.simulation_mut().take_player_deaths().is_empty());
        step
    };
    for leave in [false, true] {
        let mut scene = assets.prepare(GameMap::practice_range()).unwrap();
        let (mut world, id, mut tick) = charged_meka(&mut scene, &viewer);
        for step in 0..=transfer_step {
            tick += 1;
            let now = TICK_PERIOD * tick;
            advance_meka_command(&mut scene, &viewer, &mut world, command(tick, step));
            if step == transfer_step {
                center_hazard(&mut scene, id, input["half_extent"].as_f64().unwrap());
            }
            let (room, queries) = scene.bot_simulation();
            room.finish_tick(&queries, tick, now).unwrap();
            if step < transfer_step {
                world
                    .advance_body_swap(&mut scene, &viewer, tick, RETAIL_QUANTA, now)
                    .unwrap();
                assert_eq!(world.active_body_id(), Some(id));
            }
        }
        let now = TICK_PERIOD * tick;
        let due = now + Duration::from_millis(input["respawn_delay_ms"].as_u64().unwrap());
        let deaths = scene.simulation_mut().take_player_deaths();
        assert_eq!(
            deaths.len(),
            expected["boundary_deaths"].as_u64().unwrap() as usize
        );
        assert_eq!((deaths[0].owner, deaths[0].body), (OWNER, id));
        scene.simulation_mut().schedule_player_respawn(id, due);
        for frame in [tick, tick + 1] {
            world
                .advance_body_swap(
                    &mut scene,
                    &viewer,
                    frame,
                    RETAIL_QUANTA,
                    TICK_PERIOD * frame,
                )
                .unwrap();
            assert_eq!(world.active_body_id(), Some(id));
            assert_eq!(scene.simulation().pending_player_respawn(id), Some(due));
            assert_eq!(
                scene.simulation().active_room_pets(),
                expected["boundary_detached_bodies"].as_u64().unwrap() as usize
            );
        }
        if leave {
            assert_eq!(scene.simulation_mut().retire_player_owner(OWNER), Some(id));
            assert_eq!(scene.simulation_mut().retire_player_owner(OWNER), None);
            assert!(scene.simulation().player_body_by_owner(OWNER).is_none());
        } else {
            world.queue_game_message(tick + 2, now + TICK_PERIOD * 2, pick_hero(OWNER, SOLDIER));
            world
                .advance_input(&mut scene, &viewer, RETAIL_QUANTA, 16)
                .unwrap();
            let fresh = scene.simulation().player_body_by_owner(OWNER).unwrap();
            assert_ne!(fresh.id, id);
            assert_eq!(fresh.hero, SOLDIER);
            assert!(fresh.alive());
        }
        assert!(scene.simulation().player_body(id).is_none());
        assert_eq!(scene.simulation().pending_player_respawn(id), None);
    }
}
