use super::*;
use crate::{
    game_combat::{PosedHitscan, ShotContext, tests::fixture_ground},
    game_hitscan::HitDefinition,
    game_replication::BodyId,
    mover_settings::{MoverCatalog, MoverSettings},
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

fn spawn_test_player(
    room: &mut RoomSimulation,
    entity: u32,
    team: u8,
    position: Vec3,
    body_template: u64,
    health: f64,
) -> BodyId {
    let contact = Arc::new(crate::contact_world::ContactWorld::new(Vec::new()).unwrap());
    let mover =
        crate::mover::Mover::new(MoverSettings::default(), contact, position, 0, 0x18).unwrap();
    let id = BodyId {
        entity,
        generation: 1,
    };
    let mut state =
        crate::game_combat::PlayerBodyState::new(id, entity, 0, team, 1, mover, None, 100, None);
    state.body_template = body_template;
    state.set_fixture_vitals(Vitals::new(health, 0.0, 0.0));
    room.spawn_player_body(state).unwrap();
    id
}

#[test]
fn barrier_hit_emits_reliable_25000_with_contact_set_point_and_normal() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let (mut room, wire) = receiver_room(&contract["input"], true);
    room.enable_received_damage_feedback();

    let owner_id = spawn_test_player(
        &mut room,
        OWNER,
        0,
        [0.0, 0.0, -2.0],
        0x0400_0000_0000_0001,
        200.0,
    );
    let _attacker = spawn_test_player(
        &mut room,
        SOURCE,
        1,
        [0.0, 1.0, 5.0],
        0x0400_0000_0000_0002,
        200.0,
    );

    let weapon_guid = 0x0400_0000_0000_03D4;
    let body_cs = 0x05EE;
    let weapon_cs = 0x030D;
    room.set_body_contact_sets(std::collections::BTreeMap::from([(DEFINITION, body_cs)]));
    room.set_projectile_contact_sets(std::collections::BTreeMap::from([(
        weapon_guid,
        (weapon_cs, 0x0015),
    )]));

    let impact_point = [0.2, 1.1, 2.0];
    let normal = [0.0, 0.0, 1.0];
    let cs = room.resolve_contact_set(Some(weapon_guid), false, Some(DEFINITION));
    let dealt = room.damage_barrier_or_deployable_with_impact(
        wire,
        true,
        35.0,
        SOURCE,
        12,
        Duration::from_millis(200),
        &HitTags::EMPTY,
        crate::vitals::ArmorRule::Standard,
        Some([0.0, 1.0, 5.0]),
        Some(impact_point),
        Some(normal),
        cs,
    );
    assert_eq!(dealt, 35.0);

    let cues: Vec<_> = room
        .take_player_cues()
        .into_iter()
        .filter(|cue| {
            matches!(
                cue.notice,
                crate::game_combat_messages::CombatNotice::DamageReceived { .. }
            )
        })
        .collect();
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].listener, owner_id);
    let crate::game_combat_messages::CombatNotice::DamageReceived {
        source,
        victim,
        dealt: notice_dealt,
        origin,
        impact_point: notice_point,
        normal: notice_normal,
        contact_set,
        armor_or_shield,
        ..
    } = cues[0].notice
    else {
        panic!("expected DamageReceived notice");
    };
    assert_eq!(source, SOURCE);
    assert_eq!(victim, wire);
    assert_eq!(notice_dealt, 35.0);
    assert_eq!(origin, Some([0.0, 1.0, 5.0]));
    assert_eq!(notice_point, Some(impact_point));
    assert_eq!(notice_normal, Some(normal));
    assert_eq!(contact_set, weapon_cs);
    assert!(armor_or_shield);
}

#[test]
fn barrier_zero_and_self_damage_emit_no_25000_notice() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let (mut room, wire) = receiver_room(&contract["input"], true);
    room.enable_received_damage_feedback();
    let _owner = spawn_test_player(
        &mut room,
        OWNER,
        0,
        [0.0, 0.0, 0.0],
        0x0400_0000_0000_0001,
        200.0,
    );
    let _attacker = spawn_test_player(
        &mut room,
        SOURCE,
        1,
        [0.0, 1.0, 5.0],
        0x0400_0000_0000_0002,
        200.0,
    );

    // Zero damage emits nothing.
    let zero_dealt = room.damage_barrier_or_deployable_with_impact(
        wire,
        true,
        0.0,
        SOURCE,
        13,
        Duration::from_millis(210),
        &HitTags::EMPTY,
        crate::vitals::ArmorRule::Standard,
        Some([0.0, 1.0, 5.0]),
        Some([0.0, 1.0, 2.0]),
        Some([0.0, 0.0, 1.0]),
        0x030D,
    );
    assert_eq!(zero_dealt, 0.0);
    assert!(room.take_player_cues().is_empty());

    // Owner damaging their own barrier emits no directional marker.
    let self_dealt = room.damage_barrier_or_deployable_with_impact(
        wire,
        true,
        20.0,
        OWNER,
        14,
        Duration::from_millis(220),
        &HitTags::EMPTY,
        crate::vitals::ArmorRule::Standard,
        Some([0.0, 0.0, 0.0]),
        Some([0.0, 1.0, 2.0]),
        Some([0.0, 0.0, -1.0]),
        0x030D,
    );
    assert_eq!(self_dealt, 20.0);
    assert!(room.take_player_cues().is_empty());
}

#[test]
fn player_impact_prefers_weapon_contact_set_over_body_fallback() {
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    room.enable_received_damage_feedback();

    let victim_body = 0x0400_0000_0000_0001;
    let weapon_guid = 0x0400_0000_0000_0400;
    let body_cs = 0x05EE;
    let direct_cs = 0x030D;
    let blast_cs = 0x0015;
    room.set_body_contact_sets(std::collections::BTreeMap::from([(victim_body, body_cs)]));
    room.set_projectile_contact_sets(std::collections::BTreeMap::from([(
        weapon_guid,
        (direct_cs, blast_cs),
    )]));

    let victim_id = spawn_test_player(&mut room, OWNER, 0, [0.0, 0.0, 0.0], victim_body, 250.0);
    let _attacker = spawn_test_player(&mut room, SOURCE, 1, [0.0, 0.0, 10.0], victim_body, 250.0);

    // Direct hit uses weapon direct contact set.
    let direct_impact = crate::game_hitscan::Impact {
        boost_sources: Default::default(),
        tags: HitTags::EMPTY,
        entity: OWNER,
        distance: 10.0,
        damage: 25.0,
        critical: false,
        loadout: Some(weapon_guid),
        impulse: None,
        geometry: Some(crate::game_hitscan::ImpactGeometry::Direct {
            origin: [0.0, 0.0, 10.0],
            point: [0.0, 1.0, 0.3],
            direction: [0.0, 0.0, -1.0],
            normal: [0.0, 0.0, 1.0],
        }),
    };
    let context = ShotContext {
        team: 1,
        quanta: 0,
        tick: 10,
        now: Duration::from_millis(160),
    };
    let hit = room
        .apply_player_impact_with_contact_set(SOURCE, 10, context, &direct_impact, direct_cs)
        .unwrap();
    assert!(hit.is_some());
    let direct_cue = room
        .take_player_cues()
        .into_iter()
        .find(|c| {
            matches!(
                c.notice,
                crate::game_combat_messages::CombatNotice::DamageReceived { .. }
            )
        })
        .expect("direct impact cue");
    assert_eq!(direct_cue.listener, victim_id);
    if let crate::game_combat_messages::CombatNotice::DamageReceived { contact_set, .. } =
        direct_cue.notice
    {
        assert_eq!(contact_set, direct_cs);
    }

    // Blast hit uses weapon blast contact set.
    let blast_impact = crate::game_hitscan::Impact {
        geometry: Some(crate::game_hitscan::ImpactGeometry::Blast {
            origin: [0.0, 0.0, 3.0],
        }),
        ..direct_impact
    };
    let hit = room
        .apply_player_impact_with_contact_set(SOURCE, 11, context, &blast_impact, blast_cs)
        .unwrap();
    assert!(hit.is_some());
    let blast_cue = room
        .take_player_cues()
        .into_iter()
        .find(|c| {
            matches!(
                c.notice,
                crate::game_combat_messages::CombatNotice::DamageReceived { .. }
            )
        })
        .expect("blast impact cue");
    if let crate::game_combat_messages::CombatNotice::DamageReceived { contact_set, .. } =
        blast_cue.notice
    {
        assert_eq!(contact_set, blast_cs);
    }

    // Unknown weapon falls back to victim body contact set.
    let fallback_impact = crate::game_hitscan::Impact {
        loadout: None,
        ..direct_impact
    };
    let hit = room
        .apply_player_impact_with_contact_set(SOURCE, 12, context, &fallback_impact, 0)
        .unwrap();
    assert!(hit.is_some());
    let fallback_cue = room
        .take_player_cues()
        .into_iter()
        .find(|c| {
            matches!(
                c.notice,
                crate::game_combat_messages::CombatNotice::DamageReceived { .. }
            )
        })
        .expect("fallback impact cue");
    if let crate::game_combat_messages::CombatNotice::DamageReceived { contact_set, .. } =
        fallback_cue.notice
    {
        assert_eq!(contact_set, body_cs);
    }

    // Self-damage emits no directional 25000 cue.
    let self_impact = crate::game_hitscan::Impact {
        entity: OWNER,
        ..direct_impact
    };
    let hit = room
        .apply_player_impact_with_contact_set(OWNER, 13, context, &self_impact, direct_cs)
        .unwrap();
    // Self-hits apply damage without emitting a directional hit marker.
    assert!(hit.is_none());
    let self_cues: Vec<_> = room
        .take_player_cues()
        .into_iter()
        .filter(|c| {
            matches!(
                c.notice,
                crate::game_combat_messages::CombatNotice::DamageReceived { .. }
            )
        })
        .collect();
    assert!(self_cues.is_empty());
}
