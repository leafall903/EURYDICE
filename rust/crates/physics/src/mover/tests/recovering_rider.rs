use super::*;
use crate::{
    collision_cache::{Mesh, Triangle},
    collision_index::SceneTriangle,
    contact_mesh::ContactMesh,
    contact_world::{StaticGeometry, StaticShape},
    surface_mask::MOVER_CATEGORY,
};

#[derive(serde::Deserialize)]
struct Input {
    floor: [[f64; 3]; 3],
    platform_height: f64,
    platform_pitch: f64,
    carry: [f64; 3],
    initial_position: [f64; 3],
    descending_speed: f64,
    dt: f64,
    ticks: u32,
}

#[test]
fn tilted_deck_support_tracks_the_supplied_layer_through_carry_and_jump() {
    use crate::contact_math::ContactFrame;

    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/landing-rider-support-v1.json"
    ))
    .unwrap();
    let case: Input = serde_json::from_value(fixture["input"].clone()).unwrap();
    let rays = TriangleIndex::new([SceneTriangle {
        vertices: case.floor,
        mask: MOVER_CATEGORY,
        surface: 0,
    }])
    .unwrap();
    let base = Arc::new(ContactWorld::new(vec![surface(case.floor)]).unwrap());
    let deck = |offset: f64| {
        let half_pitch = case.platform_pitch * 0.5;
        let shape = StaticShape::new(
            surface(case.floor).geometry().clone(),
            Some(ContactFrame {
                translation: [offset as f32, case.platform_height as f32, 0.0],
                rotation: [0.0, 0.0, half_pitch.sin() as f32, half_pitch.cos() as f32],
            }),
        )
        .unwrap();
        Arc::new(ContactWorld::with_layer(Arc::clone(&base), vec![shape]).unwrap())
    };
    let feet = [0.0, case.platform_height, case.initial_position[2]];
    let first = deck(0.0);
    let other = deck(16.0);
    let mut mover = Mover::new(
        MoverSettings::default(),
        Arc::clone(&first),
        feet,
        0,
        MOVER_CATEGORY,
    )
    .unwrap();
    let step = |mover: &mut Mover, frame, buttons| {
        mover
            .step(
                &rays,
                Command {
                    frame,
                    buttons,
                    ..Command::default()
                },
                case.dt,
                |_, _| {},
            )
            .unwrap();
    };
    let support = |mover: &Mover, world: &ContactWorld| {
        mover.supporting_shape(&rays, world, case.dt).unwrap()
    };
    let expected: Option<u32> =
        serde_json::from_value(fixture["expected"]["fresh_platform"].clone()).unwrap();
    step(&mut mover, 1, 0);
    let grounded = mover.standing_on.expect("tilted deck");
    assert!((grounded.normal[0] + case.platform_pitch.sin()).abs() < 1e-5);
    assert_eq!(support(&mover, &first), expected);
    assert_eq!(support(&mover, &other), None, "same index, different world");
    assert_eq!(support(&mover, &first), expected);

    let moved = deck(case.carry[0]);
    mover
        .set_room_contacts(Arc::clone(&moved), Some((case.carry, &base)), case.dt)
        .unwrap();
    step(&mut mover, 2, 0);
    assert_eq!(mover.pose().position, [case.carry[0], feet[1], feet[2]]);
    assert_eq!(support(&mover, &moved), expected);
    step(&mut mover, 3, JUMP);
    assert_ne!(mover.pose().flags & IN_AIR, 0);
    assert!(mover.standing_on.is_none());
    assert_eq!(support(&mover, &moved), None);
}

fn surface(vertices: [[f64; 3]; 3]) -> StaticShape {
    let mesh = ContactMesh::new(
        Mesh {
            vertices: vertices.map(|point| point.map(|axis| axis as f32)).to_vec(),
            triangles: vec![Triangle {
                corners: [0, 1, 2],
                wings: [-1; 3],
                mask: MOVER_CATEGORY,
                surface: 0,
            }],
        },
        [1.0; 3],
        MOVER_CATEGORY,
    )
    .unwrap();
    StaticShape::new(StaticGeometry::Mesh(Arc::new(mesh)), None).unwrap()
}

#[test]
fn room_layer_does_not_claim_a_rider_recovering_on_the_floor() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/landing-rider-support-v1.json"
    ))
    .unwrap();
    assert_eq!(fixture["case_id"], "landing-rider-support.synthetic.v1");
    let case: Input = serde_json::from_value(fixture["input"].clone()).unwrap();
    let expected = &fixture["expected"];
    let rays = TriangleIndex::new([SceneTriangle {
        vertices: case.floor,
        mask: MOVER_CATEGORY,
        surface: 0,
    }])
    .unwrap();
    let base = Arc::new(ContactWorld::new(vec![surface(case.floor)]).unwrap());
    let deck = case.floor.map(|[x, _, z]| [x, case.platform_height, z]);
    let layer = ContactWorld::with_layer(Arc::clone(&base), vec![surface(deck)]).unwrap();
    let settings = MoverSettings::default();
    let make_mover =
        |feet| Mover::new(settings, Arc::clone(&base), feet, 0, MOVER_CATEGORY).unwrap();
    let mut mover = make_mover(case.initial_position);
    mover.posture.begin_velocity_launch();
    mover.pose.velocity[1] = case.descending_speed;
    let mut checked = 0;
    for frame in 1..=case.ticks {
        mover
            .step(
                &rays,
                Command {
                    frame,
                    ..Command::default()
                },
                case.dt,
                |_, _| {},
            )
            .unwrap();
        let feet = mover.pose().position;
        if mover.landing_recovery.is_none() || case.platform_height - feet[1] > settings.step_up {
            continue;
        }
        assert_eq!(mover.pose().flags & IN_AIR, 0);
        // A fresh standing mover can step up from these feet. The one in
        // recovery is already seated on the base, below the candidate deck.
        let fresh = make_mover(feet);
        let support = |body: &Mover, world: &ContactWorld| {
            serde_json::json!(body.supporting_shape(&rays, world, case.dt).unwrap())
        };
        assert_eq!(support(&fresh, &base), expected["base_support"]);
        assert_eq!(support(&fresh, &layer), expected["fresh_platform"]);
        assert_eq!(support(&mover, &layer), expected["recovering_platform"]);
        checked += 1;
    }
    assert!(checked > 0, "the landing must enter the deck's step range");
    assert!(mover.landing_recovery.is_none());
    assert!(mover.pose().position[1].abs() <= SCRIPT_STEP);
}
