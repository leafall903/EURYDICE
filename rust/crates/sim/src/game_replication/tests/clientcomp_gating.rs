use crate::{
    clientcomp,
    game_replication::delivery::gate_create_movement,
    script_graph::{EntityCreateComponents, GraphStore},
    world::{Create, EntityUpdate, Movement, Operation, WITH_MOVEMENT},
};

const PROP_DEF: u64 = 0x0400_0000_0000_1330;
const PET_DEF: u64 = 0x0400_0000_0000_1ED3;
const MOVER_DEF: u64 = 0x0400_0000_0000_036C;
const BODY_DEF: u64 = 0x0400_0000_0000_0001;

fn fixture_graphs() -> GraphStore {
    let json = serde_json::json!({
        "version": 1,
        "graphs": [],
        "missing": [],
        "bodies": {},
        "entities": {
            "0x0400000000001330": {
                "name": "Prop",
                "graphs": [],
                "weapons": [],
                "components": ["STUModelComponent", "STUStatescriptComponent"]
            },
            "0x0400000000001ED3": {
                "name": "Pet",
                "graphs": [],
                "weapons": [],
                "components": [
                    "STUSceneComponent",
                    "STUStatescriptComponent",
                    "STUPetComponent",
                    "STUVoiceSetComponent"
                ]
            },
            "0x040000000000036C": {
                "name": "Mover",
                "graphs": [],
                "weapons": [],
                "components": [
                    "STUModelComponent",
                    "STURigidBodyMoverComponent"
                ]
            }
        }
    });
    let bytes = serde_json::to_vec(&json).expect("serialize graph fixture");
    GraphStore::from_json(&bytes).expect("parse graph fixture")
}

fn create_with_movement(definition: u64) -> EntityUpdate {
    let mut create = Create::new(definition, vec![]);
    create.flags |= WITH_MOVEMENT;
    create.movement = Some(Movement::default());
    create.frame_lead = Some(4);
    EntityUpdate {
        entity: 0xc000_0001,
        operation: Some(Operation::Create(Box::new(create))),
        ..EntityUpdate::default()
    }
}

#[test]
fn non_movement_prop_and_pet_never_emit_movement_block() {
    let graphs = fixture_graphs();
    for def in [PROP_DEF, PET_DEF] {
        assert!(!graphs.entity_has_movement(def));
        let mut update = create_with_movement(def);
        gate_create_movement(&mut update, &graphs);
        let Some(Operation::Create(create)) = update.operation else {
            panic!("expected OP_CREATE");
        };
        assert_eq!(create.movement, None);
        assert_eq!(create.flags & WITH_MOVEMENT, 0);
        assert_eq!(create.frame_lead, None);
    }
}

#[test]
fn mover_entity_and_unlisted_body_preserve_movement_block() {
    let graphs = fixture_graphs();
    for def in [MOVER_DEF, BODY_DEF] {
        assert!(graphs.entity_has_movement(def));
        let mut update = create_with_movement(def);
        gate_create_movement(&mut update, &graphs);
        let Some(Operation::Create(create)) = update.operation else {
            panic!("expected OP_CREATE");
        };
        assert!(create.movement.is_some());
        assert_ne!(create.flags & WITH_MOVEMENT, 0);
        assert_eq!(create.frame_lead, Some(4));
    }
}

#[test]
fn graph_store_created_component_applies_implicit_create_adds() {
    let graphs = fixture_graphs();
    assert!(graphs.entity_created_component(PROP_DEF, clientcomp::CREATE_ADDS));
    assert!(graphs.entity_created_component(PROP_DEF, clientcomp::FILTER_WORD));
    assert!(graphs.entity_created_component(PROP_DEF, clientcomp::FILTER_GATE));
    assert!(graphs.entity_created_component(PET_DEF, clientcomp::FILTER_WORD));
    assert!(graphs.entity_created_component(PET_DEF, clientcomp::FILTER_GATE));
    assert!(!graphs.entity_created_component(PROP_DEF, clientcomp::MOVEMENT));
    assert!(!graphs.entity_created_component(PET_DEF, clientcomp::MOVEMENT));
    assert!(graphs.entity_created_component(MOVER_DEF, clientcomp::MOVEMENT));
}

#[test]
fn entity_create_components_round_trips_movement_bit() {
    let mover = EntityCreateComponents::from_component_names(["STUSimpleMovementComponent"]);
    assert!(mover.has_movement);
    assert!(mover.requires_create_movement());
    assert_eq!(EntityCreateComponents::from_bits(mover.to_bits()), mover);

    let prop = EntityCreateComponents::from_component_names([
        "STUModelComponent",
        "STUStatescriptComponent",
    ]);
    assert!(!prop.has_movement);
    assert!(!prop.requires_create_movement());
}
