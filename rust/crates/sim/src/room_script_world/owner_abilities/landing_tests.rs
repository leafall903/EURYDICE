mod player;

use std::sync::Arc;

use crate::{
    collision_cache::{CollisionCache, Mesh, Triangle},
    collision_scene::CollisionScene,
    game_combat::RoomSimulation,
    room_script_world::{
        RoomScriptWorld,
        components::{
            ScriptEnvResource, ScriptOwnerInputComponent, ScriptPoseComponent,
            ScriptSubjectComponent,
        },
    },
    script_graph::{GraphStore, RoomSpatialNeeds},
    script_init::{LandingSelection, Site, WorldMovement},
};
use serde_json::json;

const OWNER_ENTITY: u32 = 0xa000_0099;

fn landing_graph() -> Arc<GraphStore> {
    Arc::new(
        GraphStore::from_json(
            br#"{
                "version":1,
                "missing":[],
                "bodies":{},
                "graphs":[{
                    "index":1,
                    "header":{
                        "m_nodesBitCount":4,
                        "m_statesBitCount":4,
                        "m_remoteSyncNodesBitCount":4,
                        "m_syncVarsBitCount":4
                    },
                    "fields":{},
                    "items":2,
                    "containers":{},
                    "unknown_nodes":[],
                    "states":[1],
                    "entries":[],
                    "remote":[],
                    "sync_vars":[],
                    "nodes":[{
                        "pos":1,
                        "class":"STUStatescriptStateSelectLanding",
                        "uid":1,
                        "rid":0,
                        "remote":0,
                        "state":0,
                        "client_only":false,
                        "server_only":false,
                        "fields":{"m_range":{"m_value":15.0}}
                    }]
                }]
            }"#,
        )
        .unwrap(),
    )
}

fn make_scene(vertices: Vec<[f32; 3]>, faces: Vec<[i32; 3]>) -> Arc<CollisionScene> {
    let cache = make_cache(vertices, faces);
    Arc::new(CollisionScene::movement_probe(&cache, &Default::default()).unwrap())
}

fn make_cache(vertices: Vec<[f32; 3]>, faces: Vec<[i32; 3]>) -> CollisionCache {
    let mask = 0x18u16 | 0x1fdfu16;
    CollisionCache {
        header: serde_json::from_value(json!({
            "meshes": [[vertices.len(), faces.len()]],
            "hulls": 0,
            "models": 0,
            "placements": 0,
            "identifiers": []
        }))
        .unwrap(),
        meshes: vec![Mesh {
            vertices,
            triangles: faces
                .into_iter()
                .map(|corners| Triangle {
                    corners,
                    wings: [-1; 3],
                    mask,
                    surface: 0,
                })
                .collect(),
        }],
        hulls: vec![],
        models: vec![],
        placements: vec![],
    }
}

fn run_landing(
    scene: Arc<CollisionScene>,
    feet: [f64; 3],
    eye_y: f64,
    yaw: i32,
    pitch: i32,
) -> LandingSelection {
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.enable_spatial_queries(false, scene, RoomSpatialNeeds::Queries);
    select_landing(&room, landing_graph(), feet, eye_y, yaw, pitch)
}

fn select_landing(
    room: &RoomSimulation,
    graphs: Arc<GraphStore>,
    feet: [f64; 3],
    eye_y: f64,
    yaw: i32,
    pitch: i32,
) -> LandingSelection {
    let frame = room.capture_spatial_frame(1).unwrap().unwrap();
    let mut env = ScriptEnvResource::new(graphs, 0);
    env.spatial_frame = Some(frame);
    let mut world = bevy_ecs::world::World::new();
    world.insert_resource(env);
    let mut pose = ScriptPoseComponent {
        position: feet,
        eye_position: Some([feet[0], feet[1] + eye_y, feet[2]]),
        ..Default::default()
    };
    pose.movement.yaw = yaw;
    pose.movement.pitch = pitch;
    pose.movement.frame = Some(1);
    let subject = world
        .spawn((
            ScriptSubjectComponent {
                entity: OWNER_ENTITY,
                ..Default::default()
            },
            pose,
            ScriptOwnerInputComponent::default(),
        ))
        .id();
    let mut host = RoomScriptWorld::new(&mut world, subject);
    host.select_landing(Site {
        entity: OWNER_ENTITY,
        instance: 1,
        graph: 1,
        node: Some(1),
    })
}

#[test]
fn railing_landing_rejects_cliff_pass_through() {
    // Platform spans z in [-5, 4] at y=0, unbreakable railing at z=4 (y in [0, 1.3]),
    // open void beyond z=4.
    let scene = make_scene(
        vec![
            [-10.0, 0.0, -5.0],
            [-10.0, 0.0, 4.0],
            [10.0, 0.0, 4.0],
            [10.0, 0.0, -5.0],
            [-10.0, 0.0, 4.0],
            [-10.0, 1.3, 4.0],
            [10.0, 1.3, 4.0],
            [10.0, 0.0, 4.0],
        ],
        vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]],
    );
    // Standing at z=2 aiming straight forward (+Z) slightly downward at the railing/void.
    let res = run_landing(scene, [0.0, 0.0, 2.0], 1.5, 0, -2500);
    match res {
        LandingSelection::Invalid => {}
        LandingSelection::Point(p) => {
            assert!(
                p[2] < 4.0,
                "landing must never pass through the railing at z=4 into void: {p:?}"
            );
            assert!(
                p[1] >= -0.25,
                "landing must stay on platform floor, not below cliff: {p:?}"
            );
        }
        other => panic!("unexpected landing result: {other:?}"),
    }
}

#[test]
fn railing_landing_from_below_rejects_upward_teleport_over_railing() {
    // Lower ledge at z in [-5, 0], y=-2.5; upper arena at z in [0, 15], y=0.0;
    // unbreakable railing at z=0 (y in [0, 1.4]).
    let scene = make_scene(
        vec![
            [-10.0, -2.5, -5.0],
            [-10.0, -2.5, 0.0],
            [10.0, -2.5, 0.0],
            [10.0, -2.5, -5.0],
            [-10.0, 0.0, 0.0],
            [-10.0, 0.0, 15.0],
            [10.0, 0.0, 15.0],
            [10.0, 0.0, 0.0],
            [-10.0, 0.0, 0.0],
            [-10.0, 1.4, 0.0],
            [10.0, 1.4, 0.0],
            [10.0, 0.0, 0.0],
        ],
        vec![
            [0, 1, 2],
            [0, 2, 3],
            [4, 5, 6],
            [4, 6, 7],
            [8, 9, 10],
            [8, 10, 11],
        ],
    );
    // Standing below the railing at z=-1.5, y=-2.5 aiming upward into the arena (+Z).
    let res = run_landing(scene, [0.0, -2.5, -1.5], 1.5, 0, 5000);
    match res {
        LandingSelection::Invalid => {}
        LandingSelection::Point(p) => {
            assert!(
                p[2] < 0.0,
                "upward cast from below railing must not teleport landing past z=0 into arena: {p:?}"
            );
        }
        other => panic!("unexpected landing result: {other:?}"),
    }
}

#[test]
fn open_floor_landing_selects_valid_point() {
    // Large flat open floor z in [-5, 25] at y=0, no railings.
    let scene = make_scene(
        vec![
            [-10.0, 0.0, -5.0],
            [-10.0, 0.0, 25.0],
            [10.0, 0.0, 25.0],
            [10.0, 0.0, -5.0],
        ],
        vec![[0, 1, 2], [0, 2, 3]],
    );
    // Aim forward (+Z) downward toward the floor ahead.
    let res = run_landing(scene, [0.0, 0.0, 0.0], 1.5, 0, -4000);
    match res {
        LandingSelection::Point(p) => {
            assert!(
                p[2] > 1.0 && p[2] < 16.0,
                "expected valid forward landing: {p:?}"
            );
            assert!(
                p[1].abs() < 0.25,
                "expected floor elevation near y=0: {p:?}"
            );
        }
        other => panic!("expected valid open-floor landing, got {other:?}"),
    }
}
