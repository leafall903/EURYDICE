//! Viewer-alias generation and create-remapping regressions.
//!
//! OpenWatch provenance (read-only comparison):
//! `internal/game/projectiles/projectiles.go:530-605` (`ShotSeen`, `Release`,
//! `HoldsOwnerCreate`). EURYDICE additionally remaps `movement_parent` and
//! component 72 owner references atomically from the same peer-local
//! `ProjectileReferences` snapshot generation.

use super::*;

const CONTRACT: &str =
    include_str!("../../../../../../fixtures/behavior/projectile-viewer-alias-v1.json");

fn read_input_u32(contract: &serde_json::Value, key: &str) -> u32 {
    u32::try_from(contract["input"][key].as_u64().unwrap()).unwrap()
}

fn create_with_parent_and_owner(parent: u32, owner: u32, component_index: u32) -> EntityUpdate {
    let mut create = crate::world::Create::new(
        0x0400_0000_0000_0100,
        vec![crate::world::Component {
            index: component_index as u8,
            fields: vec![Some(crate::world::ComponentValue::Entity(owner))],
        }],
    );
    create.movement_parent = Some(parent);
    EntityUpdate {
        entity: 0xc008_0020,
        operation: Some(Operation::Create(Box::new(create))),
        ..EntityUpdate::default()
    }
}

#[test]
fn parent_and_owner_remap_share_same_alias_generation() {
    let contract: serde_json::Value = serde_json::from_str(CONTRACT).unwrap();
    let actor_primary = read_input_u32(&contract, "server_actor_primary");
    let actor_secondary = read_input_u32(&contract, "server_actor_secondary");
    let alias_primary = read_input_u32(&contract, "predicted_alias_primary");
    let alias_secondary = read_input_u32(&contract, "predicted_alias_secondary");
    let owner_component = read_input_u32(&contract, "component_owner_index");

    // Generation 1: actor is known but unconfirmed (pending -> 0).
    let mut refs = ProjectileReferences::default();
    assert!(refs.refresh(BTreeMap::from([(actor_primary, 0)])));
    let pending_snapshot = refs.clone();
    assert_eq!(pending_snapshot.resolve(actor_primary), Some(0));

    let mut pending_update =
        create_with_parent_and_owner(actor_primary, actor_primary, owner_component);
    pending_snapshot.remap_create_update(&mut pending_update);
    let Some(Operation::Create(pending_create)) = pending_update.operation else {
        panic!("expected OP_CREATE");
    };
    assert_eq!(pending_create.movement_parent, Some(actor_primary));
    assert_eq!(
        pending_create.components[0].fields,
        vec![Some(crate::world::ComponentValue::Entity(actor_primary))]
    );

    // Generation 2: confirmed alias remaps both movement_parent and component 72 together.
    assert!(refs.refresh(BTreeMap::from([
        (actor_primary, alias_primary),
        (actor_secondary, alias_secondary),
    ])));
    let active_snapshot = refs.clone();
    assert_eq!(
        pending_snapshot.resolve(actor_primary),
        Some(0),
        "older snapshot generation must stay immutable"
    );

    let mut active_update =
        create_with_parent_and_owner(actor_primary, actor_primary, owner_component);
    active_snapshot.remap_create_update(&mut active_update);
    let Some(Operation::Create(active_create)) = active_update.operation else {
        panic!("expected OP_CREATE");
    };
    assert_eq!(active_create.movement_parent, Some(alias_primary));
    assert_eq!(
        active_create.components[0].fields,
        vec![Some(crate::world::ComponentValue::Entity(alias_primary))]
    );

    // Distinct parent and owner actors still resolve cleanly from the same generation.
    let mut split_update =
        create_with_parent_and_owner(actor_primary, actor_secondary, owner_component);
    active_snapshot.remap_create_update(&mut split_update);
    let Some(Operation::Create(split_create)) = split_update.operation else {
        panic!("expected OP_CREATE");
    };
    assert_eq!(split_create.movement_parent, Some(alias_primary));
    assert_eq!(
        split_create.components[0].fields,
        vec![Some(crate::world::ComponentValue::Entity(alias_secondary))]
    );

    // Generation 3: retired actor resolves to 0 and never reuses the stale alias.
    assert!(refs.refresh(BTreeMap::new()));
    assert_eq!(refs.resolve(actor_primary), Some(0));
    assert_eq!(refs.resolve(actor_secondary), Some(0));

    let mut retired_update =
        create_with_parent_and_owner(actor_primary, actor_primary, owner_component);
    refs.remap_create_update(&mut retired_update);
    let Some(Operation::Create(retired_create)) = retired_update.operation else {
        panic!("expected OP_CREATE");
    };
    assert_eq!(retired_create.movement_parent, Some(actor_primary));
    assert_eq!(
        retired_create.components[0].fields,
        vec![Some(crate::world::ComponentValue::Entity(actor_primary))]
    );
}

#[test]
fn viewer_alias_ledger_rejects_raw_server_actor_after_retirement() {
    let contract: serde_json::Value = serde_json::from_str(CONTRACT).unwrap();
    let actor = read_input_u32(&contract, "server_actor_primary");
    let alias = read_input_u32(&contract, "predicted_alias_primary");

    let mut viewer = WorldDelivery::new(300);
    assert!(!viewer.projectile_scene_ready(alias));
    assert!(!viewer.projectile_scene_ready(actor));
    assert_eq!(viewer.resolve_projectile_reference(actor), None);

    assert!(viewer.refresh_projectile_references(BTreeMap::from([(actor, 0)])));
    assert_eq!(viewer.resolve_projectile_reference(actor), Some(0));

    assert!(viewer.refresh_projectile_references(BTreeMap::from([(actor, alias)])));
    assert_eq!(viewer.resolve_projectile_reference(actor), Some(alias));
    assert!(!viewer.projectile_scene_ready(actor));

    assert!(viewer.refresh_projectile_references(BTreeMap::new()));
    assert_eq!(viewer.resolve_projectile_reference(actor), Some(0));
}
