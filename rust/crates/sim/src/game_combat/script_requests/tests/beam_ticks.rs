use super::*;
use crate::{
    room_script_world::{
        RoomScriptWorld,
        components::{ScriptNpcPairComponent, ScriptPoseComponent, ScriptRequestsOutboxComponent},
    },
    script_graph::GraphStore,
    script_init::{BeamContact, Component, Issue, MAX_INIT_WORK, Root, Site, WorldCombat},
    script_player::spawn_test_ecs,
    script_wire::{Value, Variables},
};
use serde_json::{Value as Json, json};

fn contract() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/owner-continuous-beam-v1.json"
    ))
    .unwrap()
}

fn beam_graph(input: &Json) -> Arc<GraphStore> {
    let variable = |id: u32| json!({"$":"STUConfigVarDynamic","m_60DB8F99":0,"m_identifier":id});
    let effect = json!({
        "$":"STUStatescriptModifyHealth","m_93CDFD2F":1,
        "m_loadout":{"$":"STUConfigVarLoadout","m_loadout": input["loadout"]},
        "m_amount":variable(411),
        "m_instigator":{"$":"STU_B5A0CAF0","m_EE729DCB":0},
        "m_148F3152":[
            {"$":"STUStatescriptModifyHealthTag","m_EE3055BD":{"$":"STUConfigVarIdentifier","m_identifier":input["tags"][0]}},
            {"$":"STUStatescriptModifyHealthTag","m_EE3055BD":variable(412)}
        ]
    });
    let damage = json!({
        "pos":1,"uid":1,"rid":1,"remote":-1,"state":0,
        "client_only":false,"server_only":true,"class":"STUStatescriptStateModifyHealth",
        "fields":{
            "m_2BBEEAB8":1,"m_7B2B3F5C":1,"m_FA3ECC43":variable(410),
            "m_95F1FB0B":{"$":"STUConfigVarInt","m_value":input["period_seconds"]},
            "m_modifyHealth":effect
        }
    });
    let entry = json!({
        "pos":0,"uid":0,"rid":0,"remote":-1,"state":null,
        "client_only":false,"server_only":false,"class":"STUStatescriptEntry",
        "fields":{"m_outPlug":{"$":"Plug","links":[[1,"m_beginPlug"]]}}
    });
    let bundle = json!({
        "version":1,"bodies":{},"missing":[],"graphs":[{
            "index":41,"items":2,"nodes":[entry,damage],"states":[1],"entries":[0],
            "remote":[],"sync_vars":[],"containers":{},"unknown_nodes":[],"fields":{},
            "header":{"m_nodesBitCount":4,"m_statesBitCount":4,"m_remoteSyncNodesBitCount":4,"m_syncVarsBitCount":4}
        }]
    });
    Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap())
}

fn requests(world: &mut RoomScriptWorld<'_>) -> Vec<RoomScriptRequest> {
    let subject = world.subject;
    world
        .world
        .get_mut::<ScriptRequestsOutboxComponent>(subject)
        .unwrap()
        .script_requests
        .take()
}

fn guid(value: &Json) -> u64 {
    orpheus_core::parse_guid(value.as_str().unwrap()).unwrap()
}

#[test]
fn owner_beam_ticks_preserve_credit_period_and_tags_across_target_changes() {
    let fixture = contract();
    let input = &fixture["input"];
    let source = input["owner"].as_u64().unwrap() as u32;
    let [a, b]: [u32; 2] = serde_json::from_value(input["targets"].clone()).unwrap();
    let unsupported = input["unsupported"].as_u64().unwrap() as u32;
    let frame = request_frame(&[
        (source, true, true),
        (a, true, true),
        (b, true, true),
        (unsupported, false, true),
    ]);
    let graphs = beam_graph(input);
    let (mut ecs, subject) = spawn_test_ecs(
        Arc::clone(&graphs),
        0,
        0,
        1,
        source,
        0,
        [0.0; 3],
        None,
        Some(Arc::new(frame)),
    );
    let pose_frame = input["pose_frame"].as_u64().unwrap() as u32;
    ecs.get_mut::<ScriptPoseComponent>(subject)
        .unwrap()
        .movement
        .frame = Some(pose_frame);
    let mut world = RoomScriptWorld::new(&mut ecs, subject);
    let site = Site {
        entity: source,
        instance: 1,
        graph: 41,
        node: Some(1),
    };
    assert!(world.supports_owner_beam_damage(site));
    assert!(!world.supports_owner_beam_damage(Site { entity: a, ..site }));
    let tags = [guid(&input["tags"][0]), guid(&input["tags"][1])];
    let mut root = Root::new(1, 41);
    root.variables
        .insert(411, Value::Integer(input["amount"].as_i64().unwrap()));
    root.variables.insert(412, Value::Asset(tags[1]));
    let mut component = Component::start(
        graphs,
        source,
        Variables::new(),
        vec![root],
        0,
        &mut world,
        MAX_INIT_WORK,
    )
    .unwrap();
    let tick = input["tick_ms"].as_u64().unwrap();
    for (targets, expected) in [
        (
            Value::Array(vec![Value::Entity(a), Value::Entity(b), Value::Entity(a)]),
            vec![a, b],
        ),
        (Value::Entity(b), vec![b]),
        (Value::Null, vec![]),
        (Value::Entity(a), vec![a]),
    ] {
        component
            .set_instance_variable(1, 410, targets, &mut world)
            .unwrap();
        component
            .advance_clock(component.now_ms() + tick, &mut world)
            .unwrap();
        let rows = requests(&mut world);
        assert_eq!(
            rows.iter().map(|row| row.wire).collect::<Vec<_>>(),
            expected
        );
        for row in rows {
            let ScriptEffect::Contact {
                source_frame,
                instigator,
                damage,
                loadout,
                tags: applied,
                impulse,
            } = row.effect
            else {
                panic!("expected beam contact");
            };
            assert_eq!(instigator, Some(source));
            assert_eq!(source_frame, pose_frame);
            assert_eq!(
                damage,
                fixture["expected"]["owner_damage"].as_f64().unwrap()
            );
            assert_eq!(loadout, Some(guid(&input["loadout"])));
            assert_eq!(applied.as_slice(), &tags);
            assert!(impulse.is_none());
        }
    }
    assert!(component.snapshot().unwrap().diagnostics.is_empty());
    component
        .set_instance_variable(1, 410, Value::Entity(unsupported), &mut world)
        .unwrap();
    component
        .advance_clock(component.now_ms() + tick, &mut world)
        .unwrap();
    assert!(requests(&mut world).is_empty());
    assert!(
        component
            .snapshot()
            .unwrap()
            .diagnostics
            .iter()
            .any(|d| d.issue == Issue::UnsupportedField("Summoner beam damage service"))
    );
    component.end_state(1, 0, &mut world).unwrap();
    component
        .set_instance_variable(1, 410, Value::Entity(a), &mut world)
        .unwrap();
    component
        .advance_clock(component.now_ms() + tick, &mut world)
        .unwrap();
    assert!(requests(&mut world).is_empty());
}

#[test]
fn paired_beam_keeps_npc_ray_and_pause_admission() {
    let fixture = contract();
    let input = &fixture["input"];
    let source = input["owner"].as_u64().unwrap() as u32;
    let [a, b]: [u32; 2] = serde_json::from_value(input["targets"].clone()).unwrap();
    let graphs = beam_graph(input);
    let (mut ecs, subject) = spawn_test_ecs(
        Arc::clone(&graphs),
        0,
        0,
        1,
        source,
        0,
        [0.0; 3],
        None,
        None,
    );
    let control_records = crate::script_enemy::AiControlRecords {
        summoner_rays: [
            BeamContact {
                entity: Some(b),
                hit: true,
            },
            BeamContact::default(),
        ],
        ..Default::default()
    };
    ecs.entity_mut(subject).insert(ScriptNpcPairComponent {
        controller_definition: 0,
        skin: None,
        gate: None,
        roster: None,
        spawn_anchors: None,
        game_params: None,
        body_variables: Variables::new(),
        controller_variables: Variables::new(),
        control_records,
        behavior_records: Default::default(),
        messages: Default::default(),
        retirement_requested: false,
    });
    let mut world = RoomScriptWorld::new(&mut ecs, subject);
    assert!(!world.supports_owner_beam_damage(Site {
        entity: source,
        instance: 1,
        graph: 41,
        node: Some(1)
    }));
    let mut root = Root::new(1, 41);
    root.variables
        .insert(410, Value::Array(vec![Value::Entity(a), Value::Entity(b)]));
    root.variables
        .insert(411, Value::Integer(input["amount"].as_i64().unwrap()));
    let mut component = Component::start(
        graphs,
        source,
        Variables::new(),
        vec![root],
        0,
        &mut world,
        MAX_INIT_WORK,
    )
    .unwrap();
    let tick = input["tick_ms"].as_u64().unwrap();
    for paused in [true, false] {
        world
            .world
            .get_mut::<ScriptNpcPairComponent>(subject)
            .unwrap()
            .control_records
            .room_boss_pause = paused;
        component
            .advance_clock(component.now_ms() + tick, &mut world)
            .unwrap();
        assert!(requests(&mut world).is_empty());
        let records = &world
            .world
            .get::<ScriptNpcPairComponent>(subject)
            .unwrap()
            .control_records;
        let hits = &records.scripted_damage;
        if paused {
            assert!(hits.is_empty());
        } else {
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].target, b);
            assert_eq!(hits[0].source, source);
            assert_eq!(
                hits[0].amount,
                fixture["expected"]["npc_damage"].as_f64().unwrap()
            );
        }
    }
    assert!(component.snapshot().unwrap().diagnostics.is_empty());
}
