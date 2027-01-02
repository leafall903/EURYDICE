use super::{Control, RoomSimulation, StatusScriptOp};
use crate::{
    game_combat::{deployables::next_pet_wire_id, tests::fixture_ground},
    room_script_world::{
        RoomScriptWorld,
        components::{ScriptEnvResource, ScriptOwnerInputComponent, ScriptSubjectComponent},
    },
    script_graph::{GraphStore, RoomSpatialNeeds},
    script_init::{Site, TargetTagEffect, WorldEntities, WorldSpatial},
};
use serde_json::{Value, json};
use std::sync::Arc;

fn graph(index: u32, action: &str, tag: &Value, reject_after_write: bool) -> Value {
    let mut nodes = vec![
        json!({
            "pos":0, "uid":0, "rid":0, "remote":-1, "state":null,
            "client_only":false, "server_only":false,
            "class":"STUStatescriptEntryGameMessage",
            "fields":{"m_gameMessage":{"m_gameMessage":"0x024000000000000F"},
                "m_outPlug":{"$":"Plug","links":[[1,"m_inPlug"]],"m_FF3DAF1E":[]}}
        }),
        json!({
            "pos":1, "uid":1, "rid":1, "remote":-1, "state":null,
            "client_only":false, "server_only":false, "class":action,
            "fields":{"m_ADEB6E05":true, "m_31714AFC":{"$":"STU_B5A0CAF0"},
                "m_targetTags":{"$":"STU_357DABBB", "m_7D7C86A1":tag},
                "m_outPlug":{"$":"Plug","links":[],"m_FF3DAF1E":[]}}
        }),
    ];
    if reject_after_write {
        let mut bad = nodes[1].clone();
        for key in ["pos", "uid", "rid"] {
            bad[key] = json!(2);
        }
        bad["fields"]["m_targetTags"]["m_7D7C86A1"] = Value::Null;
        nodes[1]["fields"]["m_outPlug"]["links"] = json!([[2, "m_inPlug"]]);
        nodes.push(bad);
    }
    json!({
        "index":index, "items":nodes.len(), "nodes":nodes, "states":[], "entries":[0],
        "remote":[], "sync_vars":[], "containers":{}, "unknown_nodes":[], "fields":{},
        "header":{"m_nodesBitCount":3,"m_statesBitCount":1,
                  "m_remoteSyncNodesBitCount":1,"m_syncVarsBitCount":1}
    })
}

#[test]
fn summoned_body_tags_follow_status_commit_and_entity_lifetime() {
    let case: Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/pet-lifetime-tags-v1.json"
    ))
    .unwrap();
    assert_eq!(case["case_id"], "pet-lifetime-tags.synthetic.v1");
    assert_eq!(case["target_build"], 104319);
    let definition = case["definition"].as_str().unwrap();
    let authored = orpheus_core::parse_guid(case["authored"].as_str().unwrap()).unwrap();
    let granted = orpheus_core::parse_guid(case["granted"].as_str().unwrap()).unwrap();
    let excluded = orpheus_core::parse_guid(case["excluded"].as_str().unwrap()).unwrap();
    let tag = &case["granted"];
    let schema = json!({
        "version":1, "missing":[], "bodies":{},
        "graphs":[graph(79, "STU_3E5D9838", tag, false),
                  graph(80, "STU_3E5D9838", tag, false),
                  graph(81, "STU_85438EDF", tag, false),
                  graph(82, "STU_3E5D9838", tag, true),
                  graph(83, "STU_85438EDF", tag, true)],
        "entities":{(definition):{
            "name":"Test summon", "weapons":[], "target_tags":[case["authored"]],
            "graphs":[{"graph":79,"m_75408640":0}]
        }}
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&schema).unwrap()).unwrap();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_script_graphs(Arc::new(graphs), 1);
    room.enable_spatial_queries(
        false,
        Arc::new(fixture_ground()),
        RoomSpatialNeeds::EntityTags,
    );
    let owner = 0xa000_0101;
    let wire = next_pet_wire_id();
    let spawn = |room: &mut RoomSimulation| {
        room.spawn_room_pet(
            owner,
            0,
            wire,
            orpheus_core::parse_guid(definition).unwrap(),
            None,
            [1.0, 0.0, 0.0],
            0,
            None,
            None,
            1,
        );
        room.actors_index().pet_entities[&wire]
    };
    let original = spawn(&mut room);
    let observer = room
        .world
        .spawn((
            ScriptSubjectComponent {
                entity: owner,
                ..Default::default()
            },
            ScriptOwnerInputComponent::default(),
        ))
        .id();
    let site = Site {
        entity: wire,
        instance: 1,
        graph: 79,
        node: Some(1),
    };
    {
        let mut host = RoomScriptWorld::new(&mut room.world, original);
        assert_eq!(host.has_target_tag(site, wire, authored), Some(true));
        assert_eq!(host.has_target_tag(site, wire, granted), Some(false));
        assert_eq!(host.add_target_tag(site, owner, granted), Some(false));
        assert_eq!(
            host.add_target_tag(
                Site {
                    entity: owner,
                    ..site
                },
                wire,
                granted
            ),
            None
        );
    }
    let sample = |room: &mut RoomSimulation, expected: bool| {
        let frame = room.capture_spatial_frame(2).unwrap().unwrap();
        assert!(frame.candidates().is_empty());
        room.world.resource_mut::<ScriptEnvResource>().spatial_frame = Some(Arc::clone(&frame));
        let host = RoomScriptWorld::new(&mut room.world, observer);
        let query = Site {
            entity: owner,
            ..site
        };
        assert_eq!(host.has_target_tag(query, wire, granted), Some(expected));
        assert_eq!(
            host.targets_with_tag(query, granted, excluded).unwrap(),
            if expected { vec![wire] } else { Vec::new() }
        );
        assert!(
            host.targets_with_tag(query, granted, authored)
                .unwrap()
                .is_empty()
        );
        frame
    };
    let before = sample(&mut room, false);
    for row in case["operations"].as_array().unwrap() {
        let graph = u32::try_from(row["graph"].as_u64().unwrap()).unwrap();
        let result = room
            .try_status_script(
                wire,
                StatusScriptOp::Attach {
                    graph,
                    source: owner,
                    parameters: None,
                },
            )
            .expect("live pet VM");
        if row["commit"] == true {
            let instance = result.unwrap().unwrap();
            room.try_status_script(wire, StatusScriptOp::Detach { graph, instance })
                .unwrap()
                .unwrap();
        } else {
            let error = result.unwrap_err();
            assert!(error.contains("target tag action"), "{error}");
            assert!(error.contains("Some(2)"), "{error}");
        }
        let host = RoomScriptWorld::new(&mut room.world, original);
        assert_eq!(host.has_target_tag(site, wire, authored), Some(true));
        assert_eq!(
            host.has_target_tag(site, wire, granted),
            row["present"].as_bool()
        );
        sample(&mut room, row["present"].as_bool().unwrap());
    }
    assert_eq!(
        before.entity_facts().unwrap()[&wire].tags.presence(granted),
        Some(false)
    );
    let suppression = TargetTagEffect {
        entity: wire,
        tag: granted,
        present: false,
    };
    for active in [true, false] {
        let mut host = RoomScriptWorld::new(&mut room.world, original);
        assert!(host.set_target_tag_effect(site, suppression, active));
        sample(&mut room, !active);
    }

    let control = &case["control"];
    let graph = control["graph"].as_u64().unwrap() as u32;
    let attach = |room: &mut RoomSimulation, duration: &str| {
        let ticks = control[duration].as_u64().unwrap() as u32;
        room.attach_control_script(wire, Some(graph), owner, Control::Stun, 3, ticks);
        let status = room.status_script_component(wire, graph).unwrap();
        assert_eq!(status.until, 3 + ticks);
        status
    };
    let initial = attach(&mut room, "duration");
    let extended = attach(&mut room, "extended_duration");
    assert_eq!(initial.instance, extended.instance);
    assert_eq!(initial.body, original);
    room.retire_owner_pets_and_deployables(owner);
    assert!(!room.has_active_status_script(wire, graph));
    let absent = room.capture_spatial_frame(4).unwrap().unwrap();
    assert!(!absent.entity_facts().unwrap().contains_key(&wire));
    let next = spawn(&mut room);
    assert_ne!(original, next);
    let mut stale = RoomScriptWorld::new(&mut room.world, original);
    assert_eq!(stale.add_target_tag(site, wire, granted), None);
    let host = RoomScriptWorld::new(&mut room.world, next);
    assert_eq!(host.has_target_tag(site, wire, granted), Some(false));
    assert_eq!(host.has_target_tag(site, wire, authored), Some(true));
    sample(&mut room, false);
    assert_eq!(attach(&mut room, "duration").body, next);
    room.retire_body_status_scripts(original);
    assert_eq!(
        room.status_script_component(wire, graph).unwrap().body,
        next
    );
    sample(&mut room, true);
}

#[test]
fn rejected_pet_startup_restores_new_and_preexisting_host_components() {
    use crate::{
        room_script_world::components::{
            ScriptPoseComponent, ScriptRequestsOutboxComponent, ScriptTagsAndModsComponent,
            ScriptVitalsComponent,
        },
        vitals::Vitals,
    };

    let case: Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/pet-lifetime-tags-v1.json"
    ))
    .unwrap();
    let retry = &case["startup_retry"];
    let definition = case["definition"].as_str().unwrap();
    let body = orpheus_core::parse_guid(definition).unwrap();
    let granted = orpheus_core::parse_guid(case["granted"].as_str().unwrap()).unwrap();
    let existing = orpheus_core::parse_guid(case["authored"].as_str().unwrap()).unwrap();
    let live_health = retry["live_health"].as_f64().unwrap();
    let graphs = |reject: bool| {
        let mut root = graph(79, "STU_3E5D9838", &case["granted"], false);
        root["nodes"][0]["class"] = json!("STUStatescriptEntry");
        root["nodes"][0]["fields"] = json!({
            "m_2BBEEAB8":0, "m_outPlug":{"$":"STUStatescriptOutputPlug","links":[[1,"m_inPlug"]]}
        });
        if reject {
            // Routing fails after the registered actor has changed its own tag.
            root["nodes"][0]["fields"]["m_outPlug"]["links"] =
                json!([[1, "m_inPlug"], [2, "m_beginPlug"]]);
            root["containers"]["2"] = json!({
                "class":"STUStatescriptSubGraph","links":[[2,"m_beginPlug"]]
            });
        }
        let bundle = json!({
            "version":1, "missing":[], "bodies":{}, "graphs":[root],
            "entities":{(definition):{
                "name":"Test summon", "weapons":[], "target_tags":[case["authored"]],
                "graphs":[{"graph":79,"m_75408640":0}]
            }}
        });
        Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap())
    };
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_script_graphs(graphs(true), 1);
    let owner = 0xa000_0101;
    let wire = next_pet_wire_id();
    room.spawn_room_pet(
        owner,
        0,
        wire,
        body,
        None,
        [1.0, 0.0, 0.0],
        0,
        retry["spawn_health"].as_f64(),
        None,
        1,
    );
    let entity = room.actors_index().pet_entities[&wire];
    assert!(room.world.get::<ScriptSubjectComponent>(entity).is_none());
    assert!(room.world.get::<ScriptPoseComponent>(entity).is_none());
    assert!(room.world.get::<ScriptVitalsComponent>(entity).is_none());
    assert!(
        room.world
            .get::<ScriptTagsAndModsComponent>(entity)
            .is_none()
    );
    assert!(
        room.world
            .get::<ScriptRequestsOutboxComponent>(entity)
            .is_none()
    );

    room.world.entity_mut(entity).insert((
        ScriptSubjectComponent {
            entity: wire,
            owner,
            body_definition: body,
            ..Default::default()
        },
        ScriptVitalsComponent {
            vitals: Vitals::new(live_health, 0.0, 0.0),
            death_source: None,
        },
        ScriptRequestsOutboxComponent {
            projectile_combat_owner: Some(owner),
            ..Default::default()
        },
        ScriptTagsAndModsComponent {
            base_target_tags: Some([existing].into()),
            ..Default::default()
        },
    ));
    for _ in 0..retry["failed_attempts"].as_u64().unwrap() {
        assert!(room.start_pet_vm_on_demand(wire).is_none());
        assert_eq!(
            room.world
                .get::<ScriptVitalsComponent>(entity)
                .unwrap()
                .vitals
                .total(),
            live_health
        );
        assert_eq!(
            room.world
                .get::<ScriptTagsAndModsComponent>(entity)
                .unwrap()
                .base_target_tags,
            Some([existing].into())
        );
        assert_eq!(
            room.world
                .get::<ScriptRequestsOutboxComponent>(entity)
                .unwrap()
                .projectile_combat_owner,
            Some(owner)
        );
    }
    assert!(
        room.services()
            .runtime_diagnostics
            .iter()
            .any(|message| message.contains("on-demand startup") && message.contains("depth"))
    );
    room.set_script_graphs(graphs(false), 1);
    assert!(room.start_pet_vm_on_demand(wire).is_some());
    assert_eq!(
        room.world
            .get::<ScriptTagsAndModsComponent>(entity)
            .unwrap()
            .base_target_tags,
        Some([existing, granted].into())
    );
}

#[test]
fn rejected_play_cannot_install_a_pet_vm_or_commit_delete_self() {
    use crate::{
        room_script_world::components::ScriptTagsAndModsComponent,
        script_init::{PlayScript, WorldSpawnsAi},
    };

    let case: Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/pet-lifetime-tags-v1.json"
    ))
    .unwrap();
    let input = &case["first_play"];
    let id = |key: &str| u32::try_from(input[key].as_u64().unwrap()).unwrap();
    let definition = case["definition"].as_str().unwrap();
    let granted = orpheus_core::parse_guid(case["granted"].as_str().unwrap()).unwrap();
    let played = |index, retire, reject| {
        let mut root = graph(index, "STU_3E5D9838", &case["granted"], reject);
        root["nodes"][0]["class"] = json!("STUStatescriptEntry");
        root["nodes"][0]["fields"] = json!({
            "m_2BBEEAB8":0, "m_outPlug":{"$":"Plug","links":[[1,"m_inPlug"]]}
        });
        if retire {
            let links = if reject {
                json!([[2, "m_inPlug"]])
            } else {
                json!([])
            };
            let pos = root["nodes"].as_array().unwrap().len();
            root["nodes"][1]["fields"]["m_outPlug"]["links"] = json!([[pos, "m_inPlug"]]);
            root["nodes"].as_array_mut().unwrap().push(json!({
                "pos":pos,"uid":pos,"rid":pos,"remote":-1,"state":null,
                "client_only":false,"server_only":false,"class":"STU_523EE38D",
                "fields":{"m_ADEB6E05":1, "m_entity":{"$":"STU_B5A0CAF0"},
                    "m_outPlug":{"$":"Plug","links":links}}
            }));
            root["items"] = json!(pos + 1);
        }
        root
    };
    let bundle = json!({
        "version":1,"bodies":{},"missing":[],
        "entities":{(definition):{"name":"Test summon","weapons":[],"graphs":[],
            "target_tags":[case["authored"]]}},
        "graphs":[played(id("reject_graph"),true,true),played(id("accept_graph"),false,false),
                  played(id("retire_graph"),true,false)]
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_script_graphs(Arc::new(graphs), 1);
    let owner = 0xa000_0101;
    let wire = next_pet_wire_id();
    room.spawn_room_pet(
        owner,
        0,
        wire,
        orpheus_core::parse_guid(definition).unwrap(),
        None,
        [1.0, 0.0, 0.0],
        0,
        None,
        None,
        1,
    );
    let subject = room.actors_index().pet_entities[&wire];
    let caller = Site {
        entity: owner,
        instance: 1,
        graph: 1,
        node: None,
    };
    let play = |room: &mut RoomSimulation, key| {
        let request = PlayScript {
            graph: id(key),
            source: owner,
            policy: 0,
            auto_retire: false,
            parameters: Vec::new(),
            overrides: Vec::new(),
        };
        room.try_status_script(
            wire,
            StatusScriptOp::Play {
                caller,
                request: &request,
            },
        )
        .unwrap()
    };
    for admitted in [false, true] {
        let err = play(&mut room, "reject_graph").unwrap_err();
        assert!(
            err.contains("target tag action") && err.contains("Some(2)"),
            "{err}"
        );
        let pet = room.pet(wire).unwrap();
        assert_eq!(input["unexpected_exit"], pet.retirement_requested);
        assert_eq!(pet.component.is_some(), admitted);
        if !admitted {
            assert!(room.world.get::<ScriptSubjectComponent>(subject).is_none());
            assert!(
                room.world
                    .get::<ScriptTagsAndModsComponent>(subject)
                    .is_none()
            );
            play(&mut room, "accept_graph").unwrap();
        }
        let mut host = RoomScriptWorld::new(&mut room.world, subject);
        let site = Site {
            entity: wire,
            ..caller
        };
        assert_eq!(host.has_target_tag(site, wire, granted), Some(true));
        assert!(!host.request_corpse_retirement(caller, wire, false));
        assert!(!host.request_corpse_retirement(site, owner, false));
        room.retire_requested_deployables();
        assert_eq!(room.actors_index().pet_entities[&wire], subject);
    }
    play(&mut room, "retire_graph").unwrap();
    assert!(room.pet(wire).unwrap().retirement_requested);
    room.retire_requested_deployables();
    assert!(room.pet(wire).is_none());
}

#[test]
fn pet_without_authored_target_tags_can_add_and_remove_lifetime_tags() {
    use crate::room_script_world::components::ScriptTagsAndModsComponent;

    let case: Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/pet-lifetime-tags-v1.json"
    ))
    .unwrap();
    let definition = case["definition"].as_str().unwrap();
    let def_guid = orpheus_core::parse_guid(definition).unwrap();
    let granted = orpheus_core::parse_guid(case["granted"].as_str().unwrap()).unwrap();
    let excluded = orpheus_core::parse_guid(case["excluded"].as_str().unwrap()).unwrap();
    let tag = &case["granted"];
    let schema = json!({
        "version": 1, "missing": [], "bodies": {},
        "graphs": [
            graph(79, "STU_3E5D9838", tag, false),
            graph(80, "STU_3E5D9838", tag, false),
            graph(81, "STU_85438EDF", tag, false),
        ],
        "entities": { (definition): {
            "name": "Test summon without tags", "weapons": [],
            "graphs": [{ "graph": 79, "m_75408640": 0 }]
        }}
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&schema).unwrap()).unwrap();
    assert!(graphs.entity_body(def_guid).unwrap().target_tags.is_none());

    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_script_graphs(Arc::new(graphs), 1);
    room.enable_spatial_queries(
        false,
        Arc::new(fixture_ground()),
        RoomSpatialNeeds::EntityTags,
    );
    let owner = 0xa000_0101;
    let wire = next_pet_wire_id();
    room.spawn_room_pet(
        owner,
        0,
        wire,
        def_guid,
        None,
        [1.0, 0.0, 0.0],
        0,
        None,
        None,
        1,
    );
    let pet_entity = room.actors_index().pet_entities[&wire];
    let observer = room
        .world
        .spawn((
            ScriptSubjectComponent {
                entity: owner,
                ..Default::default()
            },
            ScriptOwnerInputComponent::default(),
        ))
        .id();
    let site = Site {
        entity: wire,
        instance: 1,
        graph: 79,
        node: Some(1),
    };
    let sample = |room: &mut RoomSimulation, expected: bool| {
        let frame = room.capture_spatial_frame(2).unwrap().unwrap();
        room.world.resource_mut::<ScriptEnvResource>().spatial_frame = Some(Arc::clone(&frame));
        let host = RoomScriptWorld::new(&mut room.world, observer);
        let query = Site {
            entity: owner,
            ..site
        };
        assert_eq!(host.has_target_tag(query, wire, granted), Some(expected));
        assert_eq!(
            host.targets_with_tag(query, granted, excluded).unwrap(),
            if expected { vec![wire] } else { Vec::new() }
        );
    };

    // Add tag via STU_3E5D9838 on a body with target_tags: None.
    let add_instance = room
        .try_status_script(
            wire,
            StatusScriptOp::Attach {
                graph: 80,
                source: owner,
                parameters: None,
            },
        )
        .expect("live pet VM")
        .unwrap()
        .unwrap();
    room.try_status_script(
        wire,
        StatusScriptOp::Detach {
            graph: 80,
            instance: add_instance,
        },
    )
    .unwrap()
    .unwrap();
    {
        let mut host = RoomScriptWorld::new(&mut room.world, pet_entity);
        assert_eq!(host.has_target_tag(site, wire, granted), Some(true));
        // Cross-entity and foreign-site guards remain intact.
        assert_eq!(host.add_target_tag(site, owner, granted), Some(false));
        assert_eq!(
            host.add_target_tag(
                Site {
                    entity: owner,
                    ..site
                },
                wire,
                granted,
            ),
            None
        );
        // Non-target-tag asset type remains rejected.
        assert_eq!(host.add_target_tag(site, wire, def_guid), Some(false));
    }
    sample(&mut room, true);

    // Remove tag via STU_85438EDF.
    let remove_instance = room
        .try_status_script(
            wire,
            StatusScriptOp::Attach {
                graph: 81,
                source: owner,
                parameters: None,
            },
        )
        .expect("live pet VM")
        .unwrap()
        .unwrap();
    room.try_status_script(
        wire,
        StatusScriptOp::Detach {
            graph: 81,
            instance: remove_instance,
        },
    )
    .unwrap()
    .unwrap();
    {
        let host = RoomScriptWorld::new(&mut room.world, pet_entity);
        assert_eq!(host.has_target_tag(site, wire, granted), Some(false));
    }
    assert_eq!(
        room.world
            .get::<ScriptTagsAndModsComponent>(pet_entity)
            .unwrap()
            .base_target_tags,
        Some(Default::default())
    );
    sample(&mut room, false);
}

#[test]
fn pet_rejecting_script_tags_cannot_mutate_lifetime_tags() {
    use crate::{
        room_script_world::components::ScriptTagsAndModsComponent, script_init::WorldSpawnsAi,
    };

    let case: Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/pet-lifetime-tags-v1.json"
    ))
    .unwrap();
    let definition = case["definition"].as_str().unwrap();
    let def_guid = orpheus_core::parse_guid(definition).unwrap();
    let granted = orpheus_core::parse_guid(case["granted"].as_str().unwrap()).unwrap();
    let schema = json!({
        "version": 1, "missing": [], "bodies": {},
        "graphs": [graph(79, "STU_3E5D9838", &case["granted"], false)],
        "entities": { (definition): {
            "name": "Test summon without tags", "weapons": [],
            "graphs": [{ "graph": 79, "m_75408640": 0 }]
        }}
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&schema).unwrap()).unwrap();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_script_graphs(Arc::new(graphs), 1);
    let owner = 0xa000_0101;
    let wire = next_pet_wire_id();
    room.spawn_room_pet(
        owner,
        0,
        wire,
        def_guid,
        None,
        [1.0, 0.0, 0.0],
        0,
        None,
        None,
        1,
    );
    let pet_entity = room.actors_index().pet_entities[&wire];
    room.world.entity_mut(pet_entity).insert((
        ScriptSubjectComponent {
            entity: wire,
            owner,
            body_definition: def_guid,
            ..Default::default()
        },
        ScriptTagsAndModsComponent::default(),
    ));
    let site = Site {
        entity: wire,
        instance: 1,
        graph: 79,
        node: Some(1),
    };
    {
        let mut host = RoomScriptWorld::new(&mut room.world, pet_entity);
        assert!(host.request_corpse_retirement(site, wire, false));
    }
    assert!(!room.pet(wire).unwrap().accepts_script_tags());
    {
        let mut host = RoomScriptWorld::new(&mut room.world, pet_entity);
        assert_eq!(host.add_target_tag(site, wire, granted), Some(false));
        assert_eq!(host.remove_target_tag(site, wire, granted), Some(false));
    }
    assert!(
        room.world
            .get::<ScriptTagsAndModsComponent>(pet_entity)
            .unwrap()
            .base_target_tags
            .is_none()
    );
}
