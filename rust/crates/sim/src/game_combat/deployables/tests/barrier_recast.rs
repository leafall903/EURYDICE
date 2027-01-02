use super::*;

const CONTRACT: &str =
    include_str!("../../../../../../../fixtures/behavior/barrier-recast-v1.json");
const BARRIER: u64 = 0x0400_0000_0000_7102;
const OTHER: u64 = 0x0400_0000_0000_7103;
const OWNER: u32 = 0xa000_0101;
const ALLY: u32 = 0xa000_0102;

fn receiver_room(input: &Json) -> RoomSimulation {
    let definition = format!("0x{BARRIER:016X}");
    let bundle = json!({
        "version": 1, "bodies": {}, "missing": [],
        "entities": {(definition): {
            "name": "Receiver", "graphs": [{"graph": 1, "m_75408640": 0}], "weapons": [],
            "components": ["STUHealthComponent", "STUTargetTagComponent"],
            "raycast_receiver": input["receiver"]
        }},
        "graphs": [{
            "index": 1, "items": 0, "states": [], "entries": [], "remote": [],
            "sync_vars": [], "containers": {}, "unknown_nodes": [], "nodes": [],
            "header": {
                "m_nodesBitCount": 1, "m_statesBitCount": 1,
                "m_remoteSyncNodesBitCount": 1, "m_syncVarsBitCount": 1
            },
            "fields": {"m_publicSchema": {"m_entries": input["pools"]}}
        }]
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_script_graphs(Arc::new(graphs), 1);
    room
}

fn deploy(room: &mut RoomSimulation, owner: u32, definition: u64, x: f64) -> Option<u32> {
    room.spawn_impact_deployable(
        owner,
        0,
        ImpactSpawn {
            definition,
            on_spawn_graph: None,
        },
        [x, 0.0, 0.0],
        0,
        10,
    );
    let created = room.take_created();
    assert!(created.len() <= 1);
    created.first().map(|event| event.entity)
}

fn hostile_ray(room: &RoomSimulation, x: f64) -> Option<u32> {
    room.probe_barrier_ray(Some(1), false, [x, 1.0, 0.0], [0.0, 0.0, 1.0], 10.0)
        .map(|hit| hit.0)
}

#[test]
fn recasting_at_capacity_only_retires_the_owners_previous_landed_receiver() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let mut room = receiver_room(&contract["input"]);
    let unrelated: Vec<_> = (1..MAX_DEPLOYABLES_PER_OWNER)
        .map(|_| deploy(&mut room, OWNER, OTHER, 40.0).unwrap())
        .collect();
    let ally = deploy(&mut room, ALLY, BARRIER, 28.0).unwrap();
    let old = deploy(&mut room, OWNER, BARRIER, 0.0).unwrap();
    assert_eq!(hostile_ray(&room, 0.0), Some(old));
    assert!(room.take_retired_enemies().is_empty());
    let new = deploy(&mut room, OWNER, BARRIER, 14.0).unwrap();
    assert_eq!(room.take_retired_enemies(), vec![old]);
    assert!(room.actors_index().retired_entity_ids.contains(&old));
    assert!(room.deployable(old).is_none());
    assert_eq!(hostile_ray(&room, 0.0), None);
    assert_eq!(hostile_ray(&room, 14.0), Some(new));
    assert_eq!(hostile_ray(&room, 28.0), Some(ally));
    let snapshot: Vec<_> = room
        .initial_deployable_creates()
        .map(|e| e.entity)
        .collect();
    assert!(!snapshot.contains(&old));
    assert!(snapshot.contains(&new) && snapshot.contains(&ally));
    assert!(unrelated.iter().all(|wire| snapshot.contains(wire)));
    assert_eq!(
        json!(snapshot.len() - unrelated.len()),
        contract["expected"]["barriers_after_recast"]
    );
}

#[test]
fn rejected_impact_keeps_full_owner_set_and_next_valid_impact_evicts_once() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let mut room = receiver_room(&contract["input"]);
    let ids: Vec<_> = (0..MAX_DEPLOYABLES_PER_OWNER)
        .map(|_| deploy(&mut room, OWNER, OTHER, 40.0).unwrap())
        .collect();
    assert_eq!(deploy(&mut room, OWNER, BARRIER, f64::NAN), None);
    assert_eq!(deploy(&mut room, OWNER, 0, 0.0), None);
    assert_eq!(
        json!(room.take_retired_enemies().len()),
        contract["expected"]["retirements_on_rejection"]
    );
    assert!(ids.iter().all(|&wire| room.deployable(wire).is_some()));
    assert!(room.actors_index().retired_entity_ids.is_empty());
    let new = deploy(&mut room, OWNER, BARRIER, 0.0).unwrap();
    assert_eq!(room.take_retired_enemies(), vec![ids[0]]);
    assert!(room.actors_index().retired_entity_ids.contains(&ids[0]));
    assert_eq!(hostile_ray(&room, 0.0), Some(new));
    assert_eq!(
        json!(room.initial_deployable_creates().count() == ids.len()),
        contract["expected"]["owner_count_unchanged_at_limit"]
    );
}

#[test]
fn duplicate_same_tick_barrier_trigger_spawns_one_and_recast_retires_prior() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let mut room = receiver_room(&contract["input"]);
    let spawn = ImpactSpawn {
        definition: BARRIER,
        on_spawn_graph: None,
    };
    room.spawn_impact_deployable(OWNER, 0, spawn, [2.0, 0.0, 0.0], 0, 10);
    room.spawn_impact_deployable(OWNER, 0, spawn, [2.02, 0.0, -0.02], 0, 10);
    let created = room.take_created();
    assert_eq!(created.len(), 1);
    assert!(room.take_retired_enemies().is_empty());
    let first = created[0].entity;

    // Recast on a later tick: cleanly retires prior instance and records retirement.
    room.spawn_impact_deployable(OWNER, 0, spawn, [2.0, 0.0, 0.0], 0, 15);
    let second_created = room.take_created();
    assert_eq!(second_created.len(), 1);
    let second = second_created[0].entity;
    assert_ne!(first, second);
    assert_eq!(room.take_retired_enemies(), vec![first]);
    assert!(room.deployable(first).is_none());
    assert!(room.actors_index().retired_entity_ids.contains(&first));
    assert!(room.deployable(second).is_some());
}

#[test]
fn duplicate_landing_controller_handoff_spawns_exactly_one_entity() {
    let proj_def = 0x0400_0000_0000_617a;
    let graphs = proximity::fixture_with_lifetime_override(proj_def, false);
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_script_graphs(graphs, 1);
    let token = crate::game_projectiles::ProjectileToken::server_only(7);
    let proj_wire = room
        .spawn_scripted_projectile_actor(
            OWNER,
            0,
            proj_def,
            [0.0, 1.0, 0.0],
            [0.0, -5.0, 0.0],
            0,
            10,
            token,
            None,
        )
        .expect("projectile controller created");
    let controller = room
        .landing_controller(proj_wire, token)
        .expect("controller eligible for handoff");
    room.retire_deployable(proj_wire);
    assert_eq!(room.take_retired_enemies(), vec![proj_wire]);

    let spawn = ImpactSpawn {
        definition: proj_def,
        on_spawn_graph: None,
    };
    room.spawn_impact_deployable_with_normal(
        OWNER,
        0,
        spawn,
        [0.0, 0.0, 0.0],
        0,
        Some([0.0, 1.0, 0.0]),
        12,
        Some(controller),
    );
    let second_controller = spawning::LandingController::from_parts(proj_wire, 10);
    room.spawn_impact_deployable_with_normal(
        OWNER,
        0,
        spawn,
        [4.0, 0.0, 0.0],
        0,
        Some([0.0, 1.0, 0.0]),
        12,
        Some(second_controller),
    );
    let created = room.take_created();
    assert_eq!(created.len(), 1);
    assert!(room.deployable(created[0].entity).is_some());
    assert!(room.take_retired_enemies().is_empty());
}

#[test]
fn single_slot_barrier_pet_dedups_same_tick_and_retires_prior_on_recast() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let definition = format!("0x{BARRIER:016X}");
    let bundle = json!({
        "version": 1, "bodies": {}, "missing": [],
        "entities": {(definition): {
            "name": "BarrierPet", "graphs": [], "weapons": [],
            "components": ["STUPetComponent", "STUHealthComponent", "STUTargetTagComponent"],
            "raycast_receiver": contract["input"]["receiver"]
        }},
        "graphs": []
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_script_graphs(Arc::new(graphs), 1);

    // Unattached barrier pet with < 250 HP: duplicate same-tick spawn is ignored.
    let p1 = 0xc008_0101;
    let p1_dup = 0xc008_0102;
    room.spawn_room_pet(
        OWNER,
        0,
        p1,
        BARRIER,
        None,
        [1.0, 0.0, 0.0],
        0,
        Some(100.0),
        None,
        20,
    );
    room.spawn_room_pet(
        OWNER,
        0,
        p1_dup,
        BARRIER,
        None,
        [1.0, 0.0, 0.0],
        0,
        Some(100.0),
        None,
        20,
    );
    assert_eq!(room.take_created().len(), 1);
    assert!(room.pet(p1).is_some());
    assert!(room.pet(p1_dup).is_none());

    // Recast on a later tick replaces prior instance and records it retired.
    let p2 = 0xc008_0103;
    room.spawn_room_pet(
        OWNER,
        0,
        p2,
        BARRIER,
        None,
        [1.0, 0.0, 0.0],
        0,
        Some(100.0),
        None,
        30,
    );
    assert_eq!(room.take_created().len(), 1);
    assert_eq!(room.take_retired_enemies(), vec![p1]);
    assert!(room.pet(p1).is_none());
    assert!(room.actors_index().retired_entity_ids.contains(&p1));
    assert!(room.pet(p2).is_some());

    // Attached barrier pet recast also retires prior instance on the same owner.
    let s1 = 0xc008_0201;
    let s2 = 0xc008_0202;
    room.spawn_room_pet(
        OWNER,
        0,
        s1,
        BARRIER,
        Some(OWNER),
        [0.0; 3],
        0,
        Some(100.0),
        None,
        40,
    );
    room.spawn_room_pet(
        OWNER,
        0,
        s2,
        BARRIER,
        Some(OWNER),
        [0.0; 3],
        0,
        Some(100.0),
        None,
        41,
    );
    assert_eq!(room.take_retired_enemies(), vec![s1]);
    assert!(room.pet(s1).is_none());
    assert!(room.actors_index().retired_entity_ids.contains(&s1));
    assert!(room.pet(s2).is_some());
}

#[test]
fn expired_deployable_removed_from_world_and_recorded_retired() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let mut room = receiver_room(&contract["input"]);
    let wire = deploy(&mut room, OWNER, OTHER, 5.0).expect("deployable spawned");
    assert!(room.deployable(wire).is_some());

    let expire_tick = 10 + SCRIPTLESS_DEPLOYABLE_TICKS + 1;
    room.advance_deployables(expire_tick);

    assert!(room.deployable(wire).is_none());
    assert!(room.actors_index().retired_entity_ids.contains(&wire));
    assert!(room.take_retired_enemies().contains(&wire));
}

#[test]
fn stop_temporary_control_retires_pet_marked_for_retirement() {
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    let pet_wire = 0xc008_0301;
    room.spawn_room_pet(
        OWNER,
        0,
        pet_wire,
        OTHER,
        None,
        [0.0; 3],
        0,
        Some(100.0),
        None,
        10,
    );
    assert!(room.pet(pet_wire).is_some());
    if let Some(mut pet) = room.pet_mut(pet_wire) {
        pet.retirement_requested = true;
    }
    room.stop_temporary_control(
        crate::game_replication::BodyId {
            entity: OWNER,
            generation: 1,
        },
        pet_wire,
    );
    assert!(room.pet(pet_wire).is_none());
    assert!(room.actors_index().retired_entity_ids.contains(&pet_wire));
    assert!(room.take_retired_enemies().contains(&pet_wire));
}
