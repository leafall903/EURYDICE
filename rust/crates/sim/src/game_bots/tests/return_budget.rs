use super::*;
use crate::{
    collision_cache::{CollisionCache, Mesh, Triangle},
    contact_hull::box_hull,
    contact_math::ContactFrame,
    contact_world::{StaticGeometry, StaticShape},
    game_content::{ObjectiveModel, PayloadRoute},
    pvp_mode::{EscortRound, PvpObjectiveRuntime},
    room_primitives::{DynamicBarrierRegistry, SplineNode, SplineSpeedCurve, SplineTrack},
    scene_assets::{MOVER_CATEGORY, PreparedScene, ReturnFrame},
};

#[derive(Deserialize)]
struct Contract {
    input: Input,
    expected: Expected,
}

#[derive(Deserialize)]
struct Input {
    lanes: [f64; 2],
    short_distance: f64,
    long_distance: f64,
    tactical_waypoint: [f64; 3],
    second_impulse: [f64; 3],
    gate_position: [f32; 3],
    gate_extents: [f32; 3],
    cart_positions: [[f64; 3]; 4],
    cart_radius: f32,
    tick_limit: u32,
}

#[derive(Deserialize)]
struct Expected {
    room_quota: usize,
    first_grants: [u32; 4],
    request_ticks: [u32; 4],
    charges: [usize; 4],
    settling_grants_with_waiter: [u32; 2],
    stale_path_invalidations: usize,
    arrival_radius: f64,
}

fn contract() -> Contract {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/bot-return-search-lease-v1.json"
    ))
    .unwrap()
}

fn displaced(entity: u32, x: f64, distance: f64) -> Bot {
    let mut bot = walker([0.0; 3]);
    let spawn = Arc::get_mut(&mut bot.spawn).unwrap();
    spawn.route.clear();
    spawn.position = [x, 0.0, 0.0];
    bot.entity = entity;
    bot.position = [x, 0.0, distance];
    bot.anchor_return = Some(spawn.position);
    bot
}

fn room(bots: Vec<Bot>) -> PreparedScene {
    let mut scene = PreparedScene::fixture_for_owner_admission_with_bots(Default::default(), bots);
    let cache = CollisionCache {
        header: serde_json::from_str(
            r#"{"meshes":[[4,2]],"hulls":0,"models":0,"placements":0,"identifiers":[]}"#,
        )
        .unwrap(),
        meshes: vec![Mesh {
            vertices: vec![
                [-12.0, 0.0, -8.0],
                [-12.0, 0.0, 28.0],
                [12.0, 0.0, 28.0],
                [12.0, 0.0, -8.0],
            ],
            triangles: [[0, 1, 2], [2, 3, 0]]
                .map(|corners| Triangle {
                    corners,
                    wings: [-1; 3],
                    mask: MOVER_CATEGORY,
                    surface: 0,
                })
                .to_vec(),
        }],
        hulls: vec![],
        models: vec![],
        placements: vec![],
    };
    scene.fixture_set_movement_probe(Arc::new(
        CollisionScene::movement_probe(&cache, &Default::default()).unwrap(),
    ));
    scene
}

fn step(scene: &mut PreparedScene, patrol: &PatrolScript, tick: u32) -> ReturnFrame {
    scene.step_bots(tick, patrol).unwrap();
    let work = scene.return_grid_work().unwrap();
    assert_eq!(work.tick, tick);
    assert!(work.expanded <= work.quota);
    work
}

fn closed_gate(input: &Input) -> Arc<ContactWorld> {
    let gate = StaticShape::new(
        StaticGeometry::Hull(Arc::new(box_hull(input.gate_extents, MOVER_CATEGORY))),
        Some(ContactFrame {
            translation: input.gate_position,
            rotation: [0.0, 0.0, 0.0, 1.0],
        }),
    )
    .unwrap();
    Arc::new(ContactWorld::new(vec![gate]).unwrap())
}

fn place_cart(scene: &mut PreparedScene, base: &Arc<ContactWorld>, input: &Input, index: usize) {
    let [x, y, z] = input.cart_positions[index];
    let nodes = vec![
        SplineNode::simple([x, y, z]),
        SplineNode::simple([x, y, z + 2.0]),
    ];
    let route = PayloadRoute {
        nodes,
        waypoints: Default::default(),
        barrier_scripts: Default::default(),
        barriers: vec![],
        stage_seconds: vec![60.0],
        later_spawns: vec![],
        speed_scale: 1.0,
        cart_model: ObjectiveModel {
            position: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            shapes: vec![serde_json::json!([
                "sphere",
                MOVER_CATEGORY,
                [0.0, 1.0, 0.0],
                input.cart_radius
            ])],
        },
        room_models: Default::default(),
    };
    let round = EscortRound::new(
        SplineTrack::from_nodes(route.nodes.clone()),
        SplineSpeedCurve::default(),
        DynamicBarrierRegistry::default(),
        route.stage_seconds.clone(),
        false,
    );
    let room = scene.simulation_mut();
    room.set_pvp_objective(PvpObjectiveRuntime::Escort(round), false);
    room.set_payload_contacts(Arc::clone(base), &route).unwrap();
    let layers = room.payload_contacts().unwrap();
    assert!(Arc::ptr_eq(base, layers.rider_world()));
    assert!(!Arc::ptr_eq(base, layers.world()));
}

#[test]
fn room_return_quota_rotates_and_replays_both_arrivals() {
    let Contract { input, expected } = contract();
    let patrol = PatrolScript::load().unwrap();
    let replay = |reverse: bool| {
        let mut bots: Vec<_> = input
            .lanes
            .into_iter()
            .enumerate()
            .map(|(index, x)| displaced(BOT_ENTITY + index as u32, x, input.long_distance))
            .collect();
        if reverse {
            bots.reverse();
        }
        let mut scene = room(bots);
        let mut trace = Vec::new();
        let mut arrivals = [None; 2];
        for tick in 1..=input.tick_limit {
            let work = step(&mut scene, &patrol, tick);
            assert_eq!(work.quota, expected.room_quota);
            if tick <= 4 {
                let i = (tick - 1) as usize;
                assert_eq!(work.entity, Some(BOT_ENTITY + expected.first_grants[i]));
                assert_eq!(work.request_tick, Some(expected.request_ticks[i]));
                assert_eq!(work.expanded, expected.charges[i]);
                assert_eq!(work.invalidated, 0);
                assert_eq!(step(&mut scene, &patrol, tick), work);
            }
            trace.push(work);
            for bot in scene.simulation().bodies().unwrap() {
                if tick <= 2 {
                    assert_eq!(bot.anchor_return, Some(bot.spawn.position));
                    assert_eq!((bot.rejoin_retry_tick, bot.rejoin_failures), (0, 0));
                    assert_eq!(bot.position[2], input.long_distance);
                    assert!(!bot.walking());
                }
                if !bot.has_anchor_return() {
                    assert!(bot.return_search.is_none());
                    assert!(
                        planar_distance(bot.position, bot.spawn.position)
                            <= expected.arrival_radius
                    );
                    assert_eq!(bot.yaw, f64::from(bot.spawn.yaw));
                    arrivals[(bot.entity - BOT_ENTITY) as usize].get_or_insert(tick);
                }
            }
            if arrivals.iter().all(Option::is_some) {
                return (trace, arrivals);
            }
        }
        panic!("return did not finish: {arrivals:?}");
    };
    assert_eq!(replay(false), replay(true));
}

#[test]
fn short_return_is_immediate_and_replaced_door_layers_restart_long_searches() {
    let input = contract().input;
    let patrol = PatrolScript::load().unwrap();
    let mut short = room(vec![displaced(BOT_ENTITY, 0.0, input.short_distance)]);
    let direct = step(&mut short, &patrol, 1);
    assert_eq!((direct.entity, direct.expanded), (Some(BOT_ENTITY), 0));
    assert!(
        short
            .simulation()
            .bodies()
            .unwrap()
            .next()
            .unwrap()
            .walking()
    );

    let mut scene = room(vec![displaced(BOT_ENTITY, 0.0, input.long_distance)]);
    let open = step(&mut scene, &patrol, 1);
    scene
        .simulation_mut()
        .set_base_contacts(closed_gate(&input));
    let closed = step(&mut scene, &patrol, 2);
    assert_ne!(open.geometry, closed.geometry);
    assert_eq!((closed.invalidated, closed.request_tick), (1, Some(2)));
    assert_eq!(closed.expanded, closed.quota);
    assert!(
        !scene
            .simulation()
            .bodies()
            .unwrap()
            .next()
            .unwrap()
            .walking()
    );
    scene
        .simulation_mut()
        .set_base_contacts(Arc::new(ContactWorld::new(Vec::new()).unwrap()));
    let reopened = step(&mut scene, &patrol, 3);
    assert_ne!(closed.geometry, reopened.geometry);
    assert_eq!((reopened.invalidated, reopened.request_tick), (1, Some(3)));
    assert_eq!(step(&mut scene, &patrol, 4).request_tick, Some(3));
    assert!(
        scene
            .simulation()
            .bodies()
            .unwrap()
            .next()
            .unwrap()
            .walking()
    );
}

#[test]
fn settled_impulse_claims_only_unreserved_work_once() {
    let Contract { input, expected } = contract();
    let patrol = PatrolScript::load().unwrap();
    let settling = || {
        let mut bot = displaced(BOT_ENTITY, input.lanes[0], input.short_distance);
        bot.combat_motion_tick = Some(0);
        bot.velocity = [0.0; 3];
        bot
    };
    let mut scene = room(vec![settling()]);
    let first = step(&mut scene, &patrol, 1);
    assert_eq!((first.entity, first.expanded), (Some(BOT_ENTITY), 0));
    assert!(
        scene
            .simulation()
            .bodies()
            .unwrap()
            .next()
            .unwrap()
            .walking()
    );
    assert_eq!(step(&mut scene, &patrol, 1), first);

    for reverse in [false, true] {
        let mut bots = vec![
            settling(),
            displaced(BOT_ENTITY + 1, input.lanes[1], input.long_distance),
        ];
        if reverse {
            bots.reverse();
        }
        let mut scene = room(bots);
        let first = step(&mut scene, &patrol, 1);
        assert_eq!(
            first.entity,
            Some(BOT_ENTITY + expected.settling_grants_with_waiter[0])
        );
        assert_eq!(first.expanded, expected.room_quota);
        assert_eq!(step(&mut scene, &patrol, 1), first);
        assert!(
            !scene
                .simulation_mut()
                .body_mut(BOT_ENTITY)
                .unwrap()
                .walking()
        );
        let second = step(&mut scene, &patrol, 2);
        assert_eq!(
            second.entity,
            Some(BOT_ENTITY + expected.settling_grants_with_waiter[1])
        );
        assert_eq!(second.expanded, 0);
        assert!(
            scene
                .simulation_mut()
                .body_mut(BOT_ENTITY)
                .unwrap()
                .walking()
        );
        let third = step(&mut scene, &patrol, 3);
        assert_eq!(
            (third.request_tick, third.expanded),
            (Some(1), expected.charges[2])
        );
    }
}

#[test]
fn closed_gate_revokes_an_accepted_leg_before_steering() {
    let Contract { input, expected } = contract();
    let patrol = PatrolScript::load().unwrap();
    let mut scene = room(vec![displaced(BOT_ENTITY, 0.0, input.long_distance)]);
    step(&mut scene, &patrol, 1);
    let open = step(&mut scene, &patrol, 2);
    let bot = scene.simulation().bodies().unwrap().next().unwrap();
    assert!(bot.walking());
    let before = bot.position;
    scene
        .simulation_mut()
        .set_base_contacts(closed_gate(&input));
    let closed = step(&mut scene, &patrol, 3);
    assert_ne!(closed.geometry, open.geometry);
    assert_eq!(closed.invalidated, expected.stale_path_invalidations);
    assert_eq!(
        (closed.request_tick, closed.expanded),
        (Some(3), expected.room_quota)
    );
    let bot = scene.simulation().bodies().unwrap().next().unwrap();
    assert!(!bot.walking());
    assert_eq!(bot.position, before);
    assert_eq!(bot.anchor_return, Some(bot.spawn.position));
    assert_eq!(bot.held, [0; 2]);
    assert_eq!(step(&mut scene, &patrol, 3), closed);
}

#[test]
fn moving_cart_preserves_slices_and_blocks_stale_delivery_and_steering() {
    let Contract { input, expected } = contract();
    let patrol = PatrolScript::load().unwrap();
    let base = Arc::new(ContactWorld::new(Vec::new()).unwrap());
    for block_before_delivery in [false, true] {
        let mut scene = room(vec![displaced(BOT_ENTITY, 0.0, input.long_distance)]);
        place_cart(&mut scene, &base, &input, 0);
        let first = step(&mut scene, &patrol, 1);
        assert_eq!(first.expanded, expected.room_quota);
        place_cart(
            &mut scene,
            &base,
            &input,
            if block_before_delivery { 2 } else { 1 },
        );
        let second = step(&mut scene, &patrol, 2);
        assert_eq!(first.geometry, second.geometry);
        assert_eq!(
            (second.request_tick, second.expanded),
            (Some(1), expected.charges[2])
        );
        let blocked = if block_before_delivery {
            let bot = scene.simulation().bodies().unwrap().next().unwrap();
            assert!(bot.return_search.is_none());
            assert_eq!((bot.rejoin_retry_tick, bot.rejoin_failures), (0, 0));
            second
        } else {
            assert_eq!(second.invalidated, 0);
            assert!(
                scene
                    .simulation()
                    .bodies()
                    .unwrap()
                    .next()
                    .unwrap()
                    .walking()
            );
            place_cart(&mut scene, &base, &input, 0);
            let third = step(&mut scene, &patrol, 3);
            assert_eq!(
                (third.invalidated, third.entity, third.expanded),
                (0, None, 0)
            );
            let bot = scene.simulation().bodies().unwrap().next().unwrap();
            assert!(bot.walking());
            // Block a later segment. The current waypoint remains reachable.
            place_cart(&mut scene, &base, &input, 3);
            let fourth = step(&mut scene, &patrol, 4);
            assert_eq!(
                (fourth.request_tick, fourth.expanded),
                (Some(4), expected.room_quota)
            );
            fourth
        };
        assert_eq!(blocked.geometry, first.geometry);
        assert_eq!(blocked.invalidated, expected.stale_path_invalidations);
        let bot = scene.simulation().bodies().unwrap().next().unwrap();
        assert_eq!(bot.anchor_return, Some(bot.spawn.position));
        assert!(!bot.walking());
        assert_eq!(step(&mut scene, &patrol, blocked.tick), blocked);
        if block_before_delivery {
            place_cart(&mut scene, &base, &input, 1);
            assert_eq!(step(&mut scene, &patrol, 3).request_tick, Some(3));
            assert_eq!(step(&mut scene, &patrol, 4).request_tick, Some(3));
            assert!(
                scene
                    .simulation()
                    .bodies()
                    .unwrap()
                    .next()
                    .unwrap()
                    .walking()
            );
        }
    }
}

#[test]
fn tactical_paths_precede_grid_slices_and_paused_patrol_keeps_its_leg() {
    use orpheus_physics::{
        nav_chunks::{MapNavigation, TacticalVolume},
        nav_pathfinding::NavigationWorld,
    };

    let input = contract().input;
    let patrol = PatrolScript::load().unwrap();
    let body = displaced(BOT_ENTITY, 0.0, input.long_distance);
    let start = body.position;
    let home = body.spawn.position;
    let mut scene = room(vec![body]);
    let volume = |floor, neighbours| TacticalVolume {
        floor,
        origin: [0; 3],
        size: [2, 1, 2],
        neighbours,
        walkable: vec![0xF],
        bounds: None,
        flags: 0,
    };
    scene.fixture_set_navigation(NavigationWorld::from_map_navigation(
        MapNavigation {
            map: "SYNTHETIC".into(),
            chunk: "SYNTHETIC".into(),
            volumes: vec![
                volume(start, vec![1]),
                volume(input.tactical_waypoint, vec![0, 2]),
                volume(home, vec![1]),
            ],
        },
        None,
    ));
    assert_eq!(step(&mut scene, &patrol, 1).expanded, 0);
    let bot = scene.simulation().bodies().unwrap().next().unwrap();
    assert_eq!(bot.target, Some(input.tactical_waypoint));
    assert!(bot.return_search.is_none());

    let mut body = walker(start);
    body.position = start;
    body.target = Some(input.tactical_waypoint);
    body.keys = true;
    body.patrol_rejoin = Some(home);
    let mut scene = room(vec![body]);
    let first = step(&mut scene, &patrol, 1);
    assert_eq!(first.expanded, first.quota);
    let bot = scene.simulation().bodies().unwrap().next().unwrap();
    assert_eq!(bot.position, start);
    assert_eq!(bot.patrol_rejoin, Some(home));
    assert_eq!(bot.index, 0);
    assert_eq!(bot.held, [0; 2]);
    assert_eq!(step(&mut scene, &patrol, 2).request_tick, Some(1));
    let bot = scene.simulation().bodies().unwrap().next().unwrap();
    assert!(bot.patrol_rejoin.is_none());
    assert!(bot.return_search.is_none());
    assert_eq!(bot.index, 0);
    assert!(bot.walking());
    assert_ne!(bot.target, Some(input.tactical_waypoint));
    scene
        .simulation_mut()
        .set_base_contacts(closed_gate(&input));
    let closed = step(&mut scene, &patrol, 3);
    assert_eq!((closed.invalidated, closed.request_tick), (1, Some(3)));
    let bot = scene.simulation().bodies().unwrap().next().unwrap();
    assert_eq!(bot.index, 0);
    assert_eq!(bot.patrol_rejoin, Some(home));
    assert!(!bot.walking());
}

#[test]
fn pending_return_does_not_follow_an_impulse_death_or_replacement() {
    let input = contract().input;
    let patrol = PatrolScript::load().unwrap();
    let mut scene = room(vec![displaced(BOT_ENTITY, 0.0, input.long_distance)]);
    step(&mut scene, &patrol, 1);
    let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
    assert!(bot.return_search.is_some());
    bot.queue_velocity_changes(vec![(2, VelocityChange::Impulse(input.second_impulse))]);
    let work = step(&mut scene, &patrol, 2);
    assert_eq!((work.entity, work.invalidated), (None, 1));
    let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
    assert!(bot.return_search.is_none());
    assert_eq!(bot.anchor_return, Some(bot.spawn.position));
    assert_ne!(bot.position[0], 0.0);

    let mut scene = room(vec![displaced(BOT_ENTITY, 0.0, input.long_distance)]);
    step(&mut scene, &patrol, 1);
    let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
    assert!(bot.return_search.is_some());
    let fresh = bot.respawned(BOT_ENTITY, 2);
    assert!(fresh.return_search.is_none());
    assert!(!fresh.has_anchor_return());
    bot.died(2);
    assert!(bot.return_search.is_none());
    assert!(!bot.has_anchor_return());
    assert_eq!(step(&mut scene, &patrol, 3).entity, None);
}

#[derive(Deserialize)]
struct ReturnCase {
    input: Interruption,
    expected: Recovery,
}

#[derive(Deserialize)]
struct Interruption {
    interrupt_after: [u32; 2],
    drive_ticks: u32,
    drive_speed: f64,
    lateral_target: f64,
    yaw: i32,
    replacement: [f64; 3],
}

#[derive(Deserialize)]
struct Recovery {
    restart_ticks: [u32; 2],
    first_retry_delay: u32,
    quiet_ticks: u32,
}

fn interrupted_return() -> ReturnCase {
    let c: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/bot-return-navigation-v1.json"
    ))
    .unwrap();
    assert_eq!(c["schema_version"], 1);
    assert_eq!(c["case_id"], "bot-return-navigation.synthetic.v1");
    assert_eq!(c["target_build"], 104319);
    assert_eq!(c["evidence"], "synthetic");
    serde_json::from_value(c).unwrap()
}

#[test]
fn graph_walk_and_forced_drive_replace_pending_and_committed_returns() {
    let Contract { input, expected } = contract();
    let ReturnCase {
        input: drive,
        expected: recovery,
    } = interrupted_return();
    let patrol = PatrolScript::load().unwrap();
    for forced in [false, true] {
        let mut starts = Vec::new();
        for after in drive.interrupt_after {
            let mut bot = displaced(BOT_ENTITY, 0.0, input.long_distance);
            Arc::get_mut(&mut bot.spawn).unwrap().yaw = drive.yaw;
            let home = bot.spawn.position;
            let mut scene = room(vec![bot]);
            for tick in 1..=after {
                let work = step(&mut scene, &patrol, tick);
                assert_eq!(work.request_tick, Some(1));
                assert_eq!(work.expanded, expected.charges[2 * (tick - 1) as usize]);
            }
            let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
            assert_eq!(bot.return_search.is_some(), after == 1);
            assert_eq!(bot.return_leg.is_some(), after == 2);
            let destination = [drive.lateral_target, 0.0, input.long_distance];
            let end = after + drive.drive_ticks;
            for tick in after + 1..=end {
                let (simulation, queries) = scene.bot_simulation();
                let bot = simulation.body_mut(BOT_ENTITY).unwrap();
                if forced {
                    assert!(
                        bot.follow_script_move(tick, destination, drive.drive_speed)
                            .is_none()
                    );
                } else {
                    queries.step_ai_walk(bot, tick, destination, drive.drive_speed);
                }
                assert!(bot.return_search.is_none() && bot.return_leg.is_none());
                assert_eq!(bot.anchor_return, Some(home));
                assert!(!bot.rejoin_patrol(tick, |_, _| panic!("return stole scripted steering")));
                let work = step(&mut scene, &patrol, tick);
                assert_eq!((work.entity, work.expanded), (None, 0));
            }
            let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
            let start = bot.position;
            assert!(start[0] > 0.0);
            let yaw = bot.yaw;
            if forced {
                bot.end_script_move(end);
            } else {
                bot.end_walk_request(end);
            }
            assert_eq!(bot.yaw, yaw);
            assert_eq!(bot.rejoin_destination(end + 1), Some(home));
            let grant = step(&mut scene, &patrol, end + 1);
            assert_eq!(grant.expanded, expected.room_quota);
            starts.push(grant.request_tick.unwrap());
            let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
            let pending = bot.return_search.as_ref().unwrap();
            assert_eq!((pending.start, pending.destination), (start, home));
            let arrived = (end + 2..=input.tick_limit)
                .find(|&tick| {
                    step(&mut scene, &patrol, tick);
                    !scene
                        .simulation_mut()
                        .body_mut(BOT_ENTITY)
                        .unwrap()
                        .has_anchor_return()
                })
                .expect("script release must resume the original return");
            for tick in arrived + 1..=arrived + recovery.quiet_ticks {
                let work = step(&mut scene, &patrol, tick);
                assert_eq!((work.entity, work.expanded), (None, 0));
                let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
                assert!(planar_distance(bot.position, home) <= expected.arrival_radius);
                assert_eq!(bot.yaw, f64::from(drive.yaw));
                assert!(!bot.walking() && bot.return_search.is_none());
            }
        }
        let mut stale = recovery.restart_ticks;
        stale[0] = 1;
        assert_ne!(starts, stale);
        assert_eq!(starts, recovery.restart_ticks);
    }
}

#[test]
fn replacement_goal_discards_the_old_slice_and_backs_off_on_wrong_floor() {
    let input = contract().input;
    let case = interrupted_return();
    let patrol = PatrolScript::load().unwrap();
    let mut scene = room(vec![displaced(BOT_ENTITY, 0.0, input.long_distance)]);
    let first = step(&mut scene, &patrol, 1);
    assert_eq!(first.expanded, first.quota);
    let goal = case.input.replacement;
    let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
    assert!(bot.return_search.is_some());
    bot.anchor_return = Some(goal);
    let retry = 2 + case.expected.first_retry_delay;
    let work = step(&mut scene, &patrol, 2);
    assert_eq!(
        (work.request_tick, work.invalidated, work.expanded),
        (Some(2), 1, 0)
    );
    for tick in 3..retry {
        let work = step(&mut scene, &patrol, tick);
        assert_eq!((work.entity, work.expanded), (None, 0), "tick {tick}");
        let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
        assert_eq!(bot.anchor_return, Some(goal));
        assert_eq!(bot.rejoin_retry_tick, retry);
        assert!(bot.return_search.is_none() && !bot.walking());
    }
    let lower = [goal[0], 0.0, goal[2]];
    scene
        .simulation_mut()
        .body_mut(BOT_ENTITY)
        .unwrap()
        .anchor_return = Some(lower);
    let work = step(&mut scene, &patrol, retry);
    assert_eq!((work.request_tick, work.expanded), (Some(retry), 0));
    let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
    assert_eq!(bot.target, Some(lower));
    assert_eq!(bot.rejoin_failures, 0);
}

#[test]
fn replacing_an_accepted_anchor_drops_its_leg_before_the_next_stride() {
    let input = contract().input;
    let patrol = PatrolScript::load().unwrap();
    let mut scene = room(vec![displaced(BOT_ENTITY, 0.0, input.short_distance)]);
    assert_eq!(step(&mut scene, &patrol, 1).expanded, 0);
    let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
    assert!(bot.return_leg.is_some());
    let start = bot.position;
    let new_goal = [start[0] + 0.25, start[1], start[2]];
    bot.anchor_return = Some(new_goal);
    step(&mut scene, &patrol, 2);
    let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
    assert_eq!(bot.position, start);
    assert!(!bot.walking() && bot.return_leg.is_none());
    let work = step(&mut scene, &patrol, 3);
    assert_eq!((work.request_tick, work.expanded), (Some(3), 0));
    let bot = scene.simulation_mut().body_mut(BOT_ENTITY).unwrap();
    assert_eq!(bot.return_leg, Some(new_goal));
    assert_eq!(bot.target, Some(new_goal));
}
