use super::*;
use crate::{
    collision_cache::{CollisionCache, Mesh, Triangle},
    game_bots::{Bot, BotWalk},
    game_combat::{PlayerBodyState, RoomSimulation},
    game_replication::BodyId,
    script_expr::EntityRelation,
    script_graph::RoomSpatialNeeds,
};
use std::time::Duration;

fn bot(wire: u32, team: u8, slot: Option<u8>, position: Vec3) -> Bot {
    let mut actor = Bot::practice_target(
        wire,
        1,
        2,
        "Target".into(),
        100.0,
        position,
        0.0,
        BotWalk::default(),
        100,
    );
    actor.slot = slot;
    Arc::make_mut(&mut actor.spawn).team = team;
    actor
}

fn player(wire: u32, owner: u32, slot: u8, generation: u64, position: Vec3) -> PlayerBodyState {
    let mover = Mover::new(
        MoverSettings::default(),
        Arc::new(ContactWorld::new(Vec::new()).unwrap()),
        position,
        0,
        0x18,
    )
    .unwrap();
    PlayerBodyState::new(
        BodyId {
            entity: wire,
            generation,
        },
        owner,
        slot,
        0,
        1,
        mover,
        None,
        100,
        None,
    )
}

fn scene(actors: Vec<Bot>) -> (RoomSimulation, PlayerBodyRuntime, Site) {
    let (factory, mut spawn) = fixture_body_factory();
    spawn.pose.position = [0.0; 3];
    let body = factory.start(spawn).unwrap();
    let mut room = RoomSimulation::new(actors).unwrap();
    room.spawn_player_body(player(spawn.entity, spawn.controller, 0, 1, [0.0; 3]))
        .unwrap();
    // A wall across the centre line at z=5 leaves the near targets visible.
    let wall = CollisionCache {
        header: serde_json::from_str(
            r#"{"meshes":[[4,2]],"hulls":0,"models":0,"placements":0,"identifiers":[]}"#,
        )
        .unwrap(),
        meshes: vec![Mesh {
            vertices: vec![
                [-1.0, -2.0, 5.0],
                [1.0, -2.0, 5.0],
                [1.0, 4.0, 5.0],
                [-1.0, 4.0, 5.0],
            ],
            triangles: [[0, 2, 1], [0, 3, 2]]
                .into_iter()
                .map(|corners| Triangle {
                    corners,
                    wings: [-1; 3],
                    mask: 0x18,
                    surface: 0,
                })
                .collect(),
        }],
        hulls: Vec::new(),
        models: Vec::new(),
        placements: Vec::new(),
    };
    let ground = CollisionScene::movement_probe(&wall, &Default::default()).unwrap();
    room.enable_spatial_queries(false, Arc::new(ground), RoomSpatialNeeds::EntityTags);
    let site = Site {
        entity: spawn.entity,
        instance: 1,
        graph: 42,
        node: None,
    };
    (room, body, site)
}

fn tracker(body: &mut PlayerBodyRuntime, site: Site, fields: &Json) -> Component {
    let data = serde_json::json!({"version":1,"bodies":{},"missing":[],
        "view_sight_profiles":{"0x069000000000FF11":{"static_mask":2,"block_actor_flags":0,"samples":[0.5]}},
        "graphs":[{
        "index":42,"items":2,"entries":[0],"states":[1],"remote":[],"sync_vars":[],
        "containers":{},"unknown_nodes":[],"fields":{},
        "header":{"m_nodesBitCount":2,"m_statesBitCount":2,"m_remoteSyncNodesBitCount":2,"m_syncVarsBitCount":2},
        "nodes":[
            {"pos":0,"rid":0,"uid":0,"remote":-1,"state":null,"server_only":false,"client_only":false,
             "class":"STUStatescriptEntry","fields":{"m_outPlug":{"$":"Plug","links":[[1,"m_beginPlug"]]}}},
            {"pos":1,"rid":1,"uid":1,"remote":-1,"state":0,"server_only":false,"client_only":false,
             "class":"STUStatescriptStateTrackTargets","fields":fields}
        ]
    }]});
    let graphs = Arc::new(GraphStore::from_json(&serde_json::to_vec(&data).unwrap()).unwrap());
    Component::start(
        graphs,
        site.entity,
        crate::script_wire::Variables::new(),
        vec![Root::new(1, 42)],
        100,
        &mut body.script_world(),
        MAX_INIT_WORK,
    )
    .unwrap()
}

#[test]
fn current_possession_round_trips_live_players_and_seated_bots_across_replacement() {
    use EntityRelation::{CurrentPossessor, OwningController, PossessedBody};
    let case: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/target-query-identity-v1.json"
    ))
    .unwrap();
    let wire = |key: &str| serde_json::from_value::<u32>(case["input"][key].clone()).unwrap();
    let ally = wire("seated_ally");
    let enemy = wire("seated_enemy");
    let unseated = wire("unseated");
    let peer = wire("player");
    let owner = wire("player_controller");
    let replacement = wire("replacement");
    let none = Some(case["expected"]["uncontrolled"].as_u64().unwrap() as u32);
    let ordinary_owner = Some(case["expected"]["ordinary_body_owner"].as_u64().unwrap() as u32);
    let friendly = bot(ally, 0, Some(2), [0., 0., 2.]);
    let hostile = bot(enemy, 1, Some(3), [0., 0., 3.]);
    let friendly_controller = friendly.controller().unwrap();
    let hostile_controller = hostile.controller().unwrap();
    let (mut room, mut body, site) = scene(vec![
        friendly,
        hostile,
        bot(unseated, 1, None, [0., 0., 4.]),
    ]);
    room.spawn_player_body(player(peer, owner, 1, 1, [1., 0., 2.]))
        .unwrap();
    let original = room.capture_spatial_frame(100).unwrap().unwrap();
    body.env_mut().spatial_frame = Some(Arc::clone(&original));
    {
        let mut world = body.script_world();
        for (actor, controller) in [
            (ally, friendly_controller),
            (enemy, hostile_controller),
            (peer, owner),
        ] {
            assert_eq!(
                world.related_entity(site, CurrentPossessor, actor),
                Some(controller)
            );
            assert_eq!(
                world.related_entity(site, PossessedBody, controller),
                Some(actor)
            );
            assert_eq!(
                world.related_entity(site, OwningController, actor),
                ordinary_owner
            );
        }
        assert_eq!(world.related_entity(site, CurrentPossessor, unseated), none);
        assert_eq!(world.related_entity(site, PossessedBody, 0), none);
    }

    room.kill_bot_for_test(enemy, 101, Duration::from_millis(16));
    room.swap_player_body(player(replacement, owner, 1, 2, [1., 0., 2.]))
        .unwrap();
    let next = room.capture_spatial_frame(101).unwrap().unwrap();
    assert_eq!(original.controller_body(owner), Some(peer));
    assert_eq!(original.controller_body(hostile_controller), Some(enemy));
    assert_eq!(next.last_controller(enemy), Some(hostile_controller));
    body.env_mut().spatial_frame = Some(next);
    let mut world = body.script_world();
    assert_eq!(world.related_entity(site, CurrentPossessor, enemy), none);
    assert_eq!(world.related_entity(site, CurrentPossessor, peer), none);
    assert_eq!(
        world.related_entity(site, PossessedBody, hostile_controller),
        None
    );
    assert_eq!(
        world.related_entity(site, PossessedBody, owner),
        Some(replacement)
    );
    assert_eq!(
        world.related_entity(site, CurrentPossessor, replacement),
        Some(owner)
    );
    let generation = case["input"]["reused_generation"].as_u64().unwrap();
    room.swap_player_body(player(peer, owner, 1, generation, [2., 0., 2.]))
        .unwrap();
    let reused = room.capture_spatial_frame(102).unwrap().unwrap();
    assert_ne!(original.body_generation(peer), reused.body_generation(peer));
    body.env_mut().spatial_frame = Some(reused);
    let mut world = body.script_world();
    assert_eq!(world.related_entity(site, PossessedBody, owner), Some(peer));
    assert_eq!(
        world.related_entity(site, CurrentPossessor, peer),
        Some(owner)
    );
    assert_eq!(
        world.related_entity(site, CurrentPossessor, replacement),
        none
    );
}

#[test]
fn narrow_aim_tracks_both_capsule_ends_and_respects_range_and_occlusion() {
    let case: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/target-query-cone-v1.json"
    ))
    .unwrap();
    let origin: Vec3 = serde_json::from_value(case["origin"].clone()).unwrap();
    let actors: Vec<(u32, Vec3)> = serde_json::from_value(case["actors"].clone()).unwrap();
    let (room, mut body, site) = scene(
        actors
            .into_iter()
            .map(|(wire, at)| bot(wire, 1, None, at))
            .collect(),
    );
    body.env_mut().spatial_frame = room.capture_spatial_frame(100).unwrap();
    let filter = serde_json::json!({"$":"STUConfigVarFilter","m_66747E7D":2});
    for row in case["cases"].as_array().unwrap() {
        let (pitch, range, visible, expected): (f64, f64, bool, Vec<u32>) =
            serde_json::from_value(row.clone()).unwrap();
        let selected = body
            .script_world()
            .cone_targets_directed(
                site,
                0,
                origin,
                range,
                0.,
                0.08,
                Some(0.),
                Some(pitch),
                visible,
                &filter,
            )
            .unwrap();
        let ids: Vec<_> = selected.iter().map(|sample| sample.entity).collect();
        assert_eq!(ids, expected, "{row}");
    }
}

#[test]
fn owner_sweep_preserves_native_mask_alternatives_and_resamples_one_live_lock() {
    use serde_json::json;
    let case: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/target-query-filter-v1.json"
    ))
    .unwrap();
    let actors: Vec<(u32, u8, Vec3)> = serde_json::from_value(case["actors"].clone()).unwrap();
    let (mut room, mut body, site) = scene(
        actors
            .into_iter()
            .map(|(wire, team, at)| bot(wire, team, None, at))
            .collect(),
    );
    body.env_mut().spatial_frame = room.capture_spatial_frame(100).unwrap();
    for row in case["cases"].as_array().unwrap() {
        let m = &row["masks"];
        let r = &row["relation"];
        let mut filter = json!({
            "$":"STUConfigVarFilter",
            "m_84065FD1":m[0],"m_1E14CCA8":m[1],"m_4EA686DB":m[2],
            "m_27CF71D5":r[0],"m_66747E7D":r[1],"m_89831602":r[2]
        });
        if let Some(tag) = row.get("excluded_tag") {
            filter["m_8B2A4DF3"] = json!({"$":"STU_357DABBB","m_7D7C86A1":tag});
        }
        let selected = body
            .script_world()
            .swept_tracked_targets(
                site,
                site.entity,
                [0., 1., 0.],
                Some([0., 1., 5.]),
                false,
                0.5,
                None,
                false,
                &filter,
            )
            .unwrap();
        let ids: Vec<_> = selected.iter().map(|sample| sample.entity).collect();
        assert_eq!(json!(ids), row["expected"], "{}", row["name"]);
    }

    let lock = &case["lock"];
    let mut component = tracker(&mut body, site, &lock["fields"]);
    let check = |component: &Component, index: usize| {
        let snapshot = component.snapshot().unwrap();
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
        let ids: Vec<u32> = serde_json::from_value(lock["expected"][index].clone()).unwrap();
        let list = Value::Array(ids.into_iter().map(Value::Entity).collect());
        assert_eq!(snapshot.instances[&1].variables.get(&712), Some(&list));
    };
    check(&component, 0);
    room.body_mut(7202).unwrap().position = [8., 0., 3.];
    body.env_mut().spatial_frame = room.capture_spatial_frame(101).unwrap();
    component
        .resample_tracked_targets(&mut body.script_world())
        .unwrap();
    check(&component, 1);
    room.kill_bot_for_test(7203, 102, Duration::from_millis(32));
    body.env_mut().spatial_frame = room.capture_spatial_frame(102).unwrap();
    component
        .resample_tracked_targets(&mut body.script_world())
        .unwrap();
    check(&component, 2);
}

#[test]
fn view_masks_use_real_health_eligibility_before_applying_the_lock_limit() {
    use crate::{game_combat::DAMAGEABLE_BODY_MASK, mover_settings::MoverCatalog};
    let case: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/target-query-filter-v1.json"
    ))
    .unwrap();
    let view = &case["view"];
    let actors: Vec<(u32, u8, Vec3)> = serde_json::from_value(case["actors"].clone()).unwrap();
    let (mut room, mut body, site) = scene(
        actors
            .into_iter()
            .map(|(wire, team, at)| bot(wire, team, None, at))
            .collect(),
    );
    room.enable_spatial_actor_rays(Arc::new(MoverCatalog::with_entries([(
        2,
        MoverSettings::default(),
    )])));
    let peer = view["without_vitals"].as_u64().unwrap() as u32;
    room.spawn_player_body(player(peer, 7300, 1, 1, [0., 0., 1.]))
        .unwrap();
    let query = |body: &mut PlayerBodyRuntime, mask, limit| {
        let query = crate::script_init::ViewTargetQuery {
            source: site.entity,
            offset: [0., 1., 0.],
            eye_heading: Some(0.),
            eye_pitch: Some(0.),
            range: 8.,
            aperture: 40.,
            limit,
            profile: 0,
            masks: [mask, 0, 0],
            ranking: &Json::Null,
            sight: None,
        };
        body.script_world().view_targets(site, &query).unwrap()
    };
    body.env_mut().spatial_frame = room.capture_spatial_frame(100).unwrap();
    assert_eq!(
        serde_json::json!(query(&mut body, 1, 8)),
        view["all_bodies"]
    );
    assert_eq!(
        serde_json::json!(query(&mut body, DAMAGEABLE_BODY_MASK, 8)),
        view["damageable"]
    );
    assert_eq!(query(&mut body, DAMAGEABLE_BODY_MASK, 1), [7201]);
    room.kill_bot_for_test(7202, 101, Duration::from_millis(16));
    body.env_mut().spatial_frame = room.capture_spatial_frame(101).unwrap();
    assert_eq!(
        serde_json::json!(query(&mut body, DAMAGEABLE_BODY_MASK, 8)),
        view["after_death"]
    );
}

#[test]
fn profiled_view_tracker_uses_live_input_pitch_and_retargets_on_the_authored_period() {
    use crate::mover_settings::MoverCatalog;
    use serde_json::json;
    let case: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/target-query-eye-pitch-v1.json"
    ))
    .unwrap();
    let layout: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/script-view-targets-v1.json"
    ))
    .unwrap();
    let actors: Vec<(u32, u8, Vec3)> = serde_json::from_value(case["actors"].clone()).unwrap();
    let (mut room, mut body, site) = scene(
        actors
            .into_iter()
            .map(|(wire, team, at)| bot(wire, team, None, at))
            .collect(),
    );
    room.enable_spatial_actor_rays(Arc::new(MoverCatalog::with_entries([(
        2,
        MoverSettings::default(),
    )])));
    body.env_mut().spatial_frame = room.capture_spatial_frame(100).unwrap();
    body.pose_mut().eye_position = Some(serde_json::from_value(case["eye"].clone()).unwrap());
    let mut fields = layout["input"]["field_shape"].clone();
    fields["m_8DCA77B6"] = Json::Null;
    fields["m_05BE62DD"] = json!({"$":"STU_21A13145","m_entity":{"$":"STU_B5A0CAF0"}});
    fields["m_D45E22FA"] = json!({"$":"STU_C8C4C20D","m_entity":{"$":"STU_B5A0CAF0"}});
    fields["m_C39691D9"]["m_value"] = json!(1);
    fields["m_filter"]["m_27CF71D5"] = json!(1);
    fields["m_filter"]["m_84065FD1"] = json!(0);
    fields["m_filter"]["m_1E14CCA8"] = json!(1);
    let samples: Vec<(u32, i32, u32)> = serde_json::from_value(case["samples"].clone()).unwrap();
    body.pose_mut().movement.pitch = samples[0].1;
    let mut component = tracker(&mut body, site, &fields);
    for (frame, pitch, expected) in samples {
        body.pose_mut().movement.pitch = pitch;
        if frame > 100 {
            component
                .advance_frame(frame, &mut body.script_world())
                .unwrap();
        }
        let snapshot = component.snapshot().unwrap();
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
        assert_eq!(
            snapshot.instances[&1].variables.get(&64),
            Some(&Value::Array(vec![Value::Entity(expected)])),
            "frame={frame} pitch={pitch}"
        );
    }
}

#[test]
fn attacking_sighting_source_and_attacked_bots_share_uniform_filter_flags() {
    use crate::{game_combat::DAMAGEABLE_BODY_MASK, mover_settings::MoverCatalog};
    let attacking = 7201;
    let attacked = 7202;
    let (mut room, mut body, site) = scene(vec![
        bot(attacking, 1, None, [0., 0., 4.]),
        bot(attacked, 1, None, [2., 0., 4.]),
    ]);
    room.enable_spatial_actor_rays(Arc::new(MoverCatalog::with_entries([(
        2,
        MoverSettings::default(),
    )])));
    let raw_native = crate::match_scene::team_bit(1).unwrap() | 1;
    body.owner_input_mut().sighting_source = Some(crate::pve_encounter::messages::SightingSource {
        entity: attacking,
        position: [0., 0., 4.],
        tags: [None; crate::pve_encounter::messages::SIGHTING_TAGS.len()],
        filter_flags: Some(raw_native),
    });
    body.env_mut().spatial_frame = room.capture_spatial_frame(100).unwrap();
    let attacking_flags = body
        .script_world()
        .entity_filter_flags(site, attacking)
        .expect("attacking bot filter flags");
    let attacked_flags = body
        .script_world()
        .entity_filter_flags(site, attacked)
        .expect("attacked bot filter flags");
    assert_eq!(
        attacking_flags, attacked_flags,
        "attacking and attacked bots must share identical targeting eligibility"
    );
    assert_ne!(
        attacking_flags & DAMAGEABLE_BODY_MASK,
        0,
        "live attacking bot must retain DAMAGEABLE_BODY_MASK"
    );
    // Without a spatial frame, settled sighting_source still falls back to its cached flags.
    body.env_mut().spatial_frame = None;
    assert_eq!(
        body.script_world().entity_filter_flags(site, attacking),
        Some(raw_native)
    );
}
