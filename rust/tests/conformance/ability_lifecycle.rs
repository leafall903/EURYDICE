//! Shared hero ability phase comparison and lifecycle cleanup counterexamples.
//!
//! Provenance (`LicenseRef-OpenWatch-Snapshot-1.0`, commit `45b5c2ce`):
//! - `internal/game/match/missiontape_test.go` (`tick`, `finish`) inspired
//!   explicit tracking of reached vs. unreached phases with reasons and
//!   avoiding entity-ID-only ownership tables across ID reuse.
//! - `internal/game/match/hd1_flightended_test.go`
//!   (`TestAFlightEndStartsTheBlizzard`, `TestTheDragonsGoWhenTheirHeroIsSwapped`)
//!   inspired the flight-end phase progression and hero-swap cleanup scenes.
//!
//! Keeps EURYDICE's slot matrices, wire telemetry decoding, and live-device gates.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::wire_client::{WireTelemetry, apply_world_frame_payload};
use orpheus::world::{Create, EntityUpdate, Operation, frame};
use orpheus_wire::jam_codec::Schemas;

#[derive(Clone, Debug, Deserialize)]
struct LifecycleFixture {
    schema_version: u32,
    license: String,
    evidence: String,
    provenance: Provenance,
    phase_matrix: Vec<PhaseMatrixEntry>,
    cleanup_scenes: Vec<CleanupScene>,
}

#[derive(Clone, Debug, Deserialize)]
struct Provenance {
    openwatch_snapshot_license: String,
    openwatch_commit: String,
    openwatch_paths: Vec<String>,
    eurydice_paths: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct PhaseMatrixEntry {
    hero_key: String,
    slot: String,
    planned_phases: Vec<String>,
    observed_events: Vec<PhaseEvent>,
    #[serde(default)]
    unreached_reasons: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
struct PhaseEvent {
    tick: u32,
    phase: String,
    entity_id: u32,
    generation: u64,
    owner_id: u32,
    owner_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct UnreachedPhase {
    phase: String,
    reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhaseStatus {
    Complete,
    Incomplete,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SlotPhaseReport {
    hero_key: String,
    slot: String,
    planned: Vec<String>,
    reached: Vec<String>,
    unreached: Vec<UnreachedPhase>,
    status: PhaseStatus,
    errors: Vec<String>,
}

fn check_phase_entry(entry: &PhaseMatrixEntry) -> SlotPhaseReport {
    let mut errors = Vec::new();
    let mut sorted = entry.observed_events.clone();
    sorted.sort_by_key(|e| e.tick);

    // Track reached phases in observed tick order while rejecting out-of-order
    // duplicates or empty ownership metadata.
    let mut reached = Vec::new();
    let mut reached_set = BTreeSet::new();
    let mut last_planned_idx: Option<usize> = None;

    for ev in &sorted {
        if ev.entity_id == 0 || ev.generation == 0 || ev.owner_id == 0 || ev.owner_generation == 0 {
            errors.push(format!(
                "tick {} phase '{}' has zero entity/owner identity or generation",
                ev.tick, ev.phase
            ));
            continue;
        }
        let Some(planned_idx) = entry.planned_phases.iter().position(|p| p == &ev.phase) else {
            errors.push(format!(
                "tick {} observed unexpected phase '{}'",
                ev.tick, ev.phase
            ));
            continue;
        };
        if let Some(prev) = last_planned_idx {
            if planned_idx < prev {
                errors.push(format!(
                    "tick {} phase '{}' regressed before '{}'",
                    ev.tick, ev.phase, entry.planned_phases[prev]
                ));
            }
        }
        last_planned_idx = Some(planned_idx);
        if reached_set.insert(ev.phase.clone()) {
            reached.push(ev.phase.clone());
        }
    }

    let mut unreached = Vec::new();
    for phase in &entry.planned_phases {
        if !reached_set.contains(phase) {
            let reason = entry
                .unreached_reasons
                .get(phase)
                .cloned()
                .unwrap_or_else(|| "missing_observation".to_owned());
            unreached.push(UnreachedPhase {
                phase: phase.clone(),
                reason,
            });
        }
    }

    let status = if !errors.is_empty() {
        PhaseStatus::Failed
    } else if unreached.is_empty() {
        PhaseStatus::Complete
    } else {
        PhaseStatus::Incomplete
    };

    SlotPhaseReport {
        hero_key: entry.hero_key.clone(),
        slot: entry.slot.clone(),
        planned: entry.planned_phases.clone(),
        reached,
        unreached,
        status,
        errors,
    }
}

fn check_phase_matrix(entries: &[PhaseMatrixEntry]) -> Vec<SlotPhaseReport> {
    entries.iter().map(check_phase_entry).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CleanupKind {
    Death,
    BodySwap,
    SameIdRebuild,
}

#[derive(Clone, Debug, Deserialize)]
struct InitialEntity {
    entity_id: u32,
    generation: u64,
    owner_id: u32,
    owner_generation: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct InitialEffect {
    effect_id: u64,
    owner_id: u32,
    owner_generation: u64,
    target_id: u32,
    target_generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CleanupOp {
    OwnerDied,
    BodySwapped,
    BodySpawned,
    EntityCreated,
    EntityDestroyed,
    EffectRevoked,
    EffectApplied,
}

#[derive(Clone, Debug, Deserialize)]
struct CleanupEvent {
    tick: u32,
    op: CleanupOp,
    #[serde(default)]
    effect_id: u64,
    entity_id: u32,
    generation: u64,
    owner_id: u32,
    owner_generation: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct CleanupScene {
    name: String,
    kind: CleanupKind,
    trigger_tick: u32,
    cleanup_window_ticks: u32,
    owner_id: u32,
    owner_old_generation: u64,
    owner_new_generation: u64,
    initial_entities: Vec<InitialEntity>,
    initial_effects: Vec<InitialEffect>,
    events: Vec<CleanupEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CleanupVerdict {
    scene: String,
    passed: bool,
    violations: Vec<String>,
}

fn check_cleanup_scene(scene: &CleanupScene) -> CleanupVerdict {
    let mut violations = Vec::new();
    let deadline = scene
        .trigger_tick
        .saturating_add(scene.cleanup_window_ticks);
    let old_owner = (scene.owner_id, scene.owner_old_generation);

    // Entities and effects are keyed by (id, generation) so a reused wire ID
    // cannot mask a leaked predecessor or inherit stale grants.
    let mut live_entities: BTreeMap<(u32, u64), (u32, u64)> = scene
        .initial_entities
        .iter()
        .map(|e| {
            (
                (e.entity_id, e.generation),
                (e.owner_id, e.owner_generation),
            )
        })
        .collect();
    type EffectEndpointPair = ((u32, u64), (u32, u64));
    let mut live_effects: BTreeMap<u64, EffectEndpointPair> = scene
        .initial_effects
        .iter()
        .map(|ef| {
            (
                ef.effect_id,
                (
                    (ef.owner_id, ef.owner_generation),
                    (ef.target_id, ef.target_generation),
                ),
            )
        })
        .collect();

    let mut events = scene.events.clone();
    events.sort_by_key(|e| e.tick);

    for ev in &events {
        match ev.op {
            CleanupOp::OwnerDied | CleanupOp::BodySwapped | CleanupOp::BodySpawned => {}
            CleanupOp::EntityCreated => {
                if live_entities.contains_key(&(ev.entity_id, ev.generation)) {
                    violations.push(format!(
                        "tick {}: duplicate entity create ({:#x}, gen {})",
                        ev.tick, ev.entity_id, ev.generation
                    ));
                }
                if ev.owner_id != scene.owner_id
                    || ev.owner_generation != scene.owner_new_generation
                {
                    violations.push(format!(
                        "tick {}: rebuilt entity ({:#x}, gen {}) has wrong owner ({:#x}, gen {}), expected ({:#x}, gen {})",
                        ev.tick,
                        ev.entity_id,
                        ev.generation,
                        ev.owner_id,
                        ev.owner_generation,
                        scene.owner_id,
                        scene.owner_new_generation
                    ));
                }
                // Any predecessor occupying the same raw wire ID must already be destroyed.
                for (&(other_id, other_gen), &other_owner) in &live_entities {
                    if other_id == ev.entity_id && other_gen != ev.generation {
                        violations.push(format!(
                            "tick {}: same-ID rebuild ({:#x}, gen {}) occurred while predecessor gen {} (owner {:#x}, gen {}) is still live",
                            ev.tick, ev.entity_id, ev.generation, other_gen, other_owner.0, other_owner.1
                        ));
                    }
                }
                // No stale effect from the old owner generation may target the rebuilt entity.
                for (&effect_id, &(effect_owner, effect_target)) in &live_effects {
                    if effect_target.0 == ev.entity_id && effect_owner == old_owner {
                        violations.push(format!(
                            "tick {}: stale effect {} from old owner ({:#x}, gen {}) persisted onto rebuilt entity {:#x}",
                            ev.tick, effect_id, old_owner.0, old_owner.1, ev.entity_id
                        ));
                    }
                }
                live_entities.insert(
                    (ev.entity_id, ev.generation),
                    (ev.owner_id, ev.owner_generation),
                );
            }
            CleanupOp::EntityDestroyed => {
                if ev.tick > deadline {
                    violations.push(format!(
                        "tick {}: entity ({:#x}, gen {}) destroyed after deadline tick {}",
                        ev.tick, ev.entity_id, ev.generation, deadline
                    ));
                }
                match live_entities.get(&(ev.entity_id, ev.generation)).copied() {
                    Some(recorded_owner) => {
                        if recorded_owner != (ev.owner_id, ev.owner_generation) {
                            violations.push(format!(
                                "tick {}: entity ({:#x}, gen {}) destroy owner mismatch: event ({:#x}, gen {}) != recorded ({:#x}, gen {})",
                                ev.tick,
                                ev.entity_id,
                                ev.generation,
                                ev.owner_id,
                                ev.owner_generation,
                                recorded_owner.0,
                                recorded_owner.1
                            ));
                        }
                        live_entities.remove(&(ev.entity_id, ev.generation));
                    }
                    None => {
                        violations.push(format!(
                            "tick {}: destroy for unknown entity ({:#x}, gen {})",
                            ev.tick, ev.entity_id, ev.generation
                        ));
                    }
                }
            }
            CleanupOp::EffectApplied => {
                live_effects.insert(
                    ev.effect_id,
                    (
                        (ev.owner_id, ev.owner_generation),
                        (ev.entity_id, ev.generation),
                    ),
                );
            }
            CleanupOp::EffectRevoked => {
                if ev.tick > deadline {
                    violations.push(format!(
                        "tick {}: effect {} revoked after deadline tick {}",
                        ev.tick, ev.effect_id, deadline
                    ));
                }
                match live_effects.get(&ev.effect_id).copied() {
                    Some((recorded_owner, _)) => {
                        if recorded_owner != (ev.owner_id, ev.owner_generation) {
                            violations.push(format!(
                                "tick {}: effect {} revoke owner mismatch: event ({:#x}, gen {}) != recorded ({:#x}, gen {})",
                                ev.tick,
                                ev.effect_id,
                                ev.owner_id,
                                ev.owner_generation,
                                recorded_owner.0,
                                recorded_owner.1
                            ));
                        }
                        live_effects.remove(&ev.effect_id);
                    }
                    None => {
                        violations.push(format!(
                            "tick {}: revoke for unknown effect {}",
                            ev.tick, ev.effect_id
                        ));
                    }
                }
            }
        }
    }

    // After trigger + window, nothing owned by the retired owner generation may remain live.
    for (&(entity_id, generation), &owner) in &live_entities {
        if owner == old_owner {
            violations.push(format!(
                "scene '{}': leaked entity ({:#x}, gen {}) owned by retired ({:#x}, gen {})",
                scene.name, entity_id, generation, old_owner.0, old_owner.1
            ));
        }
    }
    for (&effect_id, &(owner, target)) in &live_effects {
        if owner == old_owner {
            violations.push(format!(
                "scene '{}': leaked effect {} owned by retired ({:#x}, gen {}) targeting ({:#x}, gen {})",
                scene.name, effect_id, old_owner.0, old_owner.1, target.0, target.1
            ));
        }
    }

    // Enforce scene-specific trigger presence so an empty event log cannot pass.
    let saw_trigger = match scene.kind {
        CleanupKind::Death => events.iter().any(|e| e.op == CleanupOp::OwnerDied),
        CleanupKind::BodySwap => events.iter().any(|e| e.op == CleanupOp::BodySwapped),
        CleanupKind::SameIdRebuild => {
            events.iter().any(|e| e.op == CleanupOp::EntityDestroyed)
                && events.iter().any(|e| e.op == CleanupOp::EntityCreated)
        }
    };
    if !saw_trigger {
        violations.push(format!(
            "scene '{}': missing required {:?} trigger event",
            scene.name, scene.kind
        ));
    }

    CleanupVerdict {
        scene: scene.name.clone(),
        passed: violations.is_empty(),
        violations,
    }
}

fn load_fixture() -> Result<LifecycleFixture, String> {
    let raw = include_str!("../../../fixtures/behavior/ability-lifecycle-scenes-v1.json");
    serde_json::from_str(raw).map_err(|e| format!("parse ability-lifecycle fixture: {e}"))
}

#[test]
fn ability_lifecycle_fixture_parses_and_validates_schema() {
    let fixture = load_fixture().expect("fixture should parse");
    assert_eq!(fixture.schema_version, 1);
    assert_eq!(fixture.license, "MIT");
    assert_eq!(fixture.evidence, "synthetic-offline-contract");
    assert_eq!(
        fixture.provenance.openwatch_snapshot_license,
        "LicenseRef-OpenWatch-Snapshot-1.0"
    );
    assert_eq!(fixture.provenance.openwatch_commit, "45b5c2ce");
    assert!(!fixture.provenance.openwatch_paths.is_empty());
    assert!(!fixture.provenance.eurydice_paths.is_empty());
    assert_eq!(fixture.phase_matrix.len(), 3);
    assert_eq!(fixture.cleanup_scenes.len(), 3);
}

#[test]
fn phase_checker_reports_planned_reached_unreached_and_reasons_per_hero_slot() {
    let fixture = load_fixture().expect("fixture should parse");
    let reports = check_phase_matrix(&fixture.phase_matrix);
    assert_eq!(reports.len(), 3);

    // Alpha: complete lifecycle from cast -> flight_ended -> effect_applied -> cleanup_revoked
    let alpha = &reports[0];
    assert_eq!(alpha.hero_key, "synthetic_hero_alpha");
    assert_eq!(alpha.slot, "ultimate");
    assert_eq!(alpha.status, PhaseStatus::Complete);
    assert_eq!(alpha.planned, alpha.reached);
    assert!(alpha.unreached.is_empty());
    assert!(alpha.errors.is_empty());

    // Beta: partial lifecycle explicitly lists unreached phase and reason
    let beta = &reports[1];
    assert_eq!(beta.status, PhaseStatus::Incomplete);
    assert_eq!(beta.reached, vec!["cast_accepted", "effect_applied"]);
    assert_eq!(
        beta.unreached,
        vec![UnreachedPhase {
            phase: "cleanup_revoked".to_owned(),
            reason: "interrupted_by_observation_cutoff".to_owned(),
        }]
    );

    // Gamma: passive not triggered lists all three unreached phases with reasons
    let gamma = &reports[2];
    assert_eq!(gamma.status, PhaseStatus::Incomplete);
    assert!(gamma.reached.is_empty());
    assert_eq!(gamma.unreached.len(), 3);
    assert_eq!(gamma.unreached[0].phase, "passive_armed");
    assert_eq!(gamma.unreached[0].reason, "not_triggered_in_scene");
}

#[test]
fn phase_checker_detects_missing_phase_and_regression() {
    let fixture = load_fixture().expect("fixture should parse");
    let mut entry = fixture.phase_matrix[0].clone();
    // Drop cleanup_revoked without an explicit reason -> defaults to missing_observation
    entry.observed_events.pop();
    let report = check_phase_entry(&entry);
    assert_eq!(report.status, PhaseStatus::Incomplete);
    assert_eq!(
        report.unreached,
        vec![UnreachedPhase {
            phase: "cleanup_revoked".to_owned(),
            reason: "missing_observation".to_owned(),
        }]
    );

    // Swap ticks so effect_applied happens after cleanup_revoked -> regression failure
    let mut regressed = fixture.phase_matrix[0].clone();
    regressed.observed_events[2].tick = 99;
    let reg_report = check_phase_entry(&regressed);
    assert_eq!(reg_report.status, PhaseStatus::Failed);
    assert!(
        reg_report
            .errors
            .iter()
            .any(|e| e.contains("regressed before")),
        "expected regression error, got {:?}",
        reg_report.errors
    );
}

#[test]
fn cleanup_death_body_swap_and_same_id_rebuild_reject_stale_effects() {
    let fixture = load_fixture().expect("fixture should parse");
    for scene in &fixture.cleanup_scenes {
        let verdict = check_cleanup_scene(scene);
        assert!(
            verdict.passed,
            "scene '{}' should pass, got {:?}",
            scene.name, verdict.violations
        );
    }
}

#[test]
fn cleanup_mutation_removing_revocation_fails_check() {
    let fixture = load_fixture().expect("fixture should parse");
    for scene in &fixture.cleanup_scenes {
        let mut mutated = scene.clone();
        mutated.events.retain(|e| e.op != CleanupOp::EffectRevoked);
        let verdict = check_cleanup_scene(&mutated);
        assert!(
            !verdict.passed,
            "removing effect revocation in '{}' must fail",
            scene.name
        );
        assert!(
            verdict
                .violations
                .iter()
                .any(|v| v.contains("leaked effect") || v.contains("stale effect")),
            "expected stale/leaked effect violation in '{}', got {:?}",
            scene.name,
            verdict.violations
        );

        let mut mutated_entity = scene.clone();
        mutated_entity
            .events
            .retain(|e| e.op != CleanupOp::EntityDestroyed);
        let entity_verdict = check_cleanup_scene(&mutated_entity);
        assert!(
            !entity_verdict.passed,
            "removing entity destruction in '{}' must fail",
            scene.name
        );
        assert!(
            entity_verdict
                .violations
                .iter()
                .any(|v| v.contains("leaked entity") || v.contains("predecessor")),
            "expected leaked entity violation in '{}', got {:?}",
            scene.name,
            entity_verdict.violations
        );
    }
}

#[test]
fn cleanup_mutation_altering_ownership_fails_check() {
    let fixture = load_fixture().expect("fixture should parse");

    // Alter owner_id on EffectRevoked -> ownership mismatch + leaked effect
    let mut death = fixture.cleanup_scenes[0].clone();
    for ev in &mut death.events {
        if ev.op == CleanupOp::EffectRevoked {
            ev.owner_id ^= 0x0100;
        }
    }
    let death_verdict = check_cleanup_scene(&death);
    assert!(!death_verdict.passed);
    assert!(
        death_verdict
            .violations
            .iter()
            .any(|v| v.contains("owner mismatch"))
    );

    // Alter owner_generation on EntityCreated in same-ID rebuild -> wrong owner gen
    let mut rebuild = fixture.cleanup_scenes[2].clone();
    for ev in &mut rebuild.events {
        if ev.op == CleanupOp::EntityCreated {
            ev.owner_generation = rebuild.owner_old_generation;
        }
    }
    let rebuild_verdict = check_cleanup_scene(&rebuild);
    assert!(!rebuild_verdict.passed);
    assert!(
        rebuild_verdict
            .violations
            .iter()
            .any(|v| v.contains("wrong owner"))
    );
}

#[test]
fn cleanup_boundary_window_tick_exact_vs_expired() {
    let fixture = load_fixture().expect("fixture should parse");
    let mut on_deadline = fixture.cleanup_scenes[1].clone();
    let deadline = on_deadline.trigger_tick + on_deadline.cleanup_window_ticks;
    for ev in &mut on_deadline.events {
        if ev.op == CleanupOp::EntityDestroyed || ev.op == CleanupOp::EffectRevoked {
            ev.tick = deadline;
        }
    }
    assert!(
        check_cleanup_scene(&on_deadline).passed,
        "revocation exactly at deadline tick must pass"
    );

    let mut past_deadline = on_deadline.clone();
    for ev in &mut past_deadline.events {
        if ev.op == CleanupOp::EffectRevoked {
            ev.tick = deadline + 1;
        }
    }
    let expired = check_cleanup_scene(&past_deadline);
    assert!(!expired.passed, "revocation past deadline must fail");
    assert!(
        expired
            .violations
            .iter()
            .any(|v| v.contains("after deadline"))
    );
}

#[test]
fn wire_client_same_id_destroy_and_recreate_tracks_distinct_lifecycle() {
    let schemas = Schemas::from_json("{}").expect("empty schema should parse");
    let reused_id = 0x8000_00F0_u32;
    let create_old = Create::new(0x0400_0000_0000_0010, vec![]);
    let create_new = Create::new(0x0400_0000_0000_0020, vec![]);

    let u_create_old = EntityUpdate {
        entity: reused_id,
        operation: Some(Operation::Create(Box::new(create_old))),
        ..EntityUpdate::default()
    };
    let u_destroy = EntityUpdate {
        entity: reused_id,
        operation: Some(Operation::Destroy),
        ..EntityUpdate::default()
    };
    let u_create_new = EntityUpdate {
        entity: reused_id,
        operation: Some(Operation::Create(Box::new(create_new))),
        ..EntityUpdate::default()
    };

    let mut telemetry = WireTelemetry::default();
    let f1 = frame(300, 299, &[], &[], &[&u_create_old]).expect("create old frame");
    let f2 = frame(301, 300, &[], &[], &[&u_destroy]).expect("destroy old frame");
    let f3 = frame(305, 304, &[], &[], &[&u_create_new]).expect("recreate frame");
    apply_world_frame_payload(&mut telemetry, &schemas, &f1).expect("decode f1");
    apply_world_frame_payload(&mut telemetry, &schemas, &f2).expect("decode f2");
    apply_world_frame_payload(&mut telemetry, &schemas, &f3).expect("decode f3");

    assert_eq!(telemetry.created_events.len(), 2);
    assert_eq!(telemetry.destroyed_events, vec![(301, reused_id)]);

    // Feed real wire events into the shared cleanup checker.
    let owner_id = 0xA000_0300_u32;
    let scene = CleanupScene {
        name: "wire_same_id_rebuild".to_owned(),
        kind: CleanupKind::SameIdRebuild,
        trigger_tick: 300,
        cleanup_window_ticks: 10,
        owner_id,
        owner_old_generation: 1,
        owner_new_generation: 2,
        initial_entities: vec![InitialEntity {
            entity_id: reused_id,
            generation: 1,
            owner_id,
            owner_generation: 1,
        }],
        initial_effects: vec![],
        events: vec![
            CleanupEvent {
                tick: telemetry.destroyed_events[0].0,
                op: CleanupOp::EntityDestroyed,
                effect_id: 0,
                entity_id: telemetry.destroyed_events[0].1,
                generation: 1,
                owner_id,
                owner_generation: 1,
            },
            CleanupEvent {
                tick: telemetry.created_events[1].0,
                op: CleanupOp::EntityCreated,
                effect_id: 0,
                entity_id: telemetry.created_events[1].1,
                generation: 2,
                owner_id,
                owner_generation: 2,
            },
        ],
    };
    assert!(check_cleanup_scene(&scene).passed);
}
