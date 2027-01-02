use super::*;
use crate::{
    game_combat::{PosedHitscan, ShotContext, tests::fixture_ground},
    game_hitscan::HitDefinition,
    mover_settings::MoverCatalog,
    projectile_flight::{Blast, ProjectileBallistics, ProjectileFlight},
    scene_assets::BotQueries,
};

const CONTRACT: &str =
    include_str!("../../../../../../../fixtures/behavior/barrier-damage-message-v1.json");
const DEFINITION: u64 = 0x0400_0000_0000_7102;
const OWNER: u32 = 0xa000_0101;
const SOURCE: u32 = 0xa000_0201;
const ORIGIN: Vec3 = [0.0, 1.0, 0.0];
const DIRECTION: Vec3 = [0.0, 0.0, 1.0];

fn receiver_room(input: &Json, pet: bool) -> (RoomSimulation, u32) {
    let definition = format!("0x{DEFINITION:016X}");
    let bundle = json!({
        "version": 1, "bodies": {}, "missing": [],
        "entity_mirror_components": {(definition.clone()): [true, true]},
        "entities": {(definition): {
            "name": "Receiver", "graphs": [{"graph": 1, "m_75408640": 0}], "weapons": [],
            "components": ["STUHealthComponent", "STUStatescriptComponent", "STUTargetTagComponent"],
            "raycast_receiver": input["receiver"]
        }},
        "graphs": [{
            "index": 1, "items": 1, "states": [], "entries": [0], "remote": [],
            "sync_vars": [], "containers": {}, "unknown_nodes": [], "fields": {},
            "header": {
                "m_nodesBitCount": 1, "m_statesBitCount": 1,
                "m_remoteSyncNodesBitCount": 1, "m_syncVarsBitCount": 1
            },
            "nodes": [input["listener"]]
        }]
    });
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    room.set_script_graphs(Arc::new(graphs), 1);
    let health = input["health"].as_f64().unwrap();
    if pet {
        room.spawn_room_pet(
            OWNER,
            0,
            next_pet_wire_id(),
            DEFINITION,
            None,
            [0.0; 3],
            0,
            Some(health),
            None,
            10,
        );
    } else {
        room.spawn_impact_deployable(
            OWNER,
            0,
            ImpactSpawn {
                definition: DEFINITION,
                on_spawn_graph: None,
            },
            [0.0; 3],
            0,
            10,
        );
    }
    let created = room.take_created();
    assert_eq!(created.len(), 1);
    let wire = created[0].entity;
    if !pet {
        room.deployable_mut(wire).unwrap().vitals = Some(Vitals::new(health, 0.0, 0.0));
    }
    (room, wire)
}

fn hit(input: &Json, stronger: bool) -> HitDefinition {
    let (amount, tag) = if stronger {
        ("damage", "tag")
    } else {
        ("weaker", "other_tag")
    };
    let mut tags = HitTags::EMPTY;
    assert!(tags.push(asset_guid(&input[tag]).unwrap()));
    HitDefinition {
        tags,
        amount: input[amount].as_f64().unwrap(),
        loadout: None,
        falloff: None,
        critical: 1.0,
    }
}

fn assert_receipt(room: &mut RoomSimulation, wire: u32, contract: &Json) {
    let updates = room.take_scripted_health();
    assert_eq!(json!(updates.len()), contract["expected"]["health_updates"]);
    assert_eq!(updates[0].entity, wire);
    assert!(
        matches!(&updates[0].operation, Some(Operation::Update(parts)) if parts.len() == 1 && parts[0].index == 51)
    );
    room.advance_deployables(12);
    let (vitals, component) = if let Some(pet) = room.pet(wire) {
        (pet.vitals.as_ref(), pet.component.as_ref())
    } else {
        let dep = room.deployable(wire).unwrap();
        (dep.vitals.as_ref(), dep.component.as_ref())
    };
    assert_eq!(
        vitals.unwrap().total(),
        contract["expected"]["remaining"].as_f64().unwrap()
    );
    let snapshot = component.unwrap().snapshot().unwrap();
    let vars = &snapshot.instances[&1].variables;
    let input = &contract["input"];
    assert_eq!(vars.get(&901), Some(&Value::Entity(SOURCE)));
    assert_eq!(vars.get(&902), Some(&Value::Entity(SOURCE)));
    assert_eq!(
        vars.get(&903),
        Some(&Value::Float(input["damage"].as_f64().unwrap()))
    );
    assert_eq!(
        vars.get(&904),
        Some(&Value::Array(vec![Value::Asset(
            asset_guid(&input["tag"]).unwrap()
        )]))
    );
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
}

#[test]
fn hostile_hitscan_delivers_settled_damage_to_pet_and_landed_receivers() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let input = &contract["input"];
    let ground = fixture_ground();
    let movers = MoverCatalog::with_entries([]);
    let queries = BotQueries::new(false, &movers, &ground, None);
    for pet in [true, false] {
        let (mut room, wire) = receiver_room(input, pet);
        for team in [0, 1] {
            let shot = PosedHitscan {
                ray_category: None,
                source: SOURCE,
                origin: ORIGIN,
                direction: DIRECTION,
                command: crate::commands::Command {
                    frame: 11,
                    ..Default::default()
                },
                shot_frame: 11,
                reach: 10.0,
                hit: hit(input, true),
                knockback: None,
            };
            let context = ShotContext {
                team,
                quanta: 1,
                tick: 11,
                now: Duration::ZERO,
            };
            assert!(
                room.hitscan(&queries, shot, context, |_| true)
                    .unwrap()
                    .is_none()
            );
            if team == 0 {
                assert_eq!(
                    json!(room.take_scripted_health().len()),
                    contract["expected"]["allied_updates"]
                );
            }
        }
        assert_receipt(&mut room, wire, &contract);
    }
}

#[test]
fn npc_pellets_recheck_a_broken_receiver_and_preserve_actor_hit_tags() {
    use crate::game_combat::{
        TargetPose, WeaponTarget, combat_settlement::npc_hitscan::NpcRayContext,
    };
    use crate::game_hitscan::HitscanShot;

    let contract: Json = serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/hitscan-defense-contact-v1.json"
    ))
    .unwrap();
    let receiver: Json = serde_json::from_str(CONTRACT).unwrap();
    let (mut room, wire) = receiver_room(&receiver["input"], false);
    let ground = fixture_ground();
    let movers = MoverCatalog::with_entries([]);
    let queries = BotQueries::new(false, &movers, &ground, None);
    let targets = [WeaponTarget {
        wire: OWNER,
        team: 0,
        pose: TargetPose {
            feet: [0.0, 0.0, 5.0],
            height: 2.0,
            radius: 0.5,
            eye: 1.5,
        }
        .into(),
    }];
    let context = NpcRayContext {
        source: SOURCE,
        team: 1,
        tick: 11,
        now: Duration::ZERO,
        targets: &targets,
    };
    let mut definition = hit(&receiver["input"], true);
    definition.amount = contract["input"]["break_damage"].as_f64().unwrap();
    let scale = contract["input"]["scale"].as_f64().unwrap();
    let mut hits = Vec::new();
    for _ in 0..2 {
        let pellet = HitscanShot {
            origin: ORIGIN,
            direction: DIRECTION,
            reach: contract["input"]["reach"].as_f64().unwrap(),
            hit: definition,
        };
        hits.extend(
            room.resolve_npc_hitscan(&queries, &context, pellet, &|n| n * scale)
                .unwrap(),
        );
    }
    let events = room.debug_defense_events();
    assert_eq!(
        json!(events.len()),
        contract["expected"]["pellets_to_break"]
    );
    assert_eq!(events[0].defender, wire);
    assert_eq!(events[0].kind, "barrier_broken");
    assert_eq!(json!(hits.len()), contract["expected"]["pellets_to_actor"]);
    assert_eq!(hits[0].target, OWNER);
    assert_eq!(hits[0].amount, definition.amount * scale);
    assert_eq!(hits[0].impact.unwrap().tags, definition.tags);
}

#[test]
fn projectile_receiver_gets_only_the_tags_of_the_settled_contribution() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let input = &contract["input"];
    for direct_stronger in [true, false] {
        let (mut room, wire) = receiver_room(input, false);
        let flight = ProjectileFlight::new(
            ProjectileBallistics {
                speed: 10.0,
                lifetime: 1.0,
                max_distance: None,
                radius: 0.0,
                terrain_radius: 0.0,
                definition: None,
                direct: Some(hit(input, direct_stronger)),
                blast: Some(Blast {
                    hit: hit(input, !direct_stronger),
                    rings: vec![(1.0, 1.0)],
                    self_damage_scale: 0.0,
                    self_knockback_scale: 0.0,
                    knockback: None,
                    detonate_on_expiry: false,
                }),
                sticks_on_impact: false,
                terrain_rebound: None,
            },
            ORIGIN,
            DIRECTION,
            Some(11),
        )
        .unwrap();
        let (damage, tags) = flight.barrier_impact();
        let (target, pet, distance, _) = room
            .probe_barrier_ray(Some(1), false, ORIGIN, DIRECTION, 10.0)
            .unwrap();
        assert_eq!((target, pet, distance), (wire, false, 2.0));
        room.settle_projectile_barrier(target, pet, damage, &tags, SOURCE, 11, Duration::ZERO);
        assert_receipt(&mut room, wire, &contract);
    }
}
