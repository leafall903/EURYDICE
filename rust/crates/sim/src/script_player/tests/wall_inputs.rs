use super::*;
use crate::{
    collision_cache::{CollisionCache, Mesh, Triangle},
    game_combat::RoomSimulation,
    mover::VelocityChange,
    mover_posture::{IN_AIR, TOUCHING},
    room_script_world::{
        RoomScriptWorld,
        components::{ScriptMotionOutboxComponent, ScriptPoseComponent},
    },
    script_graph::RoomSpatialNeeds,
    script_init::{MovementSample, VelocityAxis},
};
use serde_json::json;

fn wall_frame(z: f32) -> Arc<RoomSpatialFrame> {
    let scene = CollisionScene::movement_probe(
        &CollisionCache {
            header: serde_json::from_value(
                json!({"meshes":[[4,2]],"hulls":0,"models":0,"placements":0,"identifiers":[]}),
            )
            .unwrap(),
            meshes: vec![Mesh {
                vertices: vec![[-4., 0., z], [-4., 6., z], [4., 6., z], [4., 0., z]],
                triangles: [[0, 1, 2], [0, 2, 3]]
                    .into_iter()
                    .map(|corners| Triangle {
                        corners,
                        wings: [-1; 3],
                        mask: MOVER_CATEGORY,
                        surface: 0,
                    })
                    .collect(),
            }],
            hulls: vec![],
            models: vec![],
            placements: vec![],
        },
        &Default::default(),
    )
    .unwrap();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.enable_spatial_queries(false, Arc::new(scene), RoomSpatialNeeds::Queries);
    room.capture_spatial_frame(1).unwrap().unwrap()
}

fn graphs(input: &Json, first_condition: &str, held_controller: bool) -> Arc<GraphStore> {
    let header = json!({"m_nodesBitCount":4,"m_statesBitCount":4,
        "m_remoteSyncNodesBitCount":4,"m_syncVarsBitCount":4});
    let var =
        |name: &str| json!({"$":"STUConfigVarDynamic","m_identifier":input[name],"m_60DB8F99":1});
    // Expand each node separately to keep the macro depth independent of graph size.
    let sampler = [
        json!({"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"client_only":false,
              "server_only":false,"class":"STUStatescriptEntry","fields":{
                  "m_outPlug":{"$":"Plug","links":[[1,"m_beginPlug"]]}}}),
        json!({"pos":1,"uid":1,"rid":1,"remote":-1,"state":0,"client_only":false,
              "server_only":false,"class":"STU_96F1DBCF","fields":{
                  "m_2BBEEAB8":1,"m_105DF1D6":var("airborne"),"m_958FF5C0":var("mantle"),
                  "m_4C55BB03":var("wall")}}),
    ];
    let controller = [
        json!({"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"client_only":false,
              "server_only":false,"class":"STUStatescriptEntry","fields":{
                  "m_outPlug":{"$":"Plug","links":[[1,"m_beginPlug"],[2,"m_beginPlug"],[3,"m_beginPlug"]]}}}),
        json!({"pos":1,"uid":1,"rid":1,"remote":-1,"state":0,"client_only":false,
              "server_only":false,"class":"STUStatescriptStateBooleanSwitch","fields":{
                  "m_2BBEEAB8":1,"m_condition":var(first_condition)}}),
        json!({"pos":2,"uid":2,"rid":2,"remote":-1,"state":1,"client_only":false,
              "server_only":false,"class":"STUStatescriptStateBooleanSwitch","fields":{
                  "m_2BBEEAB8":1,"m_condition":var("airborne"),
                  "m_trueSubgraphPlug":{"$":"Plug","links":[[4,"m_beginPlug"]],"m_FF3DAF1E":[3,4]}}}),
        json!({"pos":3,"uid":3,"rid":3,"remote":-1,"state":2,"client_only":false,
              "server_only":false,"class":"STU_798B41F4","fields":{
                  "m_2BBEEAB8":1,"m_priority":2,"m_BC8CFAF7":0.8,"m_0495F9E1":45,
                  "m_7F8E47ED":{"$":"STUConfigVarDynamic","m_identifier":301},
                  "m_82B8DE3B":[{"$":"STU_D906F79D","m_49138914":1.0,"m_82BF9656":4.5}]}}),
        json!({"pos":4,"uid":4,"rid":4,"remote":-1,"state":3,"client_only":false,
              "server_only":false,"class":"STUStatescriptStateWait","fields":{
                  "m_2BBEEAB8":1,"m_timeout":{"$":"STUConfigVarFloat","m_value":input["wait_seconds"]},
                  "m_onFinishedPlug":{"$":"Plug","links":[[5,"m_beginPlug"]]}}}),
        json!({"pos":5,"uid":5,"rid":5,"remote":-1,"state":4,"client_only":false,
              "server_only":false,"class":"STUStatescriptStateLogicalButton","fields":{
                  "m_2BBEEAB8":1,"m_logicalButton":{"$":"STUConfigVarLogicalButton","m_logicalButton":11},
                  "m_onGoingDownPlug":{"$":"Plug","links":[[6,"m_inPlug"]]}}}),
        json!({"pos":6,"uid":6,"rid":6,"remote":-1,"state":null,"client_only":false,
              "server_only":false,"class":"STU_FF3471E9","fields":{
                  "m_ADEB6E05":1,"m_BC5E91CF":[{"$":"STU_9AF0FA80","m_A9561CA0":3,
                      "m_9B7A63EA":{"$":"STUConfigVarFloat","m_value":input["jump_factor"]}}]}}),
    ];
    let mut bundle = json!({
        "version":1,"bodies":{},"missing":[],"graphs":[
            {"index":71,"items":2,"header":header,"fields":{},"containers":{},"unknown_nodes":[],
                "entries":[0],"states":[1],"remote":[],"sync_vars":[],"nodes":sampler},
            {"index":72,"items":7,"header":header,"fields":{"m_680A2CB2":[4]},"containers":{},
                "unknown_nodes":[],"entries":[0],"states":[1,2,3,4,5],"remote":[],"sync_vars":[],"nodes":controller}
        ]
    });
    if held_controller {
        let nodes = &mut bundle["graphs"][1]["nodes"];
        nodes[0]["fields"]["m_outPlug"]["links"] = json!([[5, "m_beginPlug"]]);
        nodes[5]["fields"] = json!({
            "m_2BBEEAB8":1,"m_logicalButton":{"$":"STUConfigVarLogicalButton","m_logicalButton":11},
            "m_80AF45FB":{"$":"Plug","links":[[3,"m_beginPlug"]],"m_FF3DAF1E":[2]}
        });
        nodes[3]["fields"]["m_BA4F8248"] = json!({"$":"STUConfigVarDynamic","m_identifier":302});
        nodes[3]["fields"]["m_24680BA9"] = json!({"$":"STUConfigVarDynamic","m_identifier":303});
    }
    Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap())
}

#[test]
fn touching_a_wall_neither_starts_a_drive_nor_cancels_the_airborne_jump_listener() {
    let fixture: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/owner-wall-input-edges-v1.json"
    ))
    .unwrap();
    let input = &fixture["input"];
    let var = |name: &str| u32::try_from(input[name].as_u64().unwrap()).unwrap();
    let frame = wall_frame(input["wall_distance"].as_f64().unwrap() as f32);
    let entity = 0xa000_0101;
    for (first, sampler, roots) in [
        ("airborne", 1, vec![Root::new(1, 71), Root::new(2, 72)]),
        ("mantle", 2, vec![Root::new(1, 72), Root::new(2, 71)]),
    ] {
        let graphs = graphs(input, first, false);
        let (mut ecs, subject) = spawn_test_ecs(
            Arc::clone(&graphs),
            0,
            0,
            0xa000_0100,
            entity,
            0,
            [0.; 3],
            None,
            Some(Arc::clone(&frame)),
        );
        let mut world = RoomScriptWorld::new(&mut ecs, subject);
        world
            .world
            .get_mut::<ScriptPoseComponent>(subject)
            .unwrap()
            .movement
            .flags = IN_AIR | TOUCHING;
        let vars = Variables::from([
            (var("airborne"), Value::Bool(false)),
            (var("wall"), Value::Bool(false)),
            (var("mantle"), Value::Bool(false)),
        ]);
        let mut component =
            Component::start(graphs, entity, vars, roots, 0, &mut world, MAX_INIT_WORK).unwrap();
        let site = Site {
            entity,
            instance: sampler,
            graph: 71,
            node: Some(1),
        };
        assert_eq!(
            world.movement_sample(Site {
                entity: entity + 1,
                ..site
            }),
            None
        );
        for (index, step) in fixture["steps"].as_array().unwrap().iter().enumerate() {
            let frame = u32::try_from(index + 1).unwrap();
            let buttons = u32::try_from(step["buttons"].as_u64().unwrap()).unwrap();
            component
                .advance_command(
                    Command {
                        frame,
                        buttons,
                        forward: 127,
                        ..Default::default()
                    },
                    &mut world,
                )
                .unwrap();
            let snap = component.snapshot().unwrap();
            assert!(snap.diagnostics.is_empty(), "{:?}", snap.diagnostics);
            let active = step["wall"].as_bool().unwrap();
            assert_eq!(
                snap.variables[&var("airborne")],
                Value::Bool(true),
                "{first} {frame}"
            );
            assert_eq!(
                snap.variables[&var("mantle")],
                Value::Bool(false),
                "{first} {frame}"
            );
            assert_eq!(
                snap.variables[&var("wall")],
                Value::Bool(active),
                "{first} {frame}"
            );
            let sample = world.movement_sample(site).unwrap();
            assert_eq!(
                sample.flags & (1 << MovementSample::WALL_CONTACT_BIT) != 0,
                active
            );
            let mut outbox = world
                .world
                .get_mut::<ScriptMotionOutboxComponent>(subject)
                .unwrap();
            let mut jumps = 0;
            let mut drives = 0;
            for (due, change, _) in outbox.velocity_changes.drain(..) {
                assert_eq!(due, frame + 1);
                match change {
                    VelocityChange::SetAxisSpeed {
                        axis: VelocityAxis::VerticalUp,
                        ..
                    } => {
                        let mut velocity = [0.; 3];
                        let speed = input["jump_speed"].as_f64().unwrap();
                        assert!(change.apply_with_jump(&mut velocity, speed));
                        assert_eq!(velocity[1], speed * input["jump_factor"].as_f64().unwrap());
                        jumps += 1;
                    }
                    VelocityChange::SetAxisSpeed {
                        axis: VelocityAxis::Vertical,
                        ..
                    } => drives += 1,
                    other => panic!("unexpected velocity {other:?}"),
                }
            }
            assert_eq!(drives > 0, active, "{first} {frame}");
            assert_eq!(
                jumps,
                usize::from(step["jump"].as_bool().unwrap()),
                "{first} {frame}"
            );
        }
    }
}

#[test]
fn releasing_a_held_wall_controller_retires_only_its_contact_and_preserves_exit_data() {
    let fixture: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/owner-wall-input-edges-v1.json"
    ))
    .unwrap();
    let input = &fixture["input"];
    let wall = u32::try_from(input["wall"].as_u64().unwrap()).unwrap();
    let frame = wall_frame(input["wall_distance"].as_f64().unwrap() as f32);
    let graphs = graphs(input, "wall", true);
    let entity = 0xa000_0101;
    for gap in [false, true] {
        let (mut ecs, subject) = spawn_test_ecs(
            Arc::clone(&graphs),
            0,
            0,
            0xa000_0100,
            entity,
            0,
            [0.; 3],
            None,
            Some(Arc::clone(&frame)),
        );
        let mut world = RoomScriptWorld::new(&mut ecs, subject);
        world
            .world
            .get_mut::<ScriptPoseComponent>(subject)
            .unwrap()
            .movement
            .flags = IN_AIR | TOUCHING;
        let mut component = Component::start(
            Arc::clone(&graphs),
            entity,
            Variables::from([(wall, Value::Bool(false))]),
            vec![Root::new(1, 71), Root::new(2, 72), Root::new(3, 72)],
            0,
            &mut world,
            MAX_INIT_WORK,
        )
        .unwrap();
        component
            .advance_command(
                Command {
                    frame: 1,
                    buttons: crate::commands::JUMP,
                    ..Default::default()
                },
                &mut world,
            )
            .unwrap();
        let contacts = |world: &RoomScriptWorld<'_>| {
            world
                .world
                .get::<ScriptPoseComponent>(subject)
                .unwrap()
                .wall_contacts
                .len()
        };
        let expected = &fixture["controller_exit"];
        assert_eq!(
            contacts(&world) as u64,
            expected["both_live"].as_u64().unwrap()
        );
        let normal = component.snapshot().unwrap().instances[&3].variables[&301].clone();
        assert_eq!(normal, Value::Vector([0., 0., -1.]));
        component.end_state(2, 2, &mut world).unwrap();
        assert_eq!(
            contacts(&world) as u64,
            expected["first_stopped"].as_u64().unwrap()
        );
        assert_eq!(
            component.snapshot().unwrap().variables[&wall],
            Value::Bool(true)
        );
        if gap {
            component.advance_unposed(2, true, &mut world).unwrap();
        } else {
            component
                .advance_command(
                    Command {
                        frame: 2,
                        ..Default::default()
                    },
                    &mut world,
                )
                .unwrap();
        }
        assert_eq!(
            contacts(&world) as u64,
            expected["released"].as_u64().unwrap()
        );
        let snapshot = component.snapshot().unwrap();
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
        assert_eq!(snapshot.variables[&wall], Value::Bool(false));
        for id in [2, 3] {
            assert!(!snapshot.instances[&id].states[&2].active);
            assert_eq!(snapshot.instances[&id].variables[&301], normal);
        }
    }
}

#[test]
fn approaching_a_wall_without_holding_jump_never_starts_wall_climb_or_ride() {
    let fixture: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/owner-wall-input-edges-v1.json"
    ))
    .unwrap();
    let input = &fixture["input"];
    let var = |name: &str| u32::try_from(input[name].as_u64().unwrap()).unwrap();
    let frame = wall_frame(input["wall_distance"].as_f64().unwrap() as f32);
    let graphs = graphs(input, "airborne", false);
    let entity = 0xa000_0101;
    for (label, flags, buttons) in [
        ("airborne_no_buttons", IN_AIR | TOUCHING, 0),
        ("airborne_ability_e_only", IN_AIR | TOUCHING, 0x010),
        ("grounded_no_buttons", 0, 0),
        ("grounded_jump_held", 0, crate::commands::JUMP),
    ] {
        let (mut ecs, subject) = spawn_test_ecs(
            Arc::clone(&graphs),
            0,
            0,
            0xa000_0100,
            entity,
            0,
            [0.; 3],
            None,
            Some(Arc::clone(&frame)),
        );
        let mut world = RoomScriptWorld::new(&mut ecs, subject);
        world
            .world
            .get_mut::<ScriptPoseComponent>(subject)
            .unwrap()
            .movement
            .flags = flags;
        let vars = Variables::from([
            (var("airborne"), Value::Bool(false)),
            (var("wall"), Value::Bool(false)),
            (var("mantle"), Value::Bool(false)),
        ]);
        let mut component = Component::start(
            Arc::clone(&graphs),
            entity,
            vars,
            vec![Root::new(1, 71), Root::new(2, 72)],
            0,
            &mut world,
            MAX_INIT_WORK,
        )
        .unwrap();
        for frame in 1..=6 {
            component
                .advance_command(
                    Command {
                        frame,
                        buttons,
                        forward: 127,
                        ..Default::default()
                    },
                    &mut world,
                )
                .unwrap();
            let snap = component.snapshot().unwrap();
            assert!(
                snap.diagnostics.is_empty(),
                "{label} frame {frame}: {:?}",
                snap.diagnostics
            );
            assert_eq!(
                snap.variables[&var("wall")],
                Value::Bool(false),
                "{label} frame {frame}: wall contact must not activate"
            );
            let pose = world.world.get::<ScriptPoseComponent>(subject).unwrap();
            assert!(
                pose.wall_contacts.is_empty(),
                "{label} frame {frame}: unexpected wall contacts {:?}",
                pose.wall_contacts
            );
            let mut outbox = world
                .world
                .get_mut::<ScriptMotionOutboxComponent>(subject)
                .unwrap();
            let vertical_drives = outbox
                .velocity_changes
                .drain(..)
                .filter(|(_, change, _)| {
                    matches!(
                        change,
                        VelocityChange::SetAxisSpeed {
                            axis: VelocityAxis::Vertical,
                            ..
                        }
                    )
                })
                .count();
            assert_eq!(
                vertical_drives, 0,
                "{label} frame {frame}: must not apply vertical wall drive"
            );
        }
    }
}
