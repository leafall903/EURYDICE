use super::*;
use crate::{
    game_combat::tests::fixture_bots,
    game_projectiles::ProjectileToken,
    room_script_world::{
        RoomScriptWorld,
        components::{ScriptRequestsOutboxComponent, ScriptTagsAndModsComponent},
    },
    script_graph::{GraphStore, RoomSpatialNeeds, asset_guid},
    script_init::{Component, MAX_INIT_WORK, Root, Site, WorldSpawnsAi},
    script_player::spawn_test_ecs,
    script_wire::{Value, Variables},
};
use serde_json::{Value as Json, json};

const CONTRACT: &str =
    include_str!("../../../../../../../fixtures/behavior/projectile-output-retirement-v1.json");

fn launch(room: &mut RoomSimulation, owner: u32, input: &Json) -> u32 {
    room.spawn_scripted_projectile_actor(
        owner,
        0,
        asset_guid(&input["definition"]).unwrap(),
        [0.0; 3],
        [0.0, 0.0, 1.0],
        0,
        1,
        ProjectileToken::server_only(1),
        None,
    )
    .unwrap()
}

fn recast(
    input: &Json,
    frame: Arc<RoomSpatialFrame>,
    owner: u32,
    wire: u32,
) -> Vec<RoomScriptRequest> {
    let graphs =
        Arc::new(GraphStore::from_json(&serde_json::to_vec(&input["bundle"]).unwrap()).unwrap());
    let (mut ecs, subject) = spawn_test_ecs(
        Arc::clone(&graphs),
        1,
        0,
        22,
        owner,
        0,
        [0.0; 3],
        None,
        Some(frame),
    );
    let site = Site {
        entity: owner,
        instance: 1,
        graph: 1,
        node: Some(1),
    };
    assert!(!RoomScriptWorld::new(&mut ecs, subject).request_corpse_retirement(site, wire, true));
    ecs.get_mut::<ScriptTagsAndModsComponent>(subject)
        .unwrap()
        .bound_projectiles
        .insert(wire);
    let mut root = Root::new(1, 1);
    let var = |key: &str| u32::try_from(input[key].as_u64().unwrap()).unwrap();
    root.variables.insert(var("output"), Value::Entity(wire));
    let component = Component::start(
        graphs,
        owner,
        Variables::new(),
        vec![root],
        2,
        &mut RoomScriptWorld::new(&mut ecs, subject),
        MAX_INIT_WORK,
    )
    .unwrap();
    let snapshot = component.snapshot().unwrap();
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(
        snapshot.instances[&1].variables.get(&var("continued")),
        Some(&Value::Bool(true))
    );
    ecs.get_mut::<ScriptRequestsOutboxComponent>(subject)
        .unwrap()
        .script_requests
        .take()
}

#[test]
fn recast_retires_the_bound_controller_once_and_accepts_a_completed_flight() {
    let fixture: Json = serde_json::from_str(CONTRACT).unwrap();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let bots = fixture_bots();
    let owner = bots[0].entity;
    let other = bots[1].entity;
    let mut room = RoomSimulation::new(bots).unwrap();
    room.enable_spatial_queries(false, Arc::new(fixture_ground()), RoomSpatialNeeds::Queries);
    let wire = launch(&mut room, owner, input);
    room.prepare_spatial_frame(2).unwrap();
    let requests = recast(input, room.spatial_frame().unwrap(), owner, wire);
    assert_eq!(json!(requests.len()), expected["live_requests"]);
    assert!(room.deployable(wire).is_some());
    room.settle_test_script_requests(other, requests.clone(), 2)
        .unwrap();
    assert!(room.deployable(wire).is_some());
    room.settle_test_script_requests(owner, requests.clone(), 2)
        .unwrap();
    room.settle_test_script_requests(owner, requests, 2)
        .unwrap();
    assert!(room.deployable(wire).is_none());
    let retired = room.take_retired_enemies();
    assert_eq!(json!(retired.len()), expected["retirements"]);
    assert_eq!(retired, vec![wire]);
    room.prepare_spatial_frame(3).unwrap();
    let repeated = recast(input, room.spatial_frame().unwrap(), owner, wire);
    assert_eq!(json!(repeated.len()), expected["retired_requests"]);
    assert!(room.take_retired_enemies().is_empty());
}

#[test]
fn bound_retirement_rechecks_transfer_generation_and_outbox_capacity() {
    let fixture: Json = serde_json::from_str(CONTRACT).unwrap();
    let input = &fixture["input"];
    let bots = fixture_bots();
    let owner = bots[0].entity;
    let other = bots[1].entity;
    let mut room = RoomSimulation::new(bots).unwrap();
    room.enable_spatial_queries(false, Arc::new(fixture_ground()), RoomSpatialNeeds::Queries);
    let wire = launch(&mut room, owner, input);
    let another = launch(&mut room, owner, input);
    room.prepare_spatial_frame(2).unwrap();
    let frame = room.spatial_frame().unwrap();
    let mut outbox = RoomScriptRequests::default();
    assert!(!outbox.queue_bound_retirement(None, owner, wire));
    assert!(!outbox.queue_bound_retirement(Some(&frame), other, wire));
    assert!(!outbox.queue_bound_retirement(Some(&frame), owner, other));
    for _ in 0..MAX_BODY_SCRIPT_REQUESTS {
        assert!(outbox.queue_bound_retirement(Some(&frame), owner, wire));
    }
    assert!(!outbox.queue_bound_retirement(Some(&frame), owner, wire));
    let request = outbox.take().pop().unwrap();
    room.deployable_mut(wire).unwrap().owner = other;
    room.settle_test_script_requests(owner, vec![request.clone()], 2)
        .unwrap();
    assert_eq!(room.deployable(wire).unwrap().owner, other);
    room.deployable_mut(wire).unwrap().owner = owner;
    let mut stale = request.clone();
    let ScriptEffect::RetireProjectile(target) = &mut stale.effect else {
        panic!("missing projectile retirement");
    };
    target.entity = room.deployable(another).unwrap().ecs_entity;
    room.settle_test_script_requests(owner, vec![stale], 2)
        .unwrap();
    assert!(room.deployable(wire).is_some());
    room.deployable_mut(wire).unwrap().native_projectile_token = None;
    room.settle_test_script_requests(owner, vec![request], 2)
        .unwrap();
    assert!(room.deployable(wire).is_some());
    assert!(room.deployable(another).is_some());
    assert!(room.take_retired_enemies().is_empty());
}
