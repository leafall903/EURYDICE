use super::{Arc, fixture_bots};
use crate::{
    collision_cache::{CollisionCache, Mesh, Triangle},
    collision_scene::CollisionScene,
    game_clock::{FIRST_TICK, SEND_EVERY},
    patrol_script::PatrolScript,
    scene_assets::PreparedScene,
};

#[derive(serde::Deserialize)]
struct Case {
    input: Input,
    expected: Expected,
}

#[derive(serde::Deserialize)]
struct Input {
    impulse: [f64; 3],
    stun_ticks: u32,
    return_ticks: u32,
    missing_floor_width: f64,
}

#[derive(serde::Deserialize)]
struct Expected {
    first_frame_routes: usize,
    retry_delay: u32,
    arrival_radius: f64,
}

fn floor(left: f32) -> Arc<CollisionScene> {
    let cache = CollisionCache {
        header: serde_json::from_str(
            r#"{"meshes":[[3,1]],"hulls":0,"models":0,"placements":0,"identifiers":[]}"#,
        )
        .unwrap(),
        meshes: vec![Mesh {
            vertices: vec![[left, 0.0, -8.0], [left, 0.0, 8.0], [32.0, 0.0, -8.0]],
            triangles: vec![Triangle {
                corners: [0, 1, 2],
                wings: [-1; 3],
                mask: 0x18,
                surface: 0,
            }],
        }],
        hulls: vec![],
        models: vec![],
        placements: vec![],
    };
    Arc::new(CollisionScene::movement_probe(&cache, &Default::default()).unwrap())
}

fn displaced(count: usize) -> (Case, PreparedScene, PatrolScript, u32) {
    let case: Case = serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/stock-anchor-recovery-v1.json"
    ))
    .unwrap();
    let mut bots = fixture_bots();
    bots.truncate(count);
    let mut scene = PreparedScene::fixture_for_owner_admission_with_bots(Default::default(), bots);
    scene.fixture_set_movement_probe(floor(-8.0));
    let patrol = PatrolScript::load().unwrap();
    let room = scene.simulation_mut();
    let wires: Vec<_> = room.bodies().unwrap().map(|bot| bot.entity).collect();
    assert_eq!(wires.len(), count);
    for wire in wires {
        room.queue_combat_impulse(wire, FIRST_TICK, case.input.impulse)
            .unwrap();
        room.body_mut(wire)
            .unwrap()
            .stun_for(FIRST_TICK, case.input.stun_ticks);
    }
    let ready = FIRST_TICK + case.input.stun_ticks;
    for tick in FIRST_TICK + 1..ready {
        scene.step_bots(tick, &patrol).unwrap();
    }
    for bot in scene.simulation().bodies().unwrap() {
        assert!(bot.has_anchor_return());
        assert!(!bot.has_combat_motion());
        assert!(!bot.walking());
        assert!(bot.position[0] - bot.spawn.position[0] > case.input.missing_floor_width);
    }
    (case, scene, patrol, ready)
}

fn check_return(case: &Case, scene: &mut PreparedScene, patrol: &PatrolScript, start: u32) {
    let end = start + case.input.return_ticks;
    let mut moving = std::collections::BTreeSet::new();
    for tick in start..=end {
        scene.step_bots(tick, patrol).unwrap();
        for bot in scene.simulation().bodies().unwrap() {
            let pose = bot.movement(tick);
            if pose.throttles != [0; 2] {
                assert!(pose.velocity[0] < 0.0);
                assert_ne!(pose.yaw, bot.spawn.yaw);
                assert!(bot.record_due(tick, SEND_EVERY));
                moving.insert(bot.entity);
            }
        }
    }
    for bot in scene.simulation().bodies().unwrap() {
        assert!(moving.contains(&bot.entity));
        assert!(!bot.has_anchor_return());
        let pose = bot.movement(end);
        assert!(
            (pose.position[0] - bot.spawn.position[0])
                .hypot(pose.position[2] - bot.spawn.position[2])
                <= case.expected.arrival_radius
        );
        assert_eq!(pose.yaw, bot.spawn.yaw);
        assert_eq!(pose.throttles, [0; 2]);
        assert_eq!(pose.velocity, [0.0; 3]);
    }
}

#[test]
fn simultaneous_impulses_recover_across_the_room_path_budget() {
    let (case, mut scene, patrol, ready) = displaced(2);
    scene.step_bots(ready, &patrol).unwrap();
    let bots = scene.simulation().bodies().unwrap();
    assert_eq!(
        bots.filter(|bot| bot.walking()).count(),
        case.expected.first_frame_routes
    );
    assert!(
        scene
            .simulation()
            .bodies()
            .unwrap()
            .all(|bot| bot.has_anchor_return())
    );
    check_return(&case, &mut scene, &patrol, ready + 1);
}

#[test]
fn missing_floor_at_home_retains_the_anchor_until_the_route_can_retry() {
    let (case, mut scene, patrol, ready) = displaced(1);
    let home = scene
        .simulation()
        .bodies()
        .unwrap()
        .next()
        .unwrap()
        .spawn
        .position;
    scene.fixture_set_movement_probe(floor((home[0] + case.input.missing_floor_width) as f32));
    scene.step_bots(ready, &patrol).unwrap();
    scene.fixture_set_movement_probe(floor(-8.0));
    let retry = ready + case.expected.retry_delay;
    for tick in ready + 1..retry {
        scene.step_bots(tick, &patrol).unwrap();
        let bot = scene.simulation().bodies().unwrap().next().unwrap();
        assert!(bot.has_anchor_return());
        assert!(!bot.walking());
    }
    scene.step_bots(retry, &patrol).unwrap();
    assert!(
        scene
            .simulation()
            .bodies()
            .unwrap()
            .next()
            .unwrap()
            .walking()
    );
    check_return(&case, &mut scene, &patrol, retry + 1);
}
