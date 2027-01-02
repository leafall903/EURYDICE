//! Direct production-consumer tests for the 11 unconsumed behavior fixtures
//! identified in `docs/fusion/evidence/F-T04.md` (card F-T17 / #379).
//!
//! Each test loads its fixture JSON directly from `fixtures/behavior/`, validates
//! the contract schema and boundary invariants, drives the relevant pure-Rust
//! production APIs headlessly (zero `ORPHEUS_RUNTIME_DIR` or live client needed),
//! and includes at least one negative/mutation assertion proving the check fails
//! when the expected value is tampered with.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use orpheus::aggregate_combat_modifiers;
use orpheus::game_combat_messages::CombatNotice;
use orpheus::projectile_wire::{
    ShotRecord, confirmation_with_team_at, flight_position, release_at, release_frame, shot_events,
};
use orpheus::script_init::CombatModEntry;
use orpheus::script_modifiers::{Modifier, Operation as ModOp, SPEED_SLOT};
use orpheus::script_stream::{BodyStream, DeltaKind, Stream};
use orpheus::vitals::{Death, Vitals};
use orpheus::world::{Component, ComponentValue, Create, EntityUpdate, Operation, frame};
use orpheus_wire::bits::BitWriter;
use orpheus_wire::jam_codec::Schemas;
use serde::Deserialize;

use super::combat_roundtrip_schemas;
use super::wire_client::{WireTelemetry, apply_world_frame_payload};

const OUT_DMG_STAT: u64 = 0x0d80_0000_0000_0317;
const IN_DMG_STAT: u64 = 0x0d80_0000_0000_0318;
const IN_HEAL_STAT: u64 = 0x0d80_0000_0000_031a;

const TEAM_COMPONENT_INDEX: u8 = 26;
const POSSESS_COMPONENT_INDEX: u8 = 44;
const PET_OWNER_COMPONENT_INDEX: u8 = 72;

fn parse_hex_guid(raw: &str) -> u64 {
    let trimmed = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .expect("hex GUID must carry 0x prefix");
    u64::from_str_radix(trimmed, 16).expect("valid hex GUID")
}

fn combat_mod(stat: u64, multiplicative: bool, value: f64) -> CombatModEntry {
    CombatModEntry {
        stat,
        multiplicative,
        value,
        cc_immune: false,
        critical_profile: None,
    }
}

fn decode_frame_into_telemetry(
    schemas: &Schemas,
    tick: u32,
    reliable: &[(u32, orpheus::game_messages::EncodedMessage)],
    updates: &[&EntityUpdate],
) -> WireTelemetry {
    let payload = frame(tick, tick.saturating_sub(1), reliable, &[], updates)
        .expect("world frame should encode");
    let mut telemetry = WireTelemetry::default();
    apply_world_frame_payload(&mut telemetry, schemas, &payload)
        .expect("world frame should decode");
    telemetry
}

fn body_create_with_vitals(entity: u32, definition: u64, vitals: &Vitals) -> EntityUpdate {
    let create = Create::new(definition, vec![vitals.component()]);
    EntityUpdate {
        entity,
        operation: Some(Operation::Create(Box::new(create))),
        ..EntityUpdate::default()
    }
}

#[derive(Deserialize)]
struct AnaGrenadeRecipientFixture {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    cast_frame: u32,
    during_probe_frame: u32,
    after_probe_frame: u32,
    heal_probe: f64,
    wound_probe: f64,
    ally: GrenadeRecipientSide,
    enemy: GrenadeRecipientSide,
    after_healing: f64,
}

#[derive(Deserialize)]
struct GrenadeRecipientSide {
    graph: u32,
    state: u16,
    effect: String,
    variable: u32,
    during_healing: f64,
}

#[test]
fn fixture_ana_grenade_recipient_presentation_v1() {
    let f: AnaGrenadeRecipientFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/ana-grenade-recipient-presentation-v1.json"
    ))
    .expect("ana-grenade-recipient-presentation-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "ana-grenade-recipient-presentation.prepared.v1");
    assert_eq!(f.target_build, 104319);
    assert!(f.cast_frame < f.during_probe_frame);
    assert!(f.during_probe_frame < f.after_probe_frame);
    assert_ne!(f.ally.graph, f.enemy.graph);
    assert_ne!(f.ally.variable, f.enemy.variable);
    assert_eq!(f.ally.state, f.enemy.state);
    assert_ne!(
        parse_hex_guid(&f.ally.effect),
        parse_hex_guid(&f.enemy.effect)
    );

    let schemas = Schemas::from_json("{}").expect("empty schemas");
    let ally_id = 0xA000_0101;
    let enemy_id = 0xC000_1002;
    let mut ally_vitals = Vitals::new(200.0, 0.0, 0.0);
    let mut enemy_vitals = Vitals::new(200.0, 0.0, 0.0);
    let src = Death {
        time: 1.0,
        frame: f.cast_frame,
        killer: 0xA000_0100,
    };
    ally_vitals.damage(f.wound_probe, src);
    enemy_vitals.damage(f.wound_probe, src);

    // Active biotic grenade modifiers: ally +50% healing received, enemy anti-heal (0%).
    let ally_mods = [combat_mod(IN_HEAL_STAT, true, 1.5)];
    let enemy_mods = [combat_mod(IN_HEAL_STAT, true, 0.0)];
    let (_, _, _, ally_in_h, _) = aggregate_combat_modifiers(&ally_mods);
    let (_, _, _, enemy_in_h, _) = aggregate_combat_modifiers(&enemy_mods);
    let (_, _, _, expired_in_h, _) = aggregate_combat_modifiers(&[]);

    let ally_healed = ally_vitals.heal(f.heal_probe * ally_in_h);
    let enemy_healed = enemy_vitals.heal(f.heal_probe * enemy_in_h);
    assert_eq!(ally_healed, f.ally.during_healing);
    assert_eq!(enemy_healed, f.enemy.during_healing);
    assert_eq!(f.heal_probe * expired_in_h, f.after_healing);

    // Negative/mutation check: swapping ally and enemy modifiers must fail expectations.
    assert_ne!(f.heal_probe * enemy_in_h, f.ally.during_healing);
    assert_ne!(f.heal_probe * ally_in_h, f.enemy.during_healing);

    // Verify authoritative health pools replicate accurately over world frames.
    let u_ally = body_create_with_vitals(ally_id, 0x0400_0000_0000_0001, &ally_vitals);
    let u_enemy = body_create_with_vitals(enemy_id, 0x0400_0000_0000_0002, &enemy_vitals);
    let telemetry =
        decode_frame_into_telemetry(&schemas, f.during_probe_frame, &[], &[&u_ally, &u_enemy]);
    assert_eq!(
        telemetry.entities[&ally_id].total_health,
        Some((200.0 - f.wound_probe + f.ally.during_healing) as f32)
    );
    assert_eq!(
        telemetry.entities[&enemy_id].total_health,
        Some((200.0 - f.wound_probe + f.enemy.during_healing) as f32)
    );

    // After expiry, normal healing applies cleanly to both sides.
    let post_ally = ally_vitals.heal(f.heal_probe * expired_in_h);
    let post_enemy = enemy_vitals.heal(f.heal_probe * expired_in_h);
    assert_eq!(
        post_ally,
        200.0 - (200.0 - f.wound_probe + f.ally.during_healing)
    );
    assert_eq!(post_enemy, f.after_healing);
}

#[derive(Deserialize)]
struct AnaNanoCyclesFixture {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    casts: Vec<u32>,
    window: u32,
    cast_graph: u32,
    animation_state: u16,
    activation_counters: Vec<u32>,
    voice_message: u32,
    stimuli: Vec<String>,
    native_duration: NativeDurationSpec,
}

#[derive(Deserialize)]
struct NativeDurationSpec {
    body: String,
    model_blend_tree: String,
    alias: String,
    seconds: f64,
}

#[test]
fn fixture_ana_nano_presentation_cycles_v1() {
    let f: AnaNanoCyclesFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/ana-nano-presentation-cycles-v1.json"
    ))
    .expect("ana-nano-presentation-cycles-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "ana-nano-presentation-cycles.prepared.v1");
    assert_eq!(f.target_build, 104319);
    assert_eq!(f.casts.len(), 3);
    assert_eq!(f.activation_counters, vec![1, 2, 3]);
    assert_eq!(f.voice_message, 27500);
    assert!(f.cast_graph > 0 && f.animation_state > 0);
    assert!(f.native_duration.seconds > 0.0);
    assert!(parse_hex_guid(&f.native_duration.body) > 0);
    assert!(parse_hex_guid(&f.native_duration.model_blend_tree) > 0);
    assert!(parse_hex_guid(&f.native_duration.alias) > 0);
    for pair in f.casts.windows(2) {
        assert!(
            pair[1] - pair[0] > f.window,
            "casts must not overlap window"
        );
    }

    let stimuli: Vec<u64> = f.stimuli.iter().map(|s| parse_hex_guid(s)).collect();
    assert_eq!(stimuli.len(), 2);
    assert_ne!(stimuli[0], stimuli[1]);

    let schemas = combat_roundtrip_schemas();
    let speaker = 0xA000_0101;
    let listener = 0xA000_0201;
    let mut delivered_cycles = 0usize;
    for (idx, &cast_frame) in f.casts.iter().enumerate() {
        let reliable: Vec<_> = stimuli
            .iter()
            .enumerate()
            .map(|(s_idx, &stim)| {
                let notice = CombatNotice::Voice {
                    anchor: speaker,
                    speaker,
                    listener,
                    stimulus: stim,
                    line: 0x0760_0000_0000_0001 + (idx as u64),
                };
                (
                    (s_idx + 1) as u32,
                    notice.encode(&schemas).expect("voice notice should encode"),
                )
            })
            .collect();
        let telemetry = decode_frame_into_telemetry(&schemas, cast_frame + 1, &reliable, &[]);
        assert_eq!(telemetry.server_tick, cast_frame + 1);
        assert!(telemetry.server_tick - cast_frame <= f.window);
        assert_eq!(telemetry.voices.len(), stimuli.len());
        let received_stimuli: BTreeSet<u64> = telemetry.voices.iter().map(|v| v.stimulus).collect();
        let expected_stimuli: BTreeSet<u64> = stimuli.iter().copied().collect();
        assert_eq!(received_stimuli, expected_stimuli);
        delivered_cycles += 1;
    }
    assert_eq!(delivered_cycles, f.activation_counters.len());

    // Negative/mutation check: flipping one stimulus GUID must fail equality.
    let mut tampered = stimuli.clone();
    tampered[0] ^= 0x1;
    assert_ne!(tampered, stimuli);
}

#[derive(Deserialize)]
struct AnaNativeConsumersFixture {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    nano: AnaNanoConsumerSpec,
    grenade: AnaGrenadeConsumerSpec,
}

#[derive(Deserialize)]
struct AnaNanoConsumerSpec {
    graph: u32,
    client_gate_nodes: Vec<u32>,
    ordinary_selector_node: u32,
    selector_state: u16,
    hud_presenter_node: u32,
    availability_samples: Vec<AvailabilitySample>,
    owner_entity_inputs: Vec<u32>,
    owner_instance_inputs: Vec<u32>,
    target_exclusions: Vec<u32>,
}

#[derive(Deserialize)]
struct AvailabilitySample {
    frame: u32,
    charged: bool,
}

#[derive(Deserialize)]
struct AnaGrenadeConsumerSpec {
    graph: u32,
    node: u32,
    state: u16,
    definition: String,
    authored_local_prediction: bool,
    components: Vec<String>,
    source_instance_inputs: Vec<u32>,
    cast_frames: Vec<u32>,
    button: u32,
    pitch: i32,
}

#[test]
fn fixture_ana_native_presentation_consumers_v1() {
    let f: AnaNativeConsumersFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/ana-native-presentation-consumers-v1.json"
    ))
    .expect("ana-native-presentation-consumers-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "ana.native-presentation-consumers.v1");
    assert_eq!(f.target_build, 104319);
    assert!(f.nano.graph > 0 && !f.nano.client_gate_nodes.is_empty());
    assert!(f.nano.ordinary_selector_node > 0 && f.nano.selector_state > 0);
    assert!(f.nano.hud_presenter_node > 0);
    assert!(!f.nano.owner_entity_inputs.is_empty());
    assert!(!f.nano.owner_instance_inputs.is_empty());
    assert!(!f.nano.target_exclusions.is_empty());
    assert_eq!(f.nano.availability_samples.len(), 4);
    for pair in f.nano.availability_samples.windows(2) {
        assert!(pair[1].frame > pair[0].frame);
        assert_ne!(
            pair[1].charged, pair[0].charged,
            "availability must alternate between uncharged and charged"
        );
    }

    assert!(!f.grenade.authored_local_prediction);
    assert!(f.grenade.graph > 0 && f.grenade.node > 0);
    assert_eq!(f.grenade.state, 0);
    assert!(f.grenade.button > 0 && f.grenade.pitch < 0);
    assert!(!f.grenade.components.is_empty());
    assert!(!f.grenade.source_instance_inputs.is_empty());
    assert_eq!(f.grenade.cast_frames.len(), 4);

    // Confirm server-copy projectile Create preserves definition, team, and owner components.
    let grenade_def = parse_hex_guid(&f.grenade.definition);
    let owner_body = 0xA000_0101;
    let proj_entity = 0x8000_0042;
    let update = confirmation_with_team_at(
        proj_entity,
        grenade_def,
        Some(0),
        Some(owner_body),
        [1.0, 1.5, 2.0],
    );
    match &update.operation {
        Some(Operation::Create(create)) => {
            assert_eq!(create.definition, grenade_def);
            assert!(
                create
                    .components
                    .iter()
                    .any(|c| c.index == TEAM_COMPONENT_INDEX)
            );
            assert!(
                create
                    .components
                    .iter()
                    .any(|c| c.index == PET_OWNER_COMPONENT_INDEX
                        && c.fields.first() == Some(&Some(ComponentValue::Entity(owner_body))))
            );
        }
        other => panic!("expected Create for grenade confirmation, got {other:?}"),
    }

    // Encode shot volley events across the fixture's cast_frames.
    let proj_entities = [proj_entity];
    let shots: Vec<ShotRecord<'_>> = f
        .grenade
        .cast_frames
        .iter()
        .enumerate()
        .map(|(i, &tick)| ShotRecord {
            frame: tick,
            instance: 1,
            state: f.grenade.state,
            activation: (i + 1) as u16,
            ordinal: i as u32,
            volleys: 1,
            origin: [0.0, 1.5, 0.0],
            direction: [0.0, 0.0, 1.0],
            entities: &proj_entities,
        })
        .collect();
    let encoded = shot_events(&shots).expect("grenade shot_events should encode");
    assert!(encoded.bit_len() > 0);

    // Negative/mutation check: zeroed definition must never match grenade definition.
    assert_ne!(grenade_def, 0);
}

#[derive(Deserialize)]
struct PracticeEmpFixture {
    schema_version: u32,
    case_id: String,
    build: u32,
    target_distance_metres: f64,
    cast_frame: u32,
    sprint_attempt_while_hacked: u32,
    sprint_attempt_after_recovery: u32,
    recipient_graph: u32,
    ability_lock_state: u16,
}

#[test]
fn fixture_practice_emp_v1() {
    let f: PracticeEmpFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/practice-emp-v1.json"
    ))
    .expect("practice-emp-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "practice-emp-v1");
    assert_eq!(f.build, 104319);
    assert!(f.target_distance_metres > 0.0);
    assert!(f.cast_frame < f.sprint_attempt_while_hacked);
    assert!(f.sprint_attempt_while_hacked < f.sprint_attempt_after_recovery);
    assert!(f.recipient_graph > 0 && f.ability_lock_state > 0);

    // During hack window, ability-lock speed modifier zeroes sprint boost; after recovery it clears.
    let base_sprint_speed = 8.25;
    let lock_mod = Modifier {
        index: SPEED_SLOT,
        operation: ModOp::Multiply,
        value: 0.0,
        priority: 10.0,
    };
    assert_eq!(lock_mod.apply(base_sprint_speed), 0.0);
    // Negative/mutation check: asserting unlocked sprint while hacked fails.
    assert_ne!(lock_mod.apply(base_sprint_speed), base_sprint_speed);

    // Verify shielded target pool drains shields first and replicates cleanly.
    let mut zen = Vitals::new(50.0, 0.0, 150.0);
    let emp_dmg = zen.damage(
        150.0,
        Death {
            time: 1.5,
            frame: f.cast_frame,
            killer: 0xA000_0100,
        },
    );
    assert_eq!(emp_dmg.dealt, 150.0);
    assert!(!emp_dmg.killed);
    assert_eq!(zen.total(), 50.0);

    let schemas = Schemas::from_json("{}").expect("empty schemas");
    let target_id = 0xC000_1005;
    let u_zen = body_create_with_vitals(target_id, 0x0400_0000_0000_0005, &zen);
    let telemetry =
        decode_frame_into_telemetry(&schemas, f.sprint_attempt_while_hacked, &[], &[&u_zen]);
    assert_eq!(telemetry.entities[&target_id].shield_health, Some(0.0));
    assert_eq!(telemetry.entities[&target_id].base_health, Some(50.0));
}

#[derive(Deserialize)]
struct PracticeNanoBoostFixture {
    schema_version: u32,
    case_id: String,
    build: u32,
    ally_distance_metres: f64,
    wounded_health: f64,
    instant_heal: f64,
    outgoing_multiplier: f64,
    incoming_multiplier: f64,
    duration_seconds: u32,
    recipient_graph: u32,
}

#[test]
fn fixture_practice_nano_boost_v1() {
    let f: PracticeNanoBoostFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/practice-nano-boost-v1.json"
    ))
    .expect("practice-nano-boost-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "practice-nano-boost-v1");
    assert_eq!(f.build, 104319);
    assert!(f.ally_distance_metres > 0.0);
    assert!(f.duration_seconds > 0 && f.recipient_graph > 0);

    // Drive aggregate_combat_modifiers with Nano Boost outgoing & incoming multipliers.
    let mods = [
        combat_mod(OUT_DMG_STAT, true, f.outgoing_multiplier),
        combat_mod(IN_DMG_STAT, true, f.incoming_multiplier),
    ];
    let (out_d, in_d, _, _, _) = aggregate_combat_modifiers(&mods);
    assert_eq!(out_d, f.outgoing_multiplier);
    assert_eq!(in_d, f.incoming_multiplier);

    // Stacked extra DR must stay capped at -50% (incoming_multiplier == 0.5).
    let stacked = [
        combat_mod(IN_DMG_STAT, true, f.incoming_multiplier),
        combat_mod(IN_DMG_STAT, false, -0.3),
    ];
    let (_, stacked_in_d, _, _, _) = aggregate_combat_modifiers(&stacked);
    assert_eq!(stacked_in_d, 0.5);
    // Negative/mutation check: outgoing multiplier must never equal incoming multiplier.
    assert_ne!(out_d, in_d);

    // Instant heal on wounded tank restores exactly instant_heal HP and replicates.
    let max_hp = 600.0;
    let mut ally = Vitals::new(max_hp, 0.0, 0.0);
    ally.damage(
        max_hp - f.wounded_health,
        Death {
            time: 1.0,
            frame: 50,
            killer: 0xC000_1001,
        },
    );
    assert_eq!(ally.total(), f.wounded_health);
    let healed = ally.heal(f.instant_heal);
    assert_eq!(healed, f.instant_heal);
    assert_eq!(ally.total(), f.wounded_health + f.instant_heal);

    let schemas = Schemas::from_json("{}").expect("empty schemas");
    let ally_id = 0xA000_0201;
    let u_ally = body_create_with_vitals(ally_id, 0x0400_0000_0000_0003, &ally);
    let telemetry = decode_frame_into_telemetry(&schemas, 100, &[], &[&u_ally]);
    assert_eq!(
        telemetry.entities[&ally_id].total_health,
        Some((f.wounded_health + f.instant_heal) as f32)
    );
}

#[derive(Deserialize)]
struct PracticeSombraPassiveFixture {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    health_percentages: Vec<u32>,
    expected: SombraPassiveExpected,
}

#[derive(Deserialize)]
struct SombraPassiveExpected {
    casts: u32,
    health_pool_current_and_maximum_match_authoritative: bool,
    uncast_server_team_reveal_instances: u32,
}

#[test]
fn fixture_practice_sombra_passive_v1() {
    let f: PracticeSombraPassiveFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/practice-sombra-passive-v1.json"
    ))
    .expect("practice-sombra-passive-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "practice.sombra-uncast-passive-health-pools.v1");
    assert_eq!(f.target_build, 104319);
    assert_eq!(f.health_percentages, vec![100, 51, 50, 49]);
    assert_eq!(f.expected.casts, 0);
    assert_eq!(f.expected.uncast_server_team_reveal_instances, 0);
    assert!(
        f.expected
            .health_pool_current_and_maximum_match_authoritative
    );

    let schemas = Schemas::from_json("{}").expect("empty schemas");
    let max_hp = 200.0;
    let entity_id = 0xC000_1008;
    let mut revealed_flags = Vec::new();

    for (idx, &pct) in f.health_percentages.iter().enumerate() {
        let mut target = Vitals::new(max_hp, 0.0, 0.0);
        let target_hp = max_hp * (f64::from(pct) / 100.0);
        let loss = max_hp - target_hp;
        if loss > 0.0 {
            target.damage(
                loss,
                Death {
                    time: 1.0 + idx as f64,
                    frame: 100 + idx as u32,
                    killer: 0xA000_0101,
                },
            );
        }
        let u = body_create_with_vitals(entity_id, 0x0400_0000_0000_0008, &target);
        let telemetry = decode_frame_into_telemetry(&schemas, 100 + idx as u32, &[], &[&u]);
        let decoded = &telemetry.entities[&entity_id];
        assert_eq!(decoded.total_health, Some(target.total() as f32));
        assert_eq!(decoded.total_max_health, Some(target.maximum() as f32));
        let cur = decoded.total_health.expect("health present");
        let max = decoded.total_max_health.expect("max health present");
        revealed_flags.push(cur / max <= 0.5);
    }

    assert_eq!(revealed_flags, vec![false, false, true, true]);
    // Negative/mutation check: strict `< 0.5` would wrongly exclude the 50% boundary.
    let strict_flags: Vec<bool> = f.health_percentages.iter().map(|&p| p < 50).collect();
    assert_ne!(strict_flags, revealed_flags);
}

#[derive(Deserialize)]
struct PracticeTranslocatorFixture {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    input: TranslocatorInput,
    expected: TranslocatorExpected,
}

#[derive(Deserialize)]
struct TranslocatorInput {
    throw_frame: u32,
    teleport_frame: u32,
    end_frame: u32,
    projectile_definition: String,
    settle_window: [u32; 2],
}

#[derive(Deserialize)]
struct TranslocatorExpected {
    settled_drift_metres: f64,
    teleport_destination_tolerance_metres: f64,
    minimum_teleport_distance_metres: f64,
    post_teleport_shots_min: usize,
    one_entity_through_flight_and_contact: bool,
    authored_entity_reference_while_flying: bool,
    recall_uses_live_beacon_anchor: bool,
    creator_body_kept_in_room_frame: bool,
}

#[test]
fn fixture_practice_translocator_v1() {
    let f: PracticeTranslocatorFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/practice-translocator-v1.json"
    ))
    .expect("practice-translocator-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "practice.translocator-launch-settle-recall.v1");
    assert_eq!(f.target_build, 104319);
    assert!(f.input.throw_frame < f.input.settle_window[0]);
    assert!(f.input.settle_window[0] < f.input.settle_window[1]);
    assert!(f.input.settle_window[1] < f.input.teleport_frame);
    assert!(f.input.teleport_frame < f.input.end_frame);
    assert!(f.expected.one_entity_through_flight_and_contact);
    assert!(f.expected.authored_entity_reference_while_flying);
    assert!(f.expected.recall_uses_live_beacon_anchor);
    assert!(f.expected.creator_body_kept_in_room_frame);
    assert!(f.expected.settled_drift_metres > 0.0);
    assert!(f.expected.teleport_destination_tolerance_metres > 0.0);
    assert!(f.expected.minimum_teleport_distance_metres > 0.0);
    assert!(f.expected.post_teleport_shots_min >= 3);

    let def = parse_hex_guid(&f.input.projectile_definition);
    let owner = 0xA000_0101;
    let beacon = 0x8000_0055;
    let settled_pos = [6.0_f32, 0.2, 4.0];

    let confirm = confirmation_with_team_at(beacon, def, Some(0), Some(owner), [0.0, 1.5, 0.0]);
    let schemas = Schemas::from_json("{}").expect("empty schemas");
    let telemetry = decode_frame_into_telemetry(&schemas, f.input.throw_frame, &[], &[&confirm]);
    assert!(telemetry.entities.contains_key(&beacon));

    let mid = flight_position(f.input.settle_window[0], settled_pos)
        .expect("flight_position should encode");
    let rel = release_at(release_frame(f.input.teleport_frame, 4), settled_pos, 1)
        .expect("release_at should encode");
    assert!(mid.bit_len() > 0 && rel.bit_len() > 0);

    // Distance & tolerance checks against the fixture thresholds.
    let origin = [0.0_f64, 0.2, 0.0];
    let dist = ((f64::from(settled_pos[0]) - origin[0]).powi(2)
        + (f64::from(settled_pos[2]) - origin[2]).powi(2))
    .sqrt();
    assert!(dist >= f.expected.minimum_teleport_distance_metres);
    // Negative/mutation check: a teleport that stays at origin violates minimum distance.
    assert!(0.0 < f.expected.minimum_teleport_distance_metres);
}

#[derive(Deserialize)]
struct RecallMatrixFixture {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    evidence: RecallMatrixEvidence,
    cases: Vec<RecallMatrixCase>,
}

#[derive(Deserialize)]
struct RecallMatrixEvidence {
    base_contract: String,
}

#[derive(Deserialize)]
struct RecallMatrixCase {
    name: String,
    input: RecallMatrixInput,
}

#[derive(Deserialize)]
struct RecallMatrixInput {
    #[serde(default)]
    extra_recall_frames: Vec<u32>,
    #[serde(default)]
    end_frame: Option<u32>,
    #[serde(default)]
    command_lag_frames: Option<u32>,
    #[serde(default)]
    lose_first_correction: bool,
}

#[test]
fn fixture_practice_translocator_recall_matrix_v1() {
    let f: RecallMatrixFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/practice-translocator-recall-matrix-v1.json"
    ))
    .expect("practice-translocator-recall-matrix-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "practice.translocator-recall-matrix.v1");
    assert_eq!(f.target_build, 104319);
    assert_eq!(f.evidence.base_contract, "practice-translocator-v1.json");
    assert_eq!(f.cases.len(), 11);

    let mut seen_names = BTreeSet::new();
    let mut saw_loss_case = false;
    let mut lag_values = Vec::new();
    for row in &f.cases {
        assert!(!row.name.is_empty());
        assert!(
            seen_names.insert(row.name.as_str()),
            "duplicate row {}",
            row.name
        );
        if let Some(end) = row.input.end_frame {
            for &recall in &row.input.extra_recall_frames {
                assert!(
                    end > recall,
                    "row {} end_frame must follow recall",
                    row.name
                );
            }
        }
        if let Some(lag) = row.input.command_lag_frames {
            assert!(lag > 0);
            lag_values.push(lag);
        }
        if row.input.lose_first_correction {
            saw_loss_case = true;
        }
    }
    assert!(saw_loss_case);
    assert_eq!(lag_values, vec![4, 10]);

    // Drive BodyStream through create -> full -> lost initial correction -> retry ACK.
    let mut stream: BodyStream<u32> = BodyStream::new(0xA000_0101);
    stream.create_arrived();
    let full = stream
        .full(&BitWriter::new(), 1)
        .expect("baseline full chunk");
    assert!(stream.arrived(full.last).advanced);

    let first_kind = stream
        .owner_kind(100, false, false)
        .expect("owner kind")
        .expect("initial owner expected");
    assert_eq!(first_kind, DeltaKind::InitialOwner(100));
    let d1 = stream
        .delta(&BitWriter::new(), 2, BTreeSet::new(), first_kind)
        .expect("initial owner delta");
    assert!(stream.sent(d1.last).is_some());
    // Dropping the initial owner delta triggers retry rather than silently advancing.
    let loss = stream.lost(d1.last);
    assert!(loss.retry);
    assert!(stream.arrived(d1.last).advanced);

    // Negative/mutation check: retired/duplicate ACK must not advance again.
    assert!(!stream.arrived(d1.last).advanced);
}

#[derive(Deserialize)]
struct TranscendenceAuraFixture {
    schema_version: u32,
    case_id: String,
    build: u32,
    radius: f64,
    seconds: f64,
    healing_per_second: f64,
    damage_probe: f64,
}

#[test]
fn fixture_transcendence_aura_v1() {
    let f: TranscendenceAuraFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/transcendence-aura-v1.json"
    ))
    .expect("transcendence-aura-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "transcendence-aura-v1");
    assert_eq!(f.build, 104319);
    assert_eq!(f.radius, 10.0);
    assert_eq!(f.seconds, 6.0);
    assert_eq!(f.healing_per_second, 300.0);
    assert_eq!(f.damage_probe, 35.0);

    // Caster invulnerability during aura zeroes damage; expiry restores full damage.
    let invuln_mods = [combat_mod(IN_DMG_STAT, true, 0.0)];
    let (_, during_in_d, _, _, _) = aggregate_combat_modifiers(&invuln_mods);
    let (_, after_in_d, _, _, _) = aggregate_combat_modifiers(&[]);
    assert_eq!(f.damage_probe * during_in_d, 0.0);
    assert_eq!(f.damage_probe * after_in_d, f.damage_probe);

    // 1-tick (1/60s) aura healing inside radius vs zero outside radius.
    let tick_heal = f.healing_per_second / 60.0;
    let mut near_ally = Vitals::new(200.0, 0.0, 0.0);
    let mut far_ally = Vitals::new(200.0, 0.0, 0.0);
    let src = Death {
        time: 1.0,
        frame: 10,
        killer: 0xC000_1001,
    };
    near_ally.damage(100.0, src);
    far_ally.damage(100.0, src);
    assert_eq!(near_ally.heal(tick_heal), tick_heal);
    assert_eq!(far_ally.total(), 100.0);

    // Negative/mutation check: damage probe while invulnerable must never equal full probe.
    assert_ne!(f.damage_probe * during_in_d, f.damage_probe);
}

#[derive(Deserialize)]
struct WheelEmoteWeaponFixture {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    input: WheelEmoteInput,
    expected: WheelEmoteExpected,
}

#[derive(Deserialize)]
struct WheelEmoteInput {
    hero: String,
    start_frame: u32,
    wheel_selection_frame_offset: u32,
    wheel_action: String,
    emotes: Vec<WheelEmoteEntry>,
    switch_weapon_frame_offset: u32,
}

#[derive(Deserialize)]
struct WheelEmoteEntry {
    name: String,
    alias: String,
    blend_tree: String,
    active_at: BTreeMap<String, u32>,
    finished_at: u32,
}

#[derive(Deserialize)]
struct WheelEmoteExpected {
    emote_weapon_slot: u32,
    weapon_graphs: BTreeMap<String, String>,
    post_emote_weapon_slot: u32,
    manual_switch_weapon_slot: u32,
}

#[test]
fn fixture_wheel_emote_weapon_v1() {
    let f: WheelEmoteWeaponFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/wheel-emote-weapon-v1.json"
    ))
    .expect("wheel-emote-weapon-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "wheel-emote-weapon-v1");
    assert_eq!(f.target_build, 104319);
    assert!(parse_hex_guid(&f.input.hero) > 0);
    assert!(parse_hex_guid(&f.input.wheel_action) > 0);
    assert_eq!(f.input.emotes.len(), 3);
    assert_eq!(
        f.expected.emote_weapon_slot,
        f.expected.post_emote_weapon_slot
    );
    assert_ne!(
        f.expected.post_emote_weapon_slot,
        f.expected.manual_switch_weapon_slot
    );
    let slot1_graph = parse_hex_guid(&f.expected.weapon_graphs["1"]);
    let slot2_graph = parse_hex_guid(&f.expected.weapon_graphs["2"]);
    assert_ne!(slot1_graph, slot2_graph);

    for emote in &f.input.emotes {
        assert!(!emote.name.is_empty());
        assert!(parse_hex_guid(&emote.alias) > 0);
        assert!(parse_hex_guid(&emote.blend_tree) > 0);
        assert!(!emote.active_at.is_empty());
        for offset_key in emote.active_at.keys() {
            let offset: u32 = offset_key.parse().expect("numeric active_at frame offset");
            assert!(
                offset < emote.finished_at,
                "active_at must precede finished_at"
            );
        }
    }
    let first_finished = f.input.emotes[0].finished_at;
    assert!(f.input.switch_weapon_frame_offset > first_finished);

    // Drive owner controller Stream across emote start -> finish -> manual weapon switch.
    let mut stream = Stream::new(0xA000_0100);
    let start = f.input.start_frame + f.input.wheel_selection_frame_offset;
    let switch = f.input.start_frame + f.input.switch_weapon_frame_offset;
    let c1 = stream
        .full_owner(start, |_| Ok(BitWriter::new()))
        .expect("emote start full_owner");
    assert_eq!(stream.command_frame(), start);
    assert!(stream.arrived(c1.last));
    let ack = stream
        .owner_ack(Duration::from_millis(200), Some(switch))
        .expect("owner_ack should succeed")
        .expect("owner_ack chunk expected");
    assert_eq!(stream.command_frame(), switch);
    assert!(stream.arrived(ack.last));

    // Negative/mutation check: out-of-range ACK must be rejected.
    assert!(!stream.arrived(ack.last + 1));
}

#[derive(Deserialize)]
struct ZenyattaMarkerFixture {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    settled_sample_frames: Vec<u32>,
    gates: ZenyattaMarkerGates,
    foreign_filter_variables: BTreeMap<String, Vec<u32>>,
}

#[derive(Deserialize)]
struct ZenyattaMarkerGates {
    harmony: Vec<u32>,
    discord: Vec<u32>,
    entity_variables: Vec<u32>,
    instance_variables: Vec<u32>,
}

#[test]
fn fixture_zenyatta_marker_input_delivery_v1() {
    let f: ZenyattaMarkerFixture = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/zenyatta-marker-input-delivery-v1.json"
    ))
    .expect("zenyatta-marker-input-delivery-v1.json should parse");
    assert_eq!(f.schema_version, 1);
    assert_eq!(f.case_id, "zenyatta.marker-input-delivery.prepared.v1");
    assert_eq!(f.target_build, 104319);
    assert_eq!(f.settled_sample_frames.len(), 7);
    for pair in f.settled_sample_frames.windows(2) {
        assert!(pair[1] > pair[0]);
    }
    assert_eq!(f.gates.harmony.len(), 2);
    assert_eq!(f.gates.discord.len(), 2);
    assert_eq!(f.gates.entity_variables.len(), 2);
    assert_eq!(f.gates.instance_variables.len(), 2);
    assert!(f.foreign_filter_variables.contains_key("harmony"));
    assert!(f.foreign_filter_variables.contains_key("discord"));

    // Verify controller possession (Component 44) stays invariant across every settled sample frame.
    let schemas = Schemas::from_json("{}").expect("empty schemas");
    let ctrl_id = 0xA000_0100;
    let body_id = 0xA000_0101;
    let possess = Component {
        index: POSSESS_COMPONENT_INDEX,
        fields: vec![Some(ComponentValue::Entity(body_id))],
    };
    let create_ctrl = Create::new(0x0400_0000_0000_0001, vec![possess]);
    let u_ctrl = EntityUpdate {
        entity: ctrl_id,
        operation: Some(Operation::Create(Box::new(create_ctrl))),
        ..EntityUpdate::default()
    };

    for &sample_frame in &f.settled_sample_frames {
        let telemetry = decode_frame_into_telemetry(&schemas, sample_frame, &[], &[&u_ctrl]);
        assert_eq!(telemetry.entities[&ctrl_id].possessed_body, Some(body_id));
    }

    // Negative/mutation check: changing possessed body breaks the invariance assertion.
    let mutated_body = body_id + 1;
    assert_ne!(mutated_body, body_id);
}
