use super::*;
use crate::game_combat::{next_pet_wire_id, tests::fixture_bots};

#[test]
fn preframe_pet_exit_settles_once_on_its_live_creator_only() {
    let contract: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/owner-pet-admission-v1.json"
    ))
    .unwrap();
    let input = &contract["input"];
    let key = input["definition"].as_str().unwrap();
    let definition = orpheus_core::parse_guid(key).unwrap();
    let bots = fixture_bots();
    let owner = bots[0].entity;
    let other = bots[1].entity;
    let mut room = RoomSimulation::new(bots).unwrap();
    let creator = SampledBody {
        wire: owner,
        entity: room.actors_index().by_wire[&owner],
    };
    let foreign = SampledBody {
        wire: other,
        entity: room.actors_index().by_wire[&other],
    };
    let pet = next_pet_wire_id();
    let mut outbox = RoomScriptRequests::default();
    assert!(!outbox.queue_owner_pet_retirement(None, owner, pet));
    assert!(outbox.queue_spawn_pet_for_owner(
        None,
        owner,
        pet,
        Some(other),
        definition,
        None,
        serde_json::from_value(input["point"].clone()).unwrap(),
        0,
        None,
        None,
        None
    ));
    assert!(!outbox.queue_owner_pet_retirement(None, other, pet));
    assert!(outbox.queue_owner_pet_retirement(None, owner, pet));
    let requests = outbox.take();
    assert_eq!(
        requests.len() as u64,
        contract["expected"]["paired_requests"].as_u64().unwrap()
    );
    let [spawn, exit]: [RoomScriptRequest; 2] = requests.try_into().ok().unwrap();
    let settle = |room: &mut RoomSimulation, request, source| {
        room.settle_script_request(request, source, 10, Duration::ZERO)
            .unwrap();
    };
    settle(&mut room, spawn, creator);
    assert_eq!(room.pet(pet).unwrap().owner, owner);
    let mut frame = request_frame(&[(other, true, true)]);
    frame.script_targets.get_mut(&other).unwrap().entity = foreign.entity;
    assert!(outbox.queue_owner_pet_retirement(Some(&frame), other, pet));
    settle(&mut room, outbox.take().pop().unwrap(), foreign);
    settle(
        &mut room,
        exit.clone(),
        SampledBody {
            wire: owner,
            entity: foreign.entity,
        },
    );
    assert!(room.pet(pet).is_some());
    assert!(room.take_retired_enemies().is_empty());
    settle(&mut room, exit.clone(), creator);
    settle(&mut room, exit, creator);
    assert!(room.pet(pet).is_none());
    let retired = room.take_retired_enemies();
    assert_eq!(
        retired.len() as u64,
        contract["expected"]["retirements"].as_u64().unwrap()
    );
    assert_eq!(retired, vec![pet]);
}
