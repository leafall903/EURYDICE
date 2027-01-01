use super::*;
use crate::pvp_mode::{MODE_ASSAULT, START_IMMEDIATELY};

#[test]
fn fracture_mask_uses_authored_ranges_and_preserves_intact_zones() {
    let contract: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/map-breakable-placement-v1.json"
    ))
    .unwrap();
    let mut scene = PreparedScene::fixture_for_bots(Vec::new());
    scene.fracture_zones =
        Arc::new(serde_json::from_value(contract["fracture_zones"].clone()).unwrap());
    assert_eq!(scene.map_fracture_mask(), [u8::MAX; 256]);
    scene.breakables.mark_broken(2);
    scene.breakables.mark_broken(25); // No authored zones.
    let mask = scene.map_fracture_mask();
    assert_eq!(&mask[..3], &[0x7f, 0x02, 0xff]);
    scene.breakables.mark_broken(3);
    assert_eq!(&scene.map_fracture_mask()[..3], &[0x7f, 0, 0xff]);
    scene.breakables.clear();
    assert_eq!(scene.map_fracture_mask(), [u8::MAX; 256]);
}

#[test]
#[ignore = "tier:t3a-runtime: requires a derived 104319 runtime with expanded static roots"]
fn prepared_kanezaka_loads_the_ray_only_breakable_root() {
    let _runtime = crate::test_support::runtime::shared_runtime_104319()
        .root_dir()
        .to_path_buf();
    let assets = crate::test_support::runtime::shared_runtime_104319().scene_assets();
    let maps = crate::test_support::runtime::shared_runtime_104319().maps();
    let map = maps
        .game_map(
            0x0800_0000_0000_0CD3,
            0x0230_0000_0000_001E,
            "Deathmatch",
            true,
            &[8],
        )
        .unwrap();
    let scene = assets.prepare_custom(map, 0, START_IMMEDIATELY).unwrap();
    assert!(!Arc::ptr_eq(&scene.combat_rays, &scene.ground));

    // Sample one authored face of client placement 59 from 5 cm in front of it.
    let placement = 59;
    let origin = [-15.675456, 12.128140, 12.808833];
    let direction = [-0.44147525, -0.46946599, -0.76465763];
    let category = 0x04;
    let query = |geometry: &CollisionScene| {
        geometry
            .cast_weapon_ray(origin, direction, 0.075, category, Some(&scene.breakables))
            .unwrap()
    };
    let result = query(&scene.combat_rays);
    assert!(result.wall.is_none());
    let distance = result
        .breakables
        .iter()
        .find_map(|&(distance, id)| (id == placement).then_some(distance))
        .unwrap();
    assert!((distance - 0.05).abs() < 0.001);
    let movement = query(&scene.ground);
    assert!(movement.wall.is_none() && movement.breakables.is_empty());

    assert_eq!(
        scene.fracture_zones.get(&(placement as u32)),
        Some(&(21, 1))
    );
    scene.breakables.mark_broken(placement);
    let broken = query(&scene.combat_rays);
    assert!(broken.wall.is_none() && broken.breakables.is_empty());
    assert_eq!(scene.map_fracture_mask()[2], 0b1101_1111);
}

#[test]
#[ignore = "tier:t3a-runtime: requires a derived 104319 runtime with fracture ranges"]
fn prepared_paris_fracture_clears_the_fence_support_and_sets_the_world_mask() {
    let _runtime = crate::test_support::runtime::shared_runtime_104319()
        .root_dir()
        .to_path_buf();
    let assets = crate::test_support::runtime::shared_runtime_104319().scene_assets();
    let maps = crate::test_support::runtime::shared_runtime_104319().maps();
    let map = maps
        .game_map(
            0x0800_0000_0000_0891,
            MODE_ASSAULT,
            "Assault",
            false,
            &[6, 6],
        )
        .unwrap();
    let mut scene = assets.prepare_custom(map, 0, START_IMMEDIATELY).unwrap();
    assert!(!Arc::ptr_eq(&scene.combat_rays, &scene.ground));

    let x = -117.259766;
    let z = -80.785156;
    let placement = 791;
    let origin = [x, 14.25, z];
    let direction = [0.0, -1.0, 0.0];
    let weapon_mask = crate::scene_assets::weapon_terrain_category(&scene.combat_rays);
    let before = scene
        .combat_rays
        .cast_weapon_ray(origin, direction, 1.5, weapon_mask, Some(&scene.breakables))
        .unwrap();
    assert!(before.breakables.iter().any(|&(_, id)| id == placement));
    let height = |scene: &PreparedScene| {
        scene
            .movement_index()
            .ground_with_breakables(x, z, 14.25, 12.75, 0x10, Some(&scene.breakables))
            .unwrap()
            .y
    };
    assert!((height(&scene) - 14.0).abs() < 0.01);
    let (_, queries) = scene.bot_simulation();
    assert!(
        queries
            .projectile_wall(origin, direction, 1.5, 0.0)
            .unwrap()
            .is_some()
    );
    assert!(scene.breakables.is_broken(placement));
    assert!((height(&scene) - 13.0367).abs() < 0.02);
    let after = scene
        .combat_rays
        .cast_weapon_ray(origin, direction, 1.5, weapon_mask, Some(&scene.breakables))
        .unwrap();
    assert!(!after.breakables.iter().any(|&(_, id)| id == placement));
    let &(first, count) = scene.fracture_zones.get(&(placement as u32)).unwrap();
    assert_ne!(count, 0);
    let mask = scene.map_fracture_mask();
    for bit in usize::from(first)..usize::from(first) + usize::from(count) {
        assert_eq!(mask[bit / 8] & (1 << (bit % 8)), 0);
    }
}

#[test]
#[ignore = "tier:t3a-runtime: requires a derived 104319 runtime with fracture ranges"]
fn prepared_practice_range_keeps_railings_the_client_cannot_break() {
    let runtime = crate::test_support::runtime::shared_runtime_104319()
        .root_dir()
        .to_path_buf();
    let assets = SceneAssets::load(&runtime).unwrap();
    let scene = assets.prepare(GameMap::practice_range()).unwrap();
    // The ramp railing has no fracture zone, so the client always shows it.
    for railing in [242, 243, 255] {
        assert!(!scene.fracture_zones.contains_key(&railing));
        assert!(!scene.breakables.mark_broken(railing as usize));
    }
    let (&zoned, _) = scene.fracture_zones.iter().next().unwrap();
    assert!(scene.breakables.mark_broken(zoned as usize));
    assert_ne!(scene.map_fracture_mask(), [u8::MAX; 256]);
}

#[test]
fn placed_layers_use_the_explicit_weapon_category_and_only_fracture_the_rear_bar() {
    use crate::collision_cache::{Mesh, RAY_GEOMETRY, RAY_PROP_SCOPE, Shape, Triangle};
    use serde_json::{Value as Json, json};

    let contract: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/railing-collision-layers-v1.json"
    ))
    .unwrap();
    let input = &contract["input"];
    let expected = &contract["expected"];
    let category: u16 = serde_json::from_value(input["weapon_terrain_category"].clone()).unwrap();
    let [front, rear]: [usize; 2] = serde_json::from_value(input["placement_ids"].clone()).unwrap();
    let origins: [[f64; 3]; 2] = [
        serde_json::from_value(input["gap_origin"].clone()).unwrap(),
        serde_json::from_value(input["bar_origin"].clone()).unwrap(),
    ];
    let translations: [[f32; 3]; 2] =
        serde_json::from_value(input["translations"].clone()).unwrap();
    let band = |key: &str, mask| {
        let [lo, hi]: [f32; 2] = serde_json::from_value(input[key].clone()).unwrap();
        Shape::Mesh {
            mask,
            mesh: Mesh {
                vertices: vec![
                    [-1.0, lo, 0.0],
                    [1.0, lo, 0.0],
                    [1.0, hi, 0.0],
                    [-1.0, hi, 0.0],
                ],
                triangles: [[0, 2, 1], [0, 3, 2]]
                    .map(|corners| Triangle {
                        corners,
                        wings: [-1; 3],
                        mask,
                        surface: 0,
                    })
                    .into(),
            },
        }
    };
    let map = 0x0800_0000_0000_4242;
    let identity = RayCacheIdentity {
        map_guid: map,
        collision_ckey: "synthetic-overlay",
        placement_ckey: None,
        prop_records_sha256: None,
    };
    let cache = CollisionCache {
        header: serde_json::from_value(json!({
            "meshes": [], "hulls": 0, "models": 1, "placements": 2, "identifiers": [],
            "geometry": RAY_GEOMETRY, "category_mask": 65535, "prop_scope": RAY_PROP_SCOPE,
            "map": format!("0x{map:016X}"), "chunk": format!("0x{:016X}", chunk_guid(map)),
            "ckey": identity.collision_ckey, "weapon_terrain_category": category,
            "breakable_model_shapes": {"0": [0, 1]},
            "breakable_placement_ids": {"0": front, "1": rear},
            "breakable_zone_ranges": {(rear.to_string()): [0, 1]}
        }))
        .unwrap(),
        meshes: Vec::new(),
        hulls: Vec::new(),
        models: vec![vec![
            band("movement_band", MOVER_CATEGORY),
            band("crossbar_band", category),
        ]],
        placements: translations
            .map(|translation| Placement {
                model: 0,
                group: 0,
                translation,
                scale: [1.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
            })
            .into(),
    };
    let mut scene = PreparedScene::fixture_for_bots(Vec::new());
    scene.breakables = Arc::new(BreakableState::with_zones(
        &cache.header.breakable_zone_ranges,
    ));
    let groups = BTreeSet::new();
    scene.combat_rays = Arc::new(CollisionScene::expanded_rays(&cache, &groups, identity).unwrap());
    scene.combat_sweeps = Some(Arc::new(
        ContactWorld::from_expanded_ray_cache(cache, &groups, identity).unwrap(),
    ));
    let direction = [0.0, 0.0, 1.0];
    let reach = 5.0;
    let mover_hit = scene
        .combat_rays
        .cast_ray(origins[0], direction, reach, MOVER_CATEGORY)
        .unwrap()
        .unwrap();
    assert_eq!(
        scene.combat_rays.ray_hit_breakable_placement(mover_hit),
        Some(front)
    );
    let state = Arc::clone(&scene.breakables);
    let (_, queries) = scene.bot_simulation();
    let hitscan = || {
        queries
            .combat_weapon_ray(origins[0], direction, reach)
            .unwrap()
    };
    for radius in serde_json::from_value::<Vec<f32>>(input["radii"].clone()).unwrap() {
        state.clear();
        let ray = hitscan();
        assert!(ray.wall.is_none());
        assert_eq!(ray.breakables.len(), 1);
        assert_eq!(ray.breakables[0].1, rear);
        for (origin, key) in origins.into_iter().zip(["through_gap", "at_bar"]) {
            let (_, id) = queries
                .projectile_surface(origin, direction, reach, radius)
                .unwrap()
                .unwrap();
            assert_eq!(json!(id), expected[key]);
        }
        assert_eq!(state.broken_count(), 0);
        assert!(
            queries
                .projectile_wall(origins[1], direction, reach, radius)
                .unwrap()
                .is_some()
        );
        assert_eq!(state.broken_count(), 0);
        assert!(
            queries
                .projectile_wall(origins[0], direction, reach, radius)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            json!(state.broken_placements()),
            expected["after_gap_impact"]
        );
        assert!(hitscan().breakables.is_empty());
        assert!(
            queries
                .projectile_surface(origins[0], direction, reach, radius)
                .unwrap()
                .is_none()
        );
        assert!(
            queries
                .projectile_surface(origins[1], direction, reach, radius)
                .unwrap()
                .is_some()
        );
    }
}

#[test]
#[ignore = "tier:t3a-runtime: requires 104319 Practice Range expanded collision geometry"]
fn prepared_railings_distinguish_the_open_frame_infill_and_movement_proxy() {
    use crate::contact_gjk::sweep::MeshProbe;

    let assets = crate::test_support::runtime::shared_runtime_104319().scene_assets();
    let scene = assets.prepare(GameMap::practice_range()).unwrap();
    let world = scene.combat_sweeps.as_ref().unwrap();
    // Sample the authored face categories directly. These are geometry
    // controls, not a claim about a particular weapon's retail query mask.
    let frame_faces = 0x0640;
    let solid_proxy = 0x111a;
    let infill = 0x17c4;
    for (placement, local_y, category, expected_face) in [
        (255, 0.23, frame_faces, None), // Gap on the inclined railing.
        (255, 0.23, MOVER_CATEGORY, Some(solid_proxy)),
        (255, 0.565, frame_faces, Some(frame_faces)), // Adjacent upper bar.
        (242, 0.47, frame_faces, Some(infill)),       // Flat railing has an extra hull.
        (242, 0.47, MOVER_CATEGORY, Some(solid_proxy)),
    ] {
        let frame = world
            .shapes()
            .iter()
            .find(|shape| shape.breakable_placement() == Some(placement))
            .and_then(|shape| shape.frame())
            .unwrap();
        let start = frame.place([0.48, local_y, -0.11]);
        let end = frame.place([0.48, local_y, 0.11]);
        let delta: [f64; 3] = std::array::from_fn(|i| f64::from(end[i]) - f64::from(start[i]));
        let length = delta.iter().map(|x| x * x).sum::<f64>().sqrt();
        let ray = scene
            .combat_rays
            .cast_ray_with_breakables(
                start.map(f64::from),
                delta.map(|v| v / length),
                length,
                category,
                Some(&scene.breakables),
            )
            .unwrap();
        let swept = world
            .projectile_sweep_with_breakables(
                MeshProbe {
                    points: &[[0.0; 3]],
                    radius: 0.01,
                    start,
                    end,
                    category,
                },
                Some(&scene.breakables),
            )
            .unwrap();
        assert_eq!(
            ray.map(|hit| hit.mask),
            expected_face,
            "ray {placement} {local_y}"
        );
        assert_eq!(
            swept.map(|hit| world.shape(hit.shape).unwrap().geometry().mask()),
            expected_face,
            "sweep {placement} {local_y}"
        );
        if let Some(hit) = ray {
            assert_eq!(
                scene.combat_rays.ray_hit_breakable_placement(hit),
                Some(placement)
            );
            assert_eq!(
                world.shape_breakable_placement(swept.unwrap().shape),
                Some(placement)
            );
        }
    }
    assert_eq!(scene.breakables.broken_count(), 0);
}
