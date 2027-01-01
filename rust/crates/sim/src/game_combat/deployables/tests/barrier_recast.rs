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
