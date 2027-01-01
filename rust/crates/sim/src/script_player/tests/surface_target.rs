use super::*;
use crate::{
    collision_cache::{CollisionCache, Mesh, Triangle},
    script_init::{ABORT_PLUG, SurfaceTargetMode},
};
use serde_json::json;

fn surface_body(case: &Json, abort: &Json) -> (PlayerBodyRuntime, u32) {
    let variable = json!({"$":"STUConfigVarDynamic","m_identifier":400});
    let data = json!({"version":1,"bodies":{},"missing":[],"graphs":[{
        "index":42,"items":5,"entries":[0],"states":[1,2,3],"remote":[],"sync_vars":[],
        "containers":{},"unknown_nodes":[],"fields":{},
        "header":{"m_nodesBitCount":3,"m_statesBitCount":3,"m_remoteSyncNodesBitCount":3,"m_syncVarsBitCount":3},
        "nodes":[
            {"pos":0,"rid":0,"uid":0,"remote":-1,"state":null,"server_only":false,"client_only":false,
             "class":"STUStatescriptEntry","fields":{"m_outPlug":{"$":"Plug","links":[
                 [1,"m_beginPlug"],[2,"m_beginPlug"],[3,"m_beginPlug"]]}}},
            {"pos":1,"rid":1,"uid":1,"remote":-1,"state":0,"server_only":false,"client_only":false,
             "class":"STU_6154B909","fields":{"m_2BBEEAB8":1,
                 "m_2A7E6E17":variable,
                 "m_62F6795F":{"$":"STUConfigVarFloat","m_value":case["climb_height"]},
                 "m_4999D53A":{"$":"STUConfigVarBool","m_value":case["stay_under_roof"]}}},
            {"pos":2,"rid":2,"uid":2,"remote":-1,"state":1,"server_only":false,"client_only":false,
             "class":"STUStatescriptStateWait","fields":{"m_2BBEEAB8":1,
                 "m_timeout":{"$":"STUConfigVarFloat","m_value":case["publish_after_seconds"]},
                 "m_onFinishedPlug":{"$":"Plug","links":[[4,"m_inPlug"]]}}},
            {"pos":3,"rid":3,"uid":3,"remote":-1,"state":2,"server_only":false,"client_only":false,
             "class":"STUStatescriptStateWait","fields":{"m_2BBEEAB8":1,
                 "m_timeout":{"$":"STUConfigVarFloat","m_value":abort},
                 "m_onFinishedPlug":{"$":"Plug","links":[[1,ABORT_PLUG]]}}},
            {"pos":4,"rid":4,"uid":4,"remote":-1,"state":null,"server_only":false,"client_only":false,
             "class":"STUStatescriptActionSetVar","fields":{"m_out_Var":variable,
                 "m_ADEB6E05":true,"m_value":{"$":"STUConfigVarFloat","m_value":case["minimum_y"]}}}
        ]
    }]});
    let (mut factory, mut spawn) = fixture_body_factory();
    spawn.pose.position = [0.0; 3];
    factory.graphs = Arc::new(GraphStore::from_json(&serde_json::to_vec(&data).unwrap()).unwrap());
    factory.roots = vec![Root::new(1, 42)];
    (factory.start(spawn).unwrap(), spawn.frame)
}

fn platform(edge: f32) -> (Mover, CollisionScene) {
    let cache = CollisionCache {
        header: serde_json::from_value(json!({
            "meshes":[[4,2]],"hulls":0,"models":0,"placements":0,"identifiers":[]
        }))
        .unwrap(),
        meshes: vec![Mesh {
            vertices: vec![
                [-4.0, 0.0, -4.0],
                [-4.0, 0.0, edge],
                [4.0, 0.0, edge],
                [4.0, 0.0, -4.0],
            ],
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
        hulls: Vec::new(),
        models: Vec::new(),
        placements: Vec::new(),
    };
    let scene = CollisionScene::movement_probe(&cache, &Default::default()).unwrap();
    let world = ContactWorld::from_movement_cache(cache, &Default::default()).unwrap();
    let mover = Mover::new(
        MoverSettings::default(),
        Arc::new(world),
        [0.0; 3],
        0,
        MOVER_CATEGORY,
    )
    .unwrap();
    (mover, scene)
}

#[test]
fn delayed_surface_bound_constrains_the_live_mover_only_while_active() {
    let case: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/surface-target-delayed-floor-v1.json"
    ))
    .unwrap();
    let edge = case["platform_edge"].as_f64().unwrap();
    let mode = SurfaceTargetMode {
        min_y: case["minimum_y"].as_f64().unwrap(),
        stay_under_roof: case["stay_under_roof"].as_bool().unwrap(),
        max_climb_height: case["climb_height"].as_f64().unwrap(),
    };
    for (release, early) in [
        ("release_after_seconds", false),
        ("early_abort_seconds", true),
    ] {
        let (mut body, start) = surface_body(&case, &case[release]);
        let (mut mover, scene) = platform(edge as f32);
        assert_eq!(body.surface_target_mode(), None);
        for step in 1..=48 {
            let command = Command {
                frame: start + step,
                forward: if step > 6 { 127 } else { 0 },
                ..Command::default()
            };
            mover
                .step(scene.triangles(), command, 0.016, |mover, command| {
                    body.advance(command, mover, BodyStep::Posed).unwrap();
                    mover.set_surface_target_mode(body.surface_target_mode());
                })
                .unwrap();
            if step == 1 || early || step >= 42 {
                assert_eq!(body.surface_target_mode(), None, "{release} step {step}");
            }
            if step == 6 || step == 42 {
                let states = &body.snapshot().unwrap().instances[&1].states;
                assert_eq!(
                    states.get(&0).is_some_and(|state| state.active),
                    !early && step == 6,
                    "{release} step {step}"
                );
            }
            if step == 6 {
                let snapshot = body.snapshot().unwrap();
                assert!(
                    snapshot.diagnostics.is_empty(),
                    "{:?}",
                    snapshot.diagnostics
                );
                assert_eq!(
                    snapshot.instances[&1].variables[&400],
                    Value::Float(mode.min_y)
                );
            }
            if !early && (6..=35).contains(&step) {
                assert_eq!(body.surface_target_mode(), Some(mode));
            }
            if step == 35 {
                let [_, y, z] = mover.pose().position;
                if early {
                    assert!(z > edge, "the aborted state must not hold the mover: {z}");
                } else {
                    assert!(z > 0.0 && z <= edge && y.abs() < 0.05, "{y} {z}");
                }
            }
        }
    }
}
