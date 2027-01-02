//! Dual-observer full-room trajectory conformance tests (`F-T12`).
//!
//! # OpenWatch Provenance
//! Comparison references (read-only):
//! - `internal/game/e2e/fullmatch_test.go` (`TestTwelveAccountsPlayThroughTheLobby`,
//!   `playFullMatch`, `connectGame`)
//! - `internal/game/e2e/matchend_test.go` (`TestMatchToEnd`)
//! - License: `OpenWatch Snapshot License 1.0`, snapshot commit `45b5c2ce`.
//!
//! ## OpenWatch vs EURYDICE Comparison
//! - **OpenWatch** drives full matches over real TCP/UDP sockets across lobby queue
//!   pop (`44202 -> 53000 -> 53003 -> 20600`), body visibility across peers,
//!   mode-graph end (`20304`), `FIN`, and rematch with fresh match IDs/ports.
//! - **EURYDICE** enforces per-connection AES-256-GCM admission and replay
//!   rejection in `GameConnections`, dedicated room-thread isolation in
//!   `room_thread.rs`, and per-peer reliable/in-flight tracking in `GameEgress`.
//! - **Added here** (synthetic offline contract `fixtures/behavior/dual-observer-room-v1.json`):
//!   two independent receiver states verifying separate ACK histories and baselines,
//!   old-generation invisibility after hero swap / late join / destroy, old-packet
//!   rejection after restart, and structured first-diff output attaching both
//!   observers' views plus the unmet trajectory suffix.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::time::Duration;

use serde::Deserialize;

use orpheus::game_connection::{GameConnections, Rejected};
use orpheus::game_egress::{FrameRecords, GameEgress};
use orpheus::game_link::{KIND_CONTROL, KIND_FRAME, LinkCipher, Packet, ReceiveWindow, SYN};
use orpheus::game_messages::EncodedMessage;
use orpheus::world::{Component, ComponentValue, Create, EntityUpdate, Movement, Operation};
use orpheus_wire::jam_codec::Schemas;

use crate::wire_client::{WireTelemetry, apply_world_frame_payload};

const FIXTURE_JSON: &str = include_str!("../../../fixtures/behavior/dual-observer-room-v1.json");
const COMPONENT_POSSESS: u8 = 44;
const GENERIC_CONTROLLER_DEF: u64 = 0x0400_0000_0000_0001;
const GENERIC_BODY_DEF: u64 = 0x0400_0000_0000_0002;
const HANDOFF_DEADLINE: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize)]
struct DualObserverFixture {
    schema_version: u32,
    case_id: String,
    endpoints: Vec<EndpointSpec>,
    phases: Vec<PhaseSpec>,
    expected: ExpectedSpec,
}

#[derive(Clone, Debug, Deserialize)]
struct EndpointSpec {
    role: String,
    connection_id: u32,
    seat: u64,
    controller_entity: u32,
    initial_body_entity: u32,
    swapped_body_entity: u32,
    addr: String,
}

#[derive(Clone, Debug, Deserialize)]
struct PhaseSpec {
    name: String,
    tick: u32,
}

#[derive(Debug, Deserialize)]
struct ExpectedSpec {
    independent_ack_histories: bool,
    drop_on_one_does_not_block_other: bool,
    old_generation_invisible_after_swap: bool,
    old_generation_invisible_after_late_join: bool,
    old_generation_invisible_after_destroy: bool,
    old_packets_rejected_after_restart: bool,
    first_diff_includes_both_views_and_unmet_suffix: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct RecordTag {
    entity: u32,
    generation: u64,
}

/// Per-observer snapshot attached to first-diff diagnostics.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ObserverView {
    role: String,
    baseline_tick: u32,
    oldest_pending_reliable: u64,
    active_generations: BTreeSet<(u32, u64)>,
    destroyed_generations: BTreeSet<(u32, u64)>,
    ack_history_expected: u32,
}

/// Structured mismatch report attaching both observers' views and unmet suffix.
#[derive(Clone, Debug, Eq, PartialEq)]
struct FirstDiffDiagnostic {
    step_index: usize,
    phase: String,
    reason: String,
    observer_a: ObserverView,
    observer_b: ObserverView,
    unmet_suffix: Vec<String>,
}

struct ReceiverState {
    role: String,
    egress: GameEgress<RecordTag>,
    telemetry: WireTelemetry,
    rx_window: ReceiveWindow,
    next_seq: u32,
    baseline_tick: u32,
    entity_generations: BTreeMap<u32, u64>,
    active_generations: BTreeSet<(u32, u64)>,
    destroyed_generations: BTreeSet<(u32, u64)>,
}

impl ReceiverState {
    fn new(role: String) -> Self {
        Self {
            role,
            egress: GameEgress::default(),
            telemetry: WireTelemetry::default(),
            rx_window: ReceiveWindow::default(),
            next_seq: 1,
            baseline_tick: 0,
            entity_generations: BTreeMap::new(),
            active_generations: BTreeSet::new(),
            destroyed_generations: BTreeSet::new(),
        }
    }

    fn send_and_capture(
        &mut self,
        tick: u32,
        updates: &[EntityUpdate],
        tags: &[RecordTag],
    ) -> Result<(u32, Vec<u8>), String> {
        let mut captured = Vec::new();
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let records = FrameRecords {
            tick,
            queued: updates,
            movements: &[],
            owner_correction: false,
            priority_movements: 0,
            reliable_only: false,
        };
        let sent = self
            .egress
            .send_frame(
                records,
                |_| tick.saturating_sub(1),
                |source| match source {
                    orpheus::game_egress::RecordSource::Queued(i) => tags[i],
                    orpheus::game_egress::RecordSource::Movement(i) => tags[i],
                },
                |payload| -> Result<u32, std::convert::Infallible> {
                    captured = payload;
                    Ok(seq)
                },
            )
            .map_err(|e| format!("send_frame failed for {}: {e}", self.role))?;
        Ok((sent.sequence, captured))
    }

    fn apply_payload(
        &mut self,
        schemas: &Schemas,
        seq: u32,
        tick: u32,
        payload: &[u8],
        tags: &[RecordTag],
    ) -> Result<(), String> {
        if !self.rx_window.accept(seq) {
            return Err(format!("receiver {} rejected stale seq {seq}", self.role));
        }
        apply_world_frame_payload(&mut self.telemetry, schemas, payload)
            .map_err(|e| format!("decode failed for {}: {e}", self.role))?;
        self.baseline_tick = self.baseline_tick.max(tick);
        for &(event_tick, entity) in &self.telemetry.destroyed_events {
            if event_tick == tick {
                if let Some(prev_gen) = self.entity_generations.remove(&entity) {
                    self.active_generations.remove(&(entity, prev_gen));
                    self.destroyed_generations.insert((entity, prev_gen));
                }
            }
        }
        for tag in tags {
            if let Some(tracked) = self.telemetry.entities.get(&tag.entity) {
                if !tracked.destroyed {
                    self.entity_generations.insert(tag.entity, tag.generation);
                    self.active_generations.insert((tag.entity, tag.generation));
                }
            }
        }
        Ok(())
    }

    fn view(&self) -> ObserverView {
        ObserverView {
            role: self.role.clone(),
            baseline_tick: self.baseline_tick,
            oldest_pending_reliable: self.egress.oldest_pending_reliable(),
            active_generations: self.active_generations.clone(),
            destroyed_generations: self.destroyed_generations.clone(),
            ack_history_expected: self.rx_window.expected,
        }
    }
}

fn load_fixture() -> DualObserverFixture {
    let fixture: DualObserverFixture =
        serde_json::from_str(FIXTURE_JSON).expect("dual-observer-room-v1.json should parse");
    assert_eq!(fixture.schema_version, 1);
    assert_eq!(fixture.case_id, "conformance.dual-observer-room.v1");
    assert_eq!(fixture.endpoints.len(), 2);
    assert!(fixture.expected.independent_ack_histories);
    assert!(fixture.expected.drop_on_one_does_not_block_other);
    assert!(fixture.expected.old_generation_invisible_after_swap);
    assert!(fixture.expected.old_generation_invisible_after_late_join);
    assert!(fixture.expected.old_generation_invisible_after_destroy);
    assert!(fixture.expected.old_packets_rejected_after_restart);
    assert!(
        fixture
            .expected
            .first_diff_includes_both_views_and_unmet_suffix
    );
    fixture
}

fn make_controller_create(entity: u32, body: u32, pos: [f64; 3]) -> EntityUpdate {
    let mut create = Create::new(
        GENERIC_CONTROLLER_DEF,
        vec![Component {
            index: COMPONENT_POSSESS,
            fields: vec![Some(ComponentValue::Entity(body))],
        }],
    );
    create.movement = Some(Movement {
        position: pos,
        ..Movement::default()
    });
    EntityUpdate {
        entity,
        operation: Some(Operation::Create(Box::new(create))),
        ..EntityUpdate::default()
    }
}

fn make_body_create(entity: u32, pos: [f64; 3]) -> EntityUpdate {
    let mut create = Create::new(GENERIC_BODY_DEF, Vec::new());
    create.movement = Some(Movement {
        position: pos,
        ..Movement::default()
    });
    EntityUpdate {
        entity,
        operation: Some(Operation::Create(Box::new(create))),
        ..EntityUpdate::default()
    }
}

fn make_repossess(controller: u32, new_body: u32) -> EntityUpdate {
    EntityUpdate {
        entity: controller,
        operation: Some(Operation::Update(vec![Component {
            index: COMPONENT_POSSESS,
            fields: vec![Some(ComponentValue::Entity(new_body))],
        }])),
        ..EntityUpdate::default()
    }
}

fn make_destroy(entity: u32) -> EntityUpdate {
    EntityUpdate {
        entity,
        operation: Some(Operation::Destroy),
        ..EntityUpdate::default()
    }
}

fn first_diff_if_mismatch(
    step_index: usize,
    phases: &[PhaseSpec],
    obs_a: &ReceiverState,
    obs_b: &ReceiverState,
    predicate: impl FnOnce(&ObserverView, &ObserverView) -> Result<(), String>,
) -> Option<FirstDiffDiagnostic> {
    let view_a = obs_a.view();
    let view_b = obs_b.view();
    match predicate(&view_a, &view_b) {
        Ok(()) => None,
        Err(reason) => {
            let phase = phases
                .get(step_index)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("step_{step_index}"));
            let unmet_suffix = phases
                .iter()
                .skip(step_index)
                .map(|p| p.name.clone())
                .collect();
            Some(FirstDiffDiagnostic {
                step_index,
                phase,
                reason,
                observer_a: view_a,
                observer_b: view_b,
                unmet_suffix,
            })
        }
    }
}

#[test]
fn dual_receivers_independent_acks_and_baselines() {
    let fixture = load_fixture();
    let schemas = Schemas::from_json(r#"{"A7FBBD0C":{"21602":[]}}"#)
        .expect("synthetic world schemas should parse");
    let spec_a = &fixture.endpoints[0];
    let spec_b = &fixture.endpoints[1];
    let spawn_tick = fixture.phases[0].tick;
    let advance_tick = fixture.phases[1].tick;

    let mut obs_a = ReceiverState::new(spec_a.role.clone());
    let mut obs_b = ReceiverState::new(spec_b.role.clone());

    let ord_a = obs_a
        .egress
        .queue_reliable(EncodedMessage::from_bytes(vec![1, 2]))
        .expect("queue reliable A");
    let ord_b = obs_b
        .egress
        .queue_reliable(EncodedMessage::from_bytes(vec![1, 2]))
        .expect("queue reliable B");
    assert_eq!(ord_a, 0);
    assert_eq!(ord_b, 0);

    let spawn_updates = [
        make_controller_create(
            spec_a.controller_entity,
            spec_a.initial_body_entity,
            [1.0, 0.0, 0.0],
        ),
        make_body_create(spec_a.initial_body_entity, [1.0, 0.0, 0.0]),
    ];
    let spawn_tags = [
        RecordTag {
            entity: spec_a.controller_entity,
            generation: 1,
        },
        RecordTag {
            entity: spec_a.initial_body_entity,
            generation: 1,
        },
    ];

    let (seq_a1, _payload_a1) = obs_a
        .send_and_capture(spawn_tick, &spawn_updates, &spawn_tags)
        .expect("send A frame 1");
    let (seq_b1, payload_b1) = obs_b
        .send_and_capture(spawn_tick, &spawn_updates, &spawn_tags)
        .expect("send B frame 1");

    // Drop ack on A (ack_bits = 0), while B acknowledges seq_b1 cleanly.
    let report_a = obs_a.egress.acknowledge(seq_a1 + 1, 0);
    let report_b = obs_b.egress.acknowledge(seq_b1 + 1, 1);

    assert_eq!(report_a.requeued_reliable, 1);
    assert!(obs_a.egress.has_queued_reliable());
    assert!(!obs_a.egress.delivered_through(0));

    assert_eq!(report_b.requeued_reliable, 0);
    assert!(!obs_b.egress.has_queued_reliable());
    assert!(obs_b.egress.delivered_through(0));

    obs_b
        .apply_payload(&schemas, seq_b1, spawn_tick, &payload_b1, &spawn_tags)
        .expect("apply B frame 1");

    // B continues advancing independently while A still has unacked baseline 0.
    let b_next = [make_body_create(
        spec_b.initial_body_entity,
        [3.0, 0.0, 0.0],
    )];
    let b_next_tags = [RecordTag {
        entity: spec_b.initial_body_entity,
        generation: 1,
    }];
    let (seq_b2, payload_b2) = obs_b
        .send_and_capture(advance_tick, &b_next, &b_next_tags)
        .expect("send B frame 2");
    let report_b2 = obs_b.egress.acknowledge(seq_b2 + 1, 1);
    assert_eq!(report_b2.requeued_reliable, 0);
    obs_b
        .apply_payload(&schemas, seq_b2, advance_tick, &payload_b2, &b_next_tags)
        .expect("apply B frame 2");

    assert_eq!(obs_a.baseline_tick, 0);
    assert_eq!(obs_b.baseline_tick, advance_tick);
    assert_ne!(obs_a.rx_window.expected, obs_b.rx_window.expected);

    // Retry on A succeeds without disturbing B's baseline or ack history.
    let (seq_a2, payload_a2) = obs_a
        .send_and_capture(advance_tick, &spawn_updates, &spawn_tags)
        .expect("retry A frame");
    let report_a2 = obs_a.egress.acknowledge(seq_a2 + 1, 1);
    assert_eq!(report_a2.requeued_reliable, 0);
    assert!(obs_a.egress.delivered_through(0));
    obs_a
        .apply_payload(&schemas, seq_a2, advance_tick, &payload_a2, &spawn_tags)
        .expect("apply A retry");
    assert_eq!(obs_a.baseline_tick, advance_tick);
    assert_eq!(obs_b.baseline_tick, advance_tick);
}

#[test]
fn dual_receivers_old_generations_invisible_after_swap_late_join_and_destroy() {
    let fixture = load_fixture();
    let schemas = Schemas::from_json(r#"{"A7FBBD0C":{"21602":[]}}"#)
        .expect("synthetic world schemas should parse");
    let spec_a = &fixture.endpoints[0];
    let spec_b = &fixture.endpoints[1];

    let mut obs_a = ReceiverState::new(spec_a.role.clone());
    let mut obs_b = ReceiverState::new(spec_b.role.clone());

    // Phase: initial_spawn (gen 1) on observer A.
    let spawn_tick = fixture.phases[0].tick;
    let spawn_updates = [
        make_controller_create(
            spec_a.controller_entity,
            spec_a.initial_body_entity,
            [0.0, 0.0, 0.0],
        ),
        make_body_create(spec_a.initial_body_entity, [0.0, 0.0, 0.0]),
    ];
    let spawn_tags = [
        RecordTag {
            entity: spec_a.controller_entity,
            generation: 1,
        },
        RecordTag {
            entity: spec_a.initial_body_entity,
            generation: 1,
        },
    ];
    let (seq_a1, payload_a1) = obs_a
        .send_and_capture(spawn_tick, &spawn_updates, &spawn_tags)
        .expect("send A spawn");
    obs_a
        .apply_payload(&schemas, seq_a1, spawn_tick, &payload_a1, &spawn_tags)
        .expect("apply A spawn");
    assert!(
        obs_a
            .active_generations
            .contains(&(spec_a.initial_body_entity, 1))
    );

    // Phase: hero_swap (destroy gen 1, create gen 2, repossess controller).
    let swap_tick = fixture.phases[2].tick;
    let swap_updates = [
        make_destroy(spec_a.initial_body_entity),
        make_body_create(spec_a.swapped_body_entity, [2.0, 0.0, 1.0]),
        make_repossess(spec_a.controller_entity, spec_a.swapped_body_entity),
    ];
    let swap_tags = [
        RecordTag {
            entity: spec_a.initial_body_entity,
            generation: 1,
        },
        RecordTag {
            entity: spec_a.swapped_body_entity,
            generation: 2,
        },
        RecordTag {
            entity: spec_a.controller_entity,
            generation: 1,
        },
    ];
    let (seq_a2, payload_a2) = obs_a
        .send_and_capture(swap_tick, &swap_updates, &swap_tags)
        .expect("send A swap");
    obs_a
        .apply_payload(&schemas, seq_a2, swap_tick, &payload_a2, &swap_tags)
        .expect("apply A swap");

    assert!(
        !obs_a
            .active_generations
            .contains(&(spec_a.initial_body_entity, 1))
    );
    assert!(
        obs_a
            .destroyed_generations
            .contains(&(spec_a.initial_body_entity, 1))
    );
    assert!(
        obs_a
            .active_generations
            .contains(&(spec_a.swapped_body_entity, 2))
    );
    assert_eq!(
        obs_a.telemetry.entities[&spec_a.controller_entity].possessed_body,
        Some(spec_a.swapped_body_entity)
    );

    // Phase: late_join_observer_b receives only live gen-2 snapshot.
    let late_tick = fixture.phases[3].tick;
    let late_snapshot = [
        make_controller_create(
            spec_a.controller_entity,
            spec_a.swapped_body_entity,
            [2.0, 0.0, 1.0],
        ),
        make_body_create(spec_a.swapped_body_entity, [2.0, 0.0, 1.0]),
    ];
    let late_tags = [
        RecordTag {
            entity: spec_a.controller_entity,
            generation: 1,
        },
        RecordTag {
            entity: spec_a.swapped_body_entity,
            generation: 2,
        },
    ];
    let (seq_b1, payload_b1) = obs_b
        .send_and_capture(late_tick, &late_snapshot, &late_tags)
        .expect("send B late join");
    obs_b
        .apply_payload(&schemas, seq_b1, late_tick, &payload_b1, &late_tags)
        .expect("apply B late join");

    assert!(
        !obs_b
            .active_generations
            .contains(&(spec_a.initial_body_entity, 1))
    );
    assert!(
        !obs_b
            .telemetry
            .entities
            .contains_key(&spec_a.initial_body_entity)
    );
    assert!(
        obs_b
            .active_generations
            .contains(&(spec_a.swapped_body_entity, 2))
    );

    // Phase: destroy_entity destroys gen 2 on both observers.
    let destroy_tick = fixture.phases[4].tick;
    let destroy_updates = [make_destroy(spec_a.swapped_body_entity)];
    let destroy_tags = [RecordTag {
        entity: spec_a.swapped_body_entity,
        generation: 2,
    }];
    let (seq_a3, payload_a3) = obs_a
        .send_and_capture(destroy_tick, &destroy_updates, &destroy_tags)
        .expect("send A destroy");
    let (seq_b2, payload_b2) = obs_b
        .send_and_capture(destroy_tick, &destroy_updates, &destroy_tags)
        .expect("send B destroy");
    obs_a
        .apply_payload(&schemas, seq_a3, destroy_tick, &payload_a3, &destroy_tags)
        .expect("apply A destroy");
    obs_b
        .apply_payload(&schemas, seq_b2, destroy_tick, &payload_b2, &destroy_tags)
        .expect("apply B destroy");

    for obs in [&obs_a, &obs_b] {
        assert!(
            !obs.active_generations
                .contains(&(spec_a.swapped_body_entity, 2))
        );
        assert!(
            !obs.active_generations
                .contains(&(spec_a.initial_body_entity, 1))
        );
        assert!(
            obs.destroyed_generations
                .contains(&(spec_a.swapped_body_entity, 2))
        );
    }
}

#[test]
fn dual_receivers_restart_rejects_old_packets_and_formats_first_diff() {
    let fixture = load_fixture();
    let spec_a = &fixture.endpoints[0];
    let spec_b = &fixture.endpoints[1];
    let addr_a: SocketAddr = spec_a.addr.parse().expect("valid addr_a");
    let now = Duration::from_secs(1);

    let key_in_epoch1 = [0x11_u8; 32];
    let key_out_epoch1 = [0x22_u8; 32];
    let client_epoch1 = LinkCipher::new(key_out_epoch1, key_in_epoch1);
    let server_epoch1 = LinkCipher::new(key_in_epoch1, key_out_epoch1);

    let mut connections = GameConnections::default();
    assert!(connections.reserve(
        spec_a.connection_id,
        spec_a.seat,
        server_epoch1,
        now + HANDOFF_DEADLINE,
    ));

    let syn_epoch1 = client_epoch1
        .seal(&Packet {
            conn: spec_a.connection_id,
            kind: KIND_CONTROL,
            seq: 1,
            flags: SYN,
            ..Packet::default()
        })
        .expect("seal epoch-1 SYN");
    let admitted = connections
        .receive(&syn_epoch1, addr_a, now)
        .expect("epoch-1 SYN should be admitted");
    assert!(admitted.admitted);

    let old_frame_epoch1 = client_epoch1
        .seal(&Packet {
            conn: spec_a.connection_id,
            kind: KIND_FRAME,
            seq: 2,
            payload: b"epoch1".to_vec(),
            ..Packet::default()
        })
        .expect("seal epoch-1 frame");
    assert!(connections.receive(&old_frame_epoch1, addr_a, now).is_ok());

    // Simulate restart: revoke old connection and reserve fresh epoch-2 keys.
    assert!(connections.revoke(spec_a.connection_id));
    assert_eq!(
        connections.receive(&old_frame_epoch1, addr_a, now),
        Err(Rejected::UnknownConnection)
    );

    let key_in_epoch2 = [0x33_u8; 32];
    let key_out_epoch2 = [0x44_u8; 32];
    let client_epoch2 = LinkCipher::new(key_out_epoch2, key_in_epoch2);
    let server_epoch2 = LinkCipher::new(key_in_epoch2, key_out_epoch2);
    assert!(connections.reserve(
        spec_a.connection_id,
        spec_a.seat,
        server_epoch2,
        now + HANDOFF_DEADLINE,
    ));

    // Old epoch-1 packet fails authentication against epoch-2 keys.
    assert_eq!(
        connections.receive(&old_frame_epoch1, addr_a, now),
        Err(Rejected::AuthenticationFailed)
    );

    // Fresh epoch-2 SYN succeeds, then replaying seq 1 is rejected as stale.
    let syn_epoch2 = client_epoch2
        .seal(&Packet {
            conn: spec_a.connection_id,
            kind: KIND_CONTROL,
            seq: 1,
            flags: SYN,
            ..Packet::default()
        })
        .expect("seal epoch-2 SYN");
    assert!(connections.receive(&syn_epoch2, addr_a, now).is_ok());
    assert_eq!(
        connections.receive(&syn_epoch2, addr_a, now),
        Err(Rejected::StaleSequence)
    );

    // Verify first diff attaches both observers' views and the exact unmet suffix.
    let mut obs_a = ReceiverState::new(spec_a.role.clone());
    let mut obs_b = ReceiverState::new(spec_b.role.clone());
    obs_a.baseline_tick = 100;
    obs_b.baseline_tick = 105;
    let diff = first_diff_if_mismatch(1, &fixture.phases, &obs_a, &obs_b, |a, b| {
        if a.baseline_tick != b.baseline_tick {
            Err(format!(
                "baseline mismatch: {}={} vs {}={}",
                a.role, a.baseline_tick, b.role, b.baseline_tick
            ))
        } else {
            Ok(())
        }
    })
    .expect("mismatch should produce FirstDiffDiagnostic");

    assert_eq!(diff.step_index, 1);
    assert_eq!(diff.phase, "ack_drop_observer_a");
    assert_eq!(diff.observer_a.role, "observer_a");
    assert_eq!(diff.observer_a.baseline_tick, 100);
    assert_eq!(diff.observer_b.role, "observer_b");
    assert_eq!(diff.observer_b.baseline_tick, 105);
    assert_eq!(
        diff.unmet_suffix,
        vec![
            "ack_drop_observer_a",
            "hero_swap",
            "late_join_observer_b",
            "destroy_entity",
            "restart_reject_old_packets",
        ]
    );
}
