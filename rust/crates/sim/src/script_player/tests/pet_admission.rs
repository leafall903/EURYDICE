use super::*;
use crate::{
    room_script_world::{
        RoomScriptWorld,
        components::{ScriptRequestsOutboxComponent, ScriptTagsAndModsComponent},
    },
    script_init::PetSpawn,
};

#[test]
fn owner_observes_only_accepted_pet_handles_and_preserves_a_rejected_exit() {
    let contract: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/owner-pet-admission-v1.json"
    ))
    .unwrap();
    let input = &contract["input"];
    let expected = &contract["expected"];
    let key = input["definition"].as_str().unwrap();
    let definition = orpheus_core::parse_guid(key).unwrap();
    let capacity = expected["capacity"].as_u64().unwrap() as usize;
    let bundle = serde_json::json!({
        "version":1, "bodies":{}, "graphs":[], "missing":[],
        "entities":{(key):{"name":"Synthetic","weapons":[],"graphs":[],"components":["STUPetComponent"]}}
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    let site = Site {
        entity: 21,
        instance: 1,
        graph: 0,
        node: None,
    };
    let (mut ecs, subject) = spawn_test_ecs(
        Arc::new(graphs),
        0,
        0,
        22,
        site.entity,
        0,
        [0.0; 3],
        None,
        None,
    );
    let spawn = PetSpawn {
        definition,
        pet_owner: None,
        attach: None,
        position: Some(serde_json::from_value(input["point"].clone()).unwrap()),
        direction: None,
        up: None,
        bone: None,
        bone_attached: false,
        possessable: false,
    };
    let boarding = {
        let mut world = RoomScriptWorld::new(&mut ecs, subject);
        assert_eq!(
            world.spawn_pet(
                site,
                PetSpawn {
                    definition: input["invalid_definition"].as_u64().unwrap(),
                    ..spawn
                }
            ),
            None
        );
        assert_eq!(
            world.spawn_pet(
                site,
                PetSpawn {
                    position: Some([f64::NAN; 3]),
                    ..spawn
                }
            ),
            None
        );
        world
            .spawn_pet(
                site,
                PetSpawn {
                    possessable: true,
                    ..spawn
                },
            )
            .unwrap()
    };
    let tags = ecs.get::<ScriptTagsAndModsComponent>(subject).unwrap();
    assert!(tags.pet_positions.is_empty());
    assert_eq!(tags.spawned_possessables.get(&boarding), Some(&definition));
    assert!(RoomScriptWorld::new(&mut ecs, subject).despawn_pet(site, boarding));
    let out = ecs
        .get_mut::<ScriptRequestsOutboxComponent>(subject)
        .unwrap()
        .into_inner();
    assert_eq!(
        out.script_requests.take().len() as u64,
        expected["startup_requests"].as_u64().unwrap()
    );
    {
        let mut world = RoomScriptWorld::new(&mut ecs, subject);
        let temporary = world.spawn_pet(site, spawn).unwrap();
        assert!(world.despawn_pet(site, temporary));
        assert!(world.despawn_pet(site, temporary));
    }
    let out = ecs
        .get_mut::<ScriptRequestsOutboxComponent>(subject)
        .unwrap()
        .into_inner();
    assert_eq!(
        out.script_requests.take().len() as u64,
        expected["paired_requests"].as_u64().unwrap()
    );
    assert!(
        ecs.get::<ScriptTagsAndModsComponent>(subject)
            .unwrap()
            .pet_positions
            .is_empty()
    );
    let first = {
        let mut world = RoomScriptWorld::new(&mut ecs, subject);
        let first = world.spawn_pet(site, spawn).unwrap();
        for _ in 1..capacity {
            assert!(world.spawn_pet(site, spawn).is_some());
        }
        assert_eq!(world.spawn_pet(site, spawn), None);
        assert!(!world.despawn_pet(site, first));
        first
    };
    let tags = ecs.get::<ScriptTagsAndModsComponent>(subject).unwrap();
    assert_eq!(tags.pet_positions.len(), capacity);
    assert_eq!(tags.pet_positions[&first].0, spawn.position.unwrap());
    assert!(tags.spawned_possessables.is_empty());
    assert!(!tags.bound_projectiles.contains(&first));
    assert_eq!(
        ecs.get_mut::<ScriptRequestsOutboxComponent>(subject)
            .unwrap()
            .script_requests
            .take()
            .len(),
        capacity
    );
}
