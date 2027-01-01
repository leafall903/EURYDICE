use super::*;
use crate::{
    contact_world::ContactWorld,
    game_combat::PlayerBodyState,
    game_replication::BodyId,
    mover::Mover,
    mover_settings::{MoverCatalog, MoverSettings},
};

fn room_with_player(edge: f32, ceiling: Option<f32>) -> RoomSimulation {
    let mut vertices = vec![
        [-4.0, 0.0, -4.0],
        [-4.0, 0.0, edge],
        [4.0, 0.0, edge],
        [4.0, 0.0, -4.0],
    ];
    let mut faces = vec![[0, 1, 2], [0, 2, 3]];
    if let Some(y) = ceiling {
        // The entire horizontal fan clears this roof. Only the standing
        // capsule at the destination can detect insufficient headroom.
        vertices.extend([
            [-4.0, y, 32.0],
            [-4.0, y, edge],
            [4.0, y, edge],
            [4.0, y, 32.0],
        ]);
        faces.extend([[4, 6, 5], [4, 7, 6]]);
    }
    let cache = make_cache(vertices, faces);
    let rays = CollisionScene::movement_probe(&cache, &Default::default()).unwrap();
    let world = ContactWorld::from_movement_cache(cache, &Default::default()).unwrap();
    let mover = Mover::new(MoverSettings::default(), Arc::new(world), [0.0; 3], 0, 0x18).unwrap();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.enable_spatial_queries(false, Arc::new(rays), RoomSpatialNeeds::Queries);
    room.enable_spatial_actor_rays(Arc::new(MoverCatalog::default()));
    room.spawn_player_body(PlayerBodyState::new(
        BodyId {
            entity: OWNER_ENTITY,
            generation: 1,
        },
        1,
        0,
        0,
        1,
        mover,
        None,
        100,
        None,
    ))
    .unwrap();
    room
}

#[test]
fn selector_checks_player_clearance_at_grounded_feet() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/landing-grounded-clearance-v1.json"
    ))
    .unwrap();
    let json = serde_json::to_vec(&fixture["selector"]).unwrap();
    let graphs = Arc::new(GraphStore::from_json(&json).unwrap());
    for sample in fixture["samples"].as_array().unwrap() {
        let edge = serde_json::from_value(sample["edge"].clone()).unwrap();
        let ceiling = serde_json::from_value(sample["ceiling"].clone()).unwrap();
        let room = room_with_player(edge, ceiling);
        let expected = serde_json::from_value::<Option<[f64; 3]>>(sample["feet"].clone()).unwrap();
        let actual = select_landing(&room, Arc::clone(&graphs), [0.0; 3], 1.5, 0, 0);
        assert_eq!(
            actual,
            expected.map_or(LandingSelection::Invalid, LandingSelection::Point),
            "{sample}"
        );
    }
}
