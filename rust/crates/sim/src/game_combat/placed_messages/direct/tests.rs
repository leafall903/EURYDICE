use super::*;
use crate::{
    game_clock::FIRST_TICK, game_combat::tests::fixture_ground,
    room_script_world::components::mount_scene_placements, script_graph::RoomSpatialNeeds,
    script_init::WorldMessaging, script_wire::Value,
};
use serde_json::{Value as Json, json};

pub(super) const TOPIC: u64 = 0x0240_0000_0000_00a1;

pub(super) fn contract() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/statescript-direct-placement-v1.json"
    )))
    .unwrap()
}

fn startup_contract() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/entity-startup-mail-v1.json"
    )))
    .unwrap()
}

fn graphs(input: &Json) -> Arc<GraphStore> {
    Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle(input)).unwrap()).unwrap())
}

pub(super) fn bundle(input: &Json) -> Json {
    let topic = json!({"$":"STUConfigVarGameMessage","m_gameMessage":input["topic"]});
    let var = |slot: u32| json!({"$":"STUConfigVarDynamic","m_identifier":slot,"m_60DB8F99":false});
    let graph = |index: u32, nodes: Vec<Json>| {
        json!({
            "index":index, "items":nodes.len(), "entries":[0], "states":[], "remote":[],
            "sync_vars":[], "containers":{}, "fields":{}, "unknown_nodes":[],
            "header":{"m_nodesBitCount":4,"m_statesBitCount":4,"m_remoteSyncNodesBitCount":4,"m_syncVarsBitCount":4},
            "nodes":nodes
        })
    };
    let node = |i: u16, class: &str, fields: Json| {
        json!({"pos":i,"uid":i,"rid":i,"remote":-1,"state":null,"client_only":false,
            "server_only":false,"class":class,"fields":fields})
    };
    let listener = node(
        0,
        "STUStatescriptEntryGameMessage",
        json!({
            "m_gameMessage":topic,"m_B60ABDA4":var(81),
            "m_params":[{"m_B5051BCE":"0x0A40000000000007","m_out_Var":var(82)}]
        }),
    );
    let mut client = listener.clone();
    client["client_only"] = json!(true);
    let mut other = listener.clone();
    other["fields"]["m_gameMessage"]["m_gameMessage"] = json!("0x02400000000000A2");
    let mut dynamic = listener.clone();
    dynamic["fields"]["m_gameMessage"] = var(82);
    let entry = node(
        0,
        "STUStatescriptEntry",
        json!({"m_outPlug":{"$":"STUStatescriptOutputPlug","links":[[1,"m_inPlug"]]}}),
    );
    let send = node(
        1,
        "STUStatescriptActionSendGameMessage",
        json!({
            "m_ADEB6E05":true, "m_gameMessage":topic, "m_targets":var(85),
            "m_params":[{"m_B5051BCE":"0x0A40000000000007","m_value":input["payload"]}],
            "m_outPlug":{"$":"STUStatescriptOutputPlug","links":[]}
        }),
    );
    let assign = node(
        1,
        "STU_0F647E55",
        json!({
            "m_ADEB6E05":true, "m_targets":{"$":"STU_B5A0CAF0"},
            "m_67465E75":input["startup_team"],
            "m_outPlug":{"$":"STUStatescriptOutputPlug","links":[]}
        }),
    );
    let mut broken = graph(78, vec![listener.clone()]);
    broken["fields"]["m_publicSchema"] = input["broken_schema"].clone();
    json!({
        "version":1,"bodies":{},"missing":[],
        "graphs":[graph(77,vec![entry.clone(),assign]),broken,
                  graph(71,vec![entry,send]),graph(72,vec![listener]),
                  graph(74,vec![client]),graph(75,vec![other]),graph(76,vec![dynamic])]
    })
}

fn setup(input: &Json) -> (RoomSimulation, Arc<GraphStore>, GameMap, MapCatalog) {
    setup_with(input, graphs(input))
}

pub(super) fn setup_with(
    input: &Json,
    graphs: Arc<GraphStore>,
) -> (RoomSimulation, Arc<GraphStore>, GameMap, MapCatalog) {
    let mut map = GameMap::practice_range();
    map.map_guid = 81;
    map.mode_guid = 2;
    map.placeables = serde_json::from_value(input["scene"].clone()).unwrap();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.set_script_graphs(Arc::clone(&graphs), map.mode_guid);
    room.enable_spatial_queries(
        false,
        Arc::new(fixture_ground()),
        RoomSpatialNeeds::EntityTags,
    );
    mount_scene_placements(&mut room.world, &graphs, &map).unwrap();
    let catalog = MapCatalog::from_json(&input["catalog"].to_string()).unwrap();
    (room, graphs, map, catalog)
}

pub(super) fn scene<'a>(map: &'a GameMap, catalog: &'a MapCatalog) -> SceneBindings<'a> {
    SceneBindings {
        catalog,
        map,
        areas: &[],
        route_effects: &[],
        packs: &[],
        gate: None,
    }
}

fn publisher(world: &mut World, wire: u32) -> Entity {
    world
        .spawn(RoomPublicationSubject {
            wire,
            position: None,
        })
        .id()
}

pub(super) fn actor(world: &World, id: u32) -> Entity {
    world
        .resource::<Receivers>()
        .direct
        .as_ref()
        .unwrap()
        .actors[&(MAP_ENTITY_BIT | id)]
}

pub(super) fn vars(world: &World, id: u32, instance: u16) -> &Variables {
    let component = world.get::<Attachment>(actor(world, id)).unwrap();
    let snapshot = component.0.as_ref().unwrap().snapshot().unwrap();
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(snapshot.entity, MAP_ENTITY_BIT | id);
    &snapshot.instances[&instance].variables
}

pub(super) fn site(entity: u32) -> Site {
    Site {
        entity,
        instance: 1,
        graph: 71,
        node: Some(1),
    }
}

#[test]
fn disk_catalog_requires_every_mode_and_unambiguous_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game_maps_174.json");
    let load = |catalog: &Json| {
        std::fs::write(&path, catalog.to_string()).unwrap();
        MapCatalog::load(&path)
    };
    let catalog = &contract()["input"]["catalog"];
    let valid = load(catalog).unwrap();
    assert_eq!(valid.direct_placements(81, 2).len(), 4);
    assert!(valid.direct_placements(81, 3).is_empty());
    assert!(valid.direct_placements(82, 2).is_empty());
    let key = "direct_script_placements_by_mode";
    let mode = "0000000000000002";
    for case in [
        "missing", "extra", "mode", "alias", "position", "row", "graph",
    ] {
        let mut bad = catalog.clone();
        let card = &mut bad["51"];
        match case {
            "missing" => {
                card.as_object_mut().unwrap().remove(key);
            }
            "extra" => card[key]["4"] = json!([]),
            "alias" => card["modes"][1] = json!("0x2"),
            "mode" => {
                card[key].as_object_mut().unwrap().remove(mode);
            }
            "position" => card[key][mode][0]["position"] = Json::Null,
            "row" => card[key][mode][1]["placeable"] = json!(5),
            "graph" => card[key][mode][0]["script_bindings"][0]["graph"] = json!(72),
            _ => unreachable!(),
        }
        assert_eq!(load(&bad).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}

#[test]
fn directed_and_broadcast_messages_use_live_bindings_and_one_scene_clock() {
    let cases = contract();
    let input = &cases["input"];
    let (mut room, graphs, mut map, catalog) = setup(input);
    let mode = map.mode_guid;
    map.mode_guid = 3;
    assert!(
        !room
            .mount_direct_placements(&graphs, scene(&map, &catalog), &Variables::new())
            .unwrap()
    );
    map.mode_guid = mode;
    // A gate subscriber candidate has no specialized owner on a map without
    // an active route. The mode-scoped direct catalog still owns that root.
    assert_eq!(
        catalog
            .route_gate_notification_placements(map.map_guid, mode)
            .len(),
        1
    );
    assert!(
        crate::pvp_mode::route_gate_effects::prepare(&mut map, &catalog, &graphs)
            .unwrap()
            .is_empty()
    );
    // The objective host claims the first binding but not its sibling.
    map.objectives.push(
        serde_json::from_value(json!({
            "placeable":5, "initialization_script":{"graph":71,"variables":{}}
        }))
        .unwrap(),
    );
    let mount = |room: &mut RoomSimulation| {
        room.mount_direct_placements(&graphs, scene(&map, &catalog), &Variables::new())
    };
    assert!(mount(&mut room).unwrap());
    assert_eq!(mount(&mut room).unwrap_err().kind(), io::ErrorKind::Other);
    let registry = room.world.resource::<Receivers>().direct.as_ref().unwrap();
    let ids: Vec<_> = registry
        .actors
        .keys()
        .map(|wire| wire & !MAP_ENTITY_BIT)
        .collect();
    assert_eq!(json!(ids), cases["expected"]["receivers"]);
    for (i, &id) in ids.iter().enumerate() {
        let root = cases["expected"]["first_instance"][i].as_u64().unwrap() as u16;
        let vars = vars(&room.world, id, root);
        assert_eq!(
            vars[&73],
            Value::Integer(cases["expected"]["local_values"][i].as_i64().unwrap())
        );
        assert!(!vars.contains_key(&81));
    }
    let sender = publisher(&mut room.world, GAME_MODE_ENTITY);
    let payload = Value::Integer(input["payload"].as_i64().unwrap());
    let params = Variables::from([(7, payload.clone())]);
    let target = MAP_ENTITY_BIT | 6;
    let source = site(GAME_MODE_ENTITY);
    {
        let mut host = RoomScriptWorld::new(&mut room.world, sender);
        assert!(!host.send_message(source, target, TOPIC + 1, &params));
        assert!(!host.send_message(source, MAP_ENTITY_BIT | 7, TOPIC, &params));
        assert!(!host.send_message(source, MAP_ENTITY_BIT | 8, TOPIC, &params));
        assert!(!host.send_message(site(MAP_ENTITY_BIT | 5), target, TOPIC, &params));
        assert!(host.send_message(source, target, TOPIC, &params));
    }
    assert!(!vars(&room.world, 6, 1).contains_key(&81));
    room.prepare_spatial_frame(FIRST_TICK).unwrap();
    assert_eq!(
        vars(&room.world, 6, 1)[&81],
        Value::Entity(GAME_MODE_ENTITY)
    );
    assert_eq!(vars(&room.world, 6, 1)[&82], payload);
    assert!(!vars(&room.world, 5, 2).contains_key(&81));
    let next = Variables::from([(7, Value::Integer(99))]);
    assert!(RoomScriptWorld::new(&mut room.world, sender).route_game_message(source, TOPIC, &next));
    room.sample_spatial_frame(FIRST_TICK, true).unwrap();
    assert_eq!(vars(&room.world, 6, 1)[&82], payload);
    assert!(!vars(&room.world, 5, 2).contains_key(&81));
    room.prepare_spatial_frame(FIRST_TICK + 1).unwrap();
    for (id, root) in [(5, 2), (6, 1)] {
        assert_eq!(vars(&room.world, id, root)[&82], Value::Integer(99));
    }
    room.world.resource_mut::<ScriptEnvResource>().mode = 3;
    assert!(
        !RoomScriptWorld::new(&mut room.world, sender).send_message(source, target, TOPIC, &params)
    );
    room.world.resource_mut::<ScriptEnvResource>().mode = mode;
    let retired = actor(&room.world, 6);
    room.world.despawn(retired);
    let replacement = publisher(&mut room.world, target);
    assert_ne!(retired, replacement);
    assert!(
        !RoomScriptWorld::new(&mut room.world, sender).send_message(source, target, TOPIC, &params)
    );
    assert!(
        !RoomScriptWorld::new(&mut room.world, replacement).send_message(
            site(target),
            MAP_ENTITY_BIT | 5,
            TOPIC,
            &params
        )
    );
    room.prepare_spatial_frame(FIRST_TICK + 2).unwrap();
    assert_eq!(vars(&room.world, 5, 2)[&82], Value::Integer(99));
}

#[test]
fn missing_placement_graph_is_invalid_scene_data_before_any_actor_starts() {
    let input = &mut contract()["input"];
    let missing = input["missing_graph"].clone();
    input["catalog"]["51"]["direct_script_placements_by_mode"]["0000000000000002"][1]["script_bindings"]
        [0]["graph"] = missing;
    let (mut room, graphs, map, catalog) = setup(input);
    let count = room.world.entities().len();
    let error = room
        .mount_direct_placements(&graphs, scene(&map, &catalog), &Variables::new())
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(
        error.to_string().contains("missing ENTITY graph"),
        "{error}"
    );
    assert_eq!(room.world.entities().len(), count);
    assert!(!room.world.contains_resource::<Receivers>());
}

#[test]
fn malformed_startup_rolls_back_placement_teams_and_allows_clean_retry() {
    let input = &mut contract()["input"];
    let rows = &mut input["catalog"]["51"]["direct_script_placements_by_mode"]["0000000000000002"];
    rows[0]["script_bindings"][0]["graph"] = json!(77);
    rows[1]["script_bindings"][0]["graph"] = json!(78);
    let assigned = input["startup_team"].as_i64().unwrap() as i8;
    let wire = MAP_ENTITY_BIT | 5;
    for existing in [false, true] {
        let (mut room, graphs, map, catalog) = setup(input);
        let prior = BTreeMap::from([(wire, 1), (MAP_ENTITY_BIT | 8, 3)]);
        if existing {
            room.world
                .insert_resource(RoomPlacementTeams(prior.clone()));
        }
        let count = room.world.entities().len();
        let error = room
            .mount_direct_placements(&graphs, scene(&map, &catalog), &Variables::new())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error.to_string().contains("invalid ENTITY startup binding"),
            "{error}"
        );
        assert_eq!(room.world.entities().len(), count);
        assert!(!room.world.contains_resource::<Receivers>());
        assert_eq!(
            room.world
                .get_resource::<RoomPlacementTeams>()
                .map(|r| &r.0),
            existing.then_some(&prior)
        );
        let mut fixed = input["catalog"].clone();
        fixed["51"]["direct_script_placements_by_mode"]["0000000000000002"][1]["script_bindings"]
            [0]["graph"] = json!(72);
        let fixed = MapCatalog::from_json(&fixed.to_string()).unwrap();
        assert!(
            room.mount_direct_placements(&graphs, scene(&map, &fixed), &Variables::new())
                .unwrap()
        );
        let teams = &room.world.resource::<RoomPlacementTeams>().0;
        assert_eq!(teams[&wire], assigned);
        if existing {
            assert_eq!(teams[&(MAP_ENTITY_BIT | 8)], 3);
        }
        assert_eq!(vars(&room.world, 5, 2)[&73], Value::Integer(11));
        assert_eq!(vars(&room.world, 6, 1)[&73], Value::Integer(22));
    }
}

#[test]
fn startup_send_binds_forward_or_rejects_the_entire_mount() {
    let fixture = startup_contract();
    for order in fixture["input"]["orders"].as_array().unwrap() {
        for case in fixture["expected"]["cases"].as_array().unwrap() {
            let input = &mut contract()["input"];
            let rows = &mut input["catalog"]["51"]["direct_script_placements_by_mode"];
            rows["0000000000000002"][1]["script_bindings"][0]["graph"] =
                case["receiver_graph"].clone();
            let (mut room, graphs, map, catalog) = setup(input);
            let mut plans = scene(&map, &catalog).prepare(&room.world, &graphs).unwrap();
            // Inject a resolved entity operand. The direct ENTITY catalog carries
            // binding variables, not the creation-instance UUID lookup table.
            plans[0].roots[0]
                .variables
                .insert(85, Value::Entity(MAP_ENTITY_BIT | 6));
            let mut to_mode = Root::new(3, 71);
            to_mode
                .variables
                .insert(85, Value::Entity(GAME_MODE_ENTITY));
            plans[0].roots.push(to_mode);
            let prior = fixture["input"]["prior_sender"].as_u64().unwrap() as u32;
            room.world.insert_resource(RoomStartupScripts {
                mode_inbox: vec![(
                    prior,
                    RoomMessage {
                        id: TOPIC + 1,
                        parameters: Variables::new(),
                    },
                )],
            });
            match order.as_str().unwrap() {
                "sender_first" => (),
                "receiver_first" => plans.reverse(),
                _ => panic!("unknown initialization order {order}"),
            }
            let count = room.world.entities().len();
            let result = room.mount_direct_plans(&graphs, map.mode_guid, &Variables::new(), plans);
            let inbox = &room.world.resource::<RoomStartupScripts>().mode_inbox;
            assert_eq!(json!(inbox.len()), case["startup_mode_messages"]);
            assert_eq!((inbox[0].0, inbox[0].1.id), (prior, TOPIC + 1));
            if !case["accept"].as_bool().unwrap() {
                assert!(result.unwrap_err().to_string().contains("unbound ENTITY"));
                assert!(!room.world.contains_resource::<Receivers>());
                assert_eq!(room.world.entities().len(), count);
                continue;
            }
            result.unwrap();
            assert_eq!((inbox[1].0, inbox[1].1.id), (MAP_ENTITY_BIT | 5, TOPIC));
            assert_eq!(
                inbox[1].1.parameters[&7],
                Value::Integer(input["payload"].as_i64().unwrap())
            );
            assert!(!vars(&room.world, 6, 1).contains_key(&81));
            room.prepare_spatial_frame(FIRST_TICK).unwrap();
            assert_eq!(
                vars(&room.world, 6, 1)[&81],
                Value::Entity(MAP_ENTITY_BIT | 5)
            );
            assert_eq!(
                vars(&room.world, 6, 1)[&82],
                Value::Integer(input["payload"].as_i64().unwrap())
            );
            assert!(!vars(&room.world, 5, 2).contains_key(&81));
        }
    }
}

#[test]
fn retired_placement_drops_pending_broadcast_even_when_the_wire_returns() {
    let input = &mut contract()["input"];
    let rows = &mut input["catalog"]["51"]["direct_script_placements_by_mode"]["0000000000000002"];
    rows[0]["script_bindings"] = rows[1]["script_bindings"].clone();
    let (mut room, store, map, catalog) = setup(input);
    room.mount_direct_placements(&store, scene(&map, &catalog), &Variables::new())
        .unwrap();
    let mode_actor = publisher(&mut room.world, GAME_MODE_ENTITY);
    let source = site(GAME_MODE_ENTITY);
    let wire = MAP_ENTITY_BIT | 5;
    let old = actor(&room.world, 5);
    let params = Variables::from([(7, Value::Integer(42))]);
    room.world.resource_mut::<ScriptEnvResource>().graphs = graphs(input);
    {
        let mut host = RoomScriptWorld::new(&mut room.world, mode_actor);
        assert!(!host.route_game_message(source, TOPIC, &params));
        assert!(!host.send_message(source, wire, TOPIC, &params));
    }
    room.world.resource_mut::<ScriptEnvResource>().graphs = store;
    assert!(!RoomScriptWorld::new(&mut room.world, old).route_game_message(source, TOPIC, &params));
    assert!(
        RoomScriptWorld::new(&mut room.world, mode_actor)
            .route_game_message(source, TOPIC, &params)
    );
    room.world
        .resource_mut::<RoomPlacementIdentities>()
        .0
        .remove(&wire);
    room.prepare_spatial_frame(FIRST_TICK).unwrap();
    assert_eq!(vars(&room.world, 6, 1)[&82], Value::Integer(42));
    assert!(room.world.get::<Attachment>(old).is_none());
    room.world
        .resource_mut::<RoomPlacementIdentities>()
        .0
        .insert(wire);
    assert!(
        !RoomScriptWorld::new(&mut room.world, mode_actor)
            .send_message(source, wire, TOPIC, &params)
    );
    assert!(!RoomScriptWorld::new(&mut room.world, old).send_message(
        site(wire),
        MAP_ENTITY_BIT | 6,
        TOPIC,
        &params
    ));
    room.prepare_spatial_frame(FIRST_TICK + 1).unwrap();
    assert!(room.world.get::<Attachment>(old).is_none());
}

#[test]
fn placed_subscriptions_rebind_only_after_the_recipient_frame() {
    let input = &mut contract()["input"];
    let rows = &mut input["catalog"]["51"]["direct_script_placements_by_mode"]["0000000000000002"];
    rows[0]["script_bindings"] = json!([{"graph":76,"variables":{}}]);
    rows[1]["script_bindings"] = rows[0]["script_bindings"].clone();
    let (mut room, graphs, map, catalog) = setup(input);
    let mut plans = scene(&map, &catalog).prepare(&room.world, &graphs).unwrap();
    let next = crate::script_graph::asset_guid(&startup_contract()["input"]["next_topic"]).unwrap();
    assert_ne!(TOPIC, next);
    for (plan, topic) in plans.iter_mut().zip([TOPIC, next]) {
        plan.roots[0].variables.insert(82, Value::Asset(topic));
    }
    room.mount_direct_plans(&graphs, map.mode_guid, &Variables::new(), plans)
        .unwrap();
    let actor = publisher(&mut room.world, GAME_MODE_ENTITY);
    let source = site(GAME_MODE_ENTITY);
    let target = MAP_ENTITY_BIT | 5;
    let params = Variables::from([(7, Value::Asset(next))]);
    {
        let mut host = RoomScriptWorld::new(&mut room.world, actor);
        assert!(host.route_game_message(source, TOPIC, &params));
        assert!(!host.send_message(source, target, next, &params));
    }
    room.prepare_spatial_frame(FIRST_TICK).unwrap();
    assert_eq!(
        vars(&room.world, 5, 1)[&81],
        Value::Entity(GAME_MODE_ENTITY)
    );
    assert_eq!(vars(&room.world, 5, 1)[&82], Value::Asset(next));
    assert!(!vars(&room.world, 6, 1).contains_key(&81));
    {
        let mut host = RoomScriptWorld::new(&mut room.world, actor);
        assert!(!host.send_message(source, target, TOPIC, &params));
        assert!(host.route_game_message(
            source,
            next,
            &Variables::from([(7, Value::Asset(TOPIC))])
        ));
    }
    room.prepare_spatial_frame(FIRST_TICK + 1).unwrap();
    for id in [5, 6] {
        assert_eq!(
            vars(&room.world, id, 1)[&81],
            Value::Entity(GAME_MODE_ENTITY)
        );
        assert_eq!(vars(&room.world, id, 1)[&82], Value::Asset(TOPIC));
    }
}

#[test]
#[ignore = "tier:t3a-runtime: requires 104319 ENTITY bindings and original graphs"]
fn prepared_scene_preserves_the_authored_mapping_override_on_the_first_frame() {
    use crate::pvp_mode::{MODE_CONTROL, START_IMMEDIATELY};

    let runtime = crate::test_support::runtime::shared_runtime_104319();
    let catalog = runtime.maps();
    let assets = runtime.scene_assets();
    let map = catalog
        .game_map(
            0x0800_0000_0000_04b7,
            MODE_CONTROL,
            "Control",
            false,
            &[6, 6],
        )
        .unwrap();
    let placement = 1108;
    assert!(map.placeables.contains(&placement));
    let row = catalog
        .direct_placements(map.map_guid, map.mode_guid)
        .iter()
        .find(|row| row.placeable == placement)
        .expect("server-authorized ENTITY mapping");
    let (index, binding) = row
        .script_bindings
        .iter()
        .enumerate()
        .find(|(_, binding)| binding.graph == 0x0bd5)
        .unwrap();
    let expected = script_expr::evaluate(&binding.variables[&7295], &mut EmptyContext).unwrap();
    assert_eq!(expected, Value::Integer(1));
    let root = u16::try_from(index + 1).unwrap();
    let mut scene = assets
        .prepare_custom(map.clone(), 0, START_IMMEDIATELY)
        .unwrap();
    let room = scene.simulation_mut();
    let subject = actor(&room.world, placement);
    assert_eq!(
        room.world
            .get::<RoomPublicationSubject>(subject)
            .unwrap()
            .position,
        Some(row.position)
    );
    assert_eq!(vars(&room.world, placement, root)[&7295], expected);
    room.prepare_spatial_frame(FIRST_TICK).unwrap();
    let component = room.world.get::<Attachment>(subject).unwrap();
    let vm = component.0.as_ref().unwrap();
    let instance = &vm.snapshot().unwrap().instances[&root];
    assert_eq!(instance.graph, binding.graph);
    // The sample is frame one. VM advancement includes its final millisecond.
    assert_eq!(vm.now_ms(), 2 * FRAME_MS - 1);
    assert_eq!(vars(&room.world, placement, root)[&7295], expected);
    room.sample_spatial_frame(FIRST_TICK, true).unwrap();
    room.prepare_spatial_frame(FIRST_TICK + 1).unwrap();
    let attachment = room.world.get::<Attachment>(subject).unwrap();
    assert_eq!(attachment.0.as_ref().unwrap().now_ms(), 3 * FRAME_MS - 1);
    // Prepare the same scene again after teardown. The new attachment must
    // start at its own clock with its own local overrides.
    drop(scene);
    let mut reopened = assets.prepare_custom(map, 0, START_IMMEDIATELY).unwrap();
    let room = reopened.simulation_mut();
    let subject = actor(&room.world, placement);
    let attachment = room.world.get::<Attachment>(subject).unwrap();
    assert_eq!(attachment.0.as_ref().unwrap().now_ms(), 0);
    assert_eq!(vars(&room.world, placement, root)[&7295], expected);
    room.prepare_spatial_frame(FIRST_TICK).unwrap();
    let attachment = room.world.get::<Attachment>(subject).unwrap();
    assert_eq!(attachment.0.as_ref().unwrap().now_ms(), 2 * FRAME_MS - 1);
}
