//! Serial reference for the room's projection → movement → send → ACK path.
//! Only movement reads a frozen scene and a viewer without mutating either.
//! Projection depends on viewer-local identities, visibility and script cursors.
//! Sending can consume owner health and rotate movement priority. Committing
//! records, reliable ordinals and ACKs must remain ordered for each connection.
//!
//! Compare three rounds on the same idle host, pinned build/profile/affinity,
//! recording CPU, RAM, OS and background load. Compare the same synthetic traces
//! with a separate allocation profiler pass. The measured buffers below are
//! lower bounds only. No timing threshold is a correctness assertion.

use super::*;
use crate::{
    game_heroes::HeroCatalog, game_messages::EncodedMessage, room_primitives::SPECTATOR_TEAM,
    script_wire::Value as ScriptValue,
};
use serde::Deserialize;
use std::time::Instant;

#[derive(Deserialize)]
struct Contract {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    input: Input,
    expected: Expected,
    measurement: Measurement,
}

#[derive(Deserialize)]
struct Input {
    participants: [u8; 3],
    observer_join_offset: u32,
    warmup_ticks: u32,
    sample_ticks: u32,
    rounds: usize,
    change_every_ticks: u32,
}

#[derive(Deserialize)]
struct Expected {
    spectator_reliable_retries: usize,
    spectator_reliable_retry_sequence: u32,
    spectator_script_losses: usize,
    participant_retries: usize,
    max_order_differences: usize,
}

#[derive(Deserialize)]
struct Measurement {
    noise_floor_percent: u32,
    max_added_cost_percent: u32,
}

fn owner(slot: u8) -> u32 {
    crate::world::player_entity(usize::from(slot))
}

fn actor(slot: u8) -> BodyId {
    BodyId {
        entity: owner(slot) + 1,
        generation: 1,
    }
}

fn scene_with_players(count: u8) -> PreparedScene {
    let mut scene = PreparedScene::fixture_for_owner_admission(HeroCatalog::default());
    for slot in 0..count {
        let id = actor(slot);
        let create = record(id.entity, Delivery::CreateBody(id)).update;
        scene
            .simulation_mut()
            .spawn_player_body(PlayerBodyState::new(
                id,
                owner(slot),
                slot,
                slot % 2,
                1,
                mover_at([f64::from(slot), 0.0, 0.0]),
                Some(Box::new(synthetic_owner(
                    id.entity,
                    FIRST_TICK,
                    Arc::default(),
                ))),
                FIRST_TICK,
                Some(create),
            ))
            .unwrap();
    }
    scene
}

struct Peer {
    slot: u8,
    spectator: bool,
    delivery: WorldDelivery,
    egress: GameEgress<Arc<Record>>,
    sequence: u32,
    reliable_retries: usize,
    script_losses: usize,
    retry_baseline: Option<Arc<Record>>,
}

#[derive(Debug, PartialEq, Eq)]
struct Trace {
    slot: u8,
    tick: u32,
    sent: SentFrame,
    payload: Vec<u8>,
    visible_movements: Vec<u32>,
    // Ordered by the room's player slots. A hidden or unconfirmed baseline
    // remains absent until the actual delivery acknowledges it.
    bases: Vec<Option<u32>>,
    reliable_floor: u64,
    retries: usize,
    reliable_only: bool,
    lost_baseline: Option<u32>,
    restored_baseline: Option<u32>,
}

fn selected_baseline(sent: &SentFrame, ready: &[Option<Arc<Record>>]) -> Option<Arc<Record>> {
    if ready.is_empty() {
        return None;
    }
    sent.records.iter().find_map(|source| match *source {
        RecordSource::Queued(index) => ready[index].clone(),
        RecordSource::Movement(_) => None,
    })
}

#[test]
fn omitted_baseline_and_movement_with_the_same_index_do_not_trigger_loss() {
    let baseline = Arc::new(record(actor(0).entity, Delivery::SceneScript { last: 1 }));
    let ready = [None, Some(Arc::clone(&baseline))];
    let mut sent = SentFrame {
        sequence: 3,
        records: vec![RecordSource::Queued(0), RecordSource::Movement(1)],
    };
    assert!(selected_baseline(&sent, &ready).is_none());
    sent.records.push(RecordSource::Queued(1));
    assert!(Arc::ptr_eq(
        &baseline,
        &selected_baseline(&sent, &ready).unwrap()
    ));
}

#[derive(Default)]
struct Cost {
    projection: Duration,
    movement: Duration,
    send: Duration,
    ack: Duration,
    movement_capacity_bytes: usize,
    payload_capacity_bytes: usize,
}

impl Cost {
    fn total(&self) -> Duration {
        self.projection + self.movement + self.send + self.ack
    }
}

impl Peer {
    fn join(scene: &PreparedScene, tick: u32, slot: u8, spectator: bool) -> Self {
        let mut delivery = WorldDelivery::new(owner(slot));
        delivery
            .start(
                scene,
                &PlayerAppearance {
                    entity: owner(slot),
                    slot: slot as i8,
                    team: if spectator { SPECTATOR_TEAM } else { slot % 2 },
                    card: &PlayerCard::default(),
                },
                tick,
            )
            .unwrap();
        let mut egress = GameEgress::default();
        egress
            .queue_reliable(EncodedMessage::from_bytes(vec![1, 2]))
            .unwrap();
        Self {
            slot,
            spectator,
            delivery,
            egress,
            sequence: 0,
            reliable_retries: 0,
            script_losses: 0,
            retry_baseline: None,
        }
    }

    fn baseline_candidates(&self) -> Vec<Option<Arc<Record>>> {
        if !self.spectator || self.script_losses != 0 || !self.egress.delivered_through(0) {
            return Vec::new();
        }
        // With no owner body or pending reliable, send_frame neither prepares
        // owner updates nor filters chunks for contention. Keep all ready-list
        // positions, including non-scripts, for SentFrame's queued indices.
        assert!(self.delivery.body_script.is_none());
        self.delivery
            .ready()
            .into_iter()
            .map(|entry| {
                let record = entry.record;
                (matches!(record.delivery, Delivery::SceneScript { last } if last != 0)
                    && self.delivery.scene_views[&record.update.entity]
                        .base()
                        .is_none())
                .then(|| entry.tracked())
            })
            .collect()
    }

    fn frame(&mut self, scene: &mut PreparedScene, count: u8, tick: u32, cost: &mut Cost) -> Trace {
        let projection = Instant::now();
        self.delivery.present_scene_scripts(scene, tick).unwrap();
        cost.projection += projection.elapsed();

        let build = Instant::now();
        let movement = self.delivery.movement(scene, tick).unwrap();
        cost.movement += build.elapsed();
        cost.movement_capacity_bytes += movement.capacity() * std::mem::size_of::<EntityUpdate>();
        let visible_movements: Vec<_> = movement.iter().map(|item| item.entity).collect();
        for entity in &visible_movements {
            assert_ne!(*entity, actor(self.slot).entity);
            assert!(self.delivery.identity_ready(*entity));
        }
        let reliable_only =
            self.spectator && self.reliable_retries != 0 && !self.egress.delivered_through(0);
        let candidates = self.baseline_candidates();
        let sequence = self.sequence;
        self.sequence += 1;
        let mut payload = Vec::new();
        let commit = Instant::now();
        let sent = self
            .delivery
            .send_frame(
                tick,
                movement,
                reliable_only,
                Some(scene.simulation_mut()),
                &mut self.egress,
                |bytes| {
                    payload = bytes;
                    Ok::<_, ()>(sequence)
                },
            )
            .unwrap();
        cost.send += commit.elapsed();
        cost.payload_capacity_bytes += payload.capacity();
        assert_eq!(sent.sequence, sequence);

        // Delay the spectator's first ACK, then report a hole. Isolate the
        // reliable retry before dropping a later, actually emitted baseline.
        let lost = selected_baseline(&sent, &candidates);
        let lost_baseline = lost.as_ref().map(|record| record.update.entity);
        let mut restored_baseline = None;
        if self.spectator && sequence == 0 {
            assert!(!self.egress.has_queued_reliable());
            assert!(!self.egress.delivered_through(0));
        } else {
            let begin = Instant::now();
            let report = self
                .egress
                .acknowledge(sequence + 1, u64::from(lost.is_none()));
            cost.ack += begin.elapsed();
            self.reliable_retries += report.requeued_reliable;
            if self.spectator && sequence == 1 {
                assert!(
                    report
                        .packets
                        .iter()
                        .any(|packet| packet.sequence == 0 && !packet.arrived)
                );
                assert_eq!(report.requeued_reliable, 1);
                assert!(self.egress.has_queued_reliable());
            } else {
                assert_eq!(report.requeued_reliable, 0);
            }
            if reliable_only {
                assert!(sent.records.is_empty());
                assert!(self.egress.delivered_through(0));
            }
            let resolved = |record: &Arc<Record>, arrived| {
                report.packets.iter().any(|packet| {
                    packet.sequence == sequence
                        && packet.arrived == arrived
                        && packet.records.iter().any(|item| Arc::ptr_eq(item, record))
                })
            };
            if let Some(record) = &lost {
                self.script_losses += 1;
                assert!(resolved(record, false));
            }
            if self
                .retry_baseline
                .as_ref()
                .is_some_and(|record| resolved(record, true))
            {
                restored_baseline = self
                    .retry_baseline
                    .take()
                    .map(|record| record.update.entity);
            }
            let begin = Instant::now();
            self.delivery
                .acknowledge(report, TICK_PERIOD * (tick - FIRST_TICK));
            cost.ack += begin.elapsed();
            if let Some(entity) = restored_baseline {
                assert!(self.delivery.scene_views[&entity].base().is_some());
            }
            if let Some(record) = lost {
                assert!(
                    self.delivery
                        .ready()
                        .iter()
                        .any(|entry| Arc::ptr_eq(&record, entry.record))
                );
                self.retry_baseline = Some(record);
            }
        }
        let bases = (0..count)
            .map(|target| {
                let entity = actor(target).entity;
                let base = self.delivery.scene_views.get(&entity)?.base()?.0;
                assert!(self.delivery.identity_ready(entity));
                assert_ne!(target, self.slot);
                Some(base)
            })
            .collect();
        Trace {
            slot: self.slot,
            tick,
            sent,
            payload,
            visible_movements,
            bases,
            reliable_floor: self.egress.oldest_pending_reliable(),
            retries: self.reliable_retries,
            reliable_only,
            lost_baseline,
            restored_baseline,
        }
    }
}

fn serial_round(case: &Contract, count: u8) -> (Vec<Trace>, Vec<Cost>) {
    let input = &case.input;
    let mut scene = scene_with_players(count);
    let mut peers: Vec<_> = (0..count)
        .map(|slot| Peer::join(&scene, FIRST_TICK, slot, false))
        .collect();
    let mut trace = Vec::new();
    let mut samples = Vec::new();
    for offset in 0..input.warmup_ticks + input.sample_ticks {
        let tick = FIRST_TICK + offset;
        if offset == input.observer_join_offset {
            peers.push(Peer::join(&scene, tick, count, true));
        }
        // Exercise both changed and clean projections. The room writes once,
        // outside the measured per-viewer loop.
        if offset % input.change_every_ticks == 0 {
            for slot in 0..count {
                scene
                    .simulation_mut()
                    .player_body_mut(actor(slot))
                    .unwrap()
                    .runtime
                    .as_mut()
                    .unwrap()
                    .set_entity_variable(12345, ScriptValue::Integer(i64::from(tick)))
                    .unwrap();
            }
        }
        let mut cost = Cost::default();
        for peer in &mut peers {
            trace.push(peer.frame(&mut scene, count, tick, &mut cost));
        }
        if offset >= input.warmup_ticks {
            samples.push(cost);
        }
    }
    assert_eq!(peers.len(), usize::from(count) + 1);
    for peer in peers {
        assert!(peer.egress.delivered_through(0));
        let expected = &case.expected;
        if peer.spectator {
            assert_eq!(peer.reliable_retries, expected.spectator_reliable_retries);
            assert_eq!(peer.script_losses, expected.spectator_script_losses);
            assert!(peer.retry_baseline.is_none());
            let mut observer = trace.iter().filter(|frame| frame.slot == peer.slot);
            let retry = observer.find(|frame| frame.reliable_only).unwrap();
            assert_eq!(
                retry.sent.sequence,
                expected.spectator_reliable_retry_sequence
            );
            assert_eq!(retry.reliable_floor, 1);
            let loss = observer
                .find(|frame| frame.lost_baseline.is_some())
                .unwrap();
            let restored = observer
                .find(|frame| frame.restored_baseline.is_some())
                .unwrap();
            assert_eq!(loss.lost_baseline, restored.restored_baseline);
            assert!(retry.sent.sequence < loss.sent.sequence);
            assert!(loss.sent.sequence < restored.sent.sequence);
            assert!(restored.tick < FIRST_TICK + input.warmup_ticks);
        } else {
            assert_eq!(peer.reliable_retries, expected.participant_retries);
        }
        let last = trace
            .iter()
            .rev()
            .find(|frame| frame.slot == peer.slot)
            .unwrap();
        for target in 0..count {
            let entity = actor(target).entity;
            let visible = target != peer.slot;
            assert_eq!(last.visible_movements.contains(&entity), visible);
            let cursor = last.bases[usize::from(target)];
            assert_eq!(cursor.is_some(), visible);
            if let Some(last) = cursor {
                assert!(last > 1, "expected a delta after baseline delivery");
            }
        }
    }
    (trace, samples)
}

fn report_round(count: u8, round: usize, samples: &[Cost]) -> u128 {
    let mut totals: Vec<_> = samples.iter().map(|s| s.total().as_nanos()).collect();
    totals.sort_unstable();
    let p99 = totals[(totals.len() * 99).div_ceil(100) - 1];
    let total_ns: u128 = totals.iter().sum();
    let sum =
        |field: fn(&Cost) -> Duration| samples.iter().map(|s| field(s).as_nanos()).sum::<u128>();
    let movement_ns = sum(|s| s.movement);
    let projection_ns = sum(|s| s.projection);
    let send_ns = sum(|s| s.send);
    let ack_ns = sum(|s| s.ack);
    let share = 100.0 * movement_ns as f64 / total_ns.max(1) as f64;
    let movement_bytes = samples
        .iter()
        .map(|s| s.movement_capacity_bytes)
        .sum::<usize>();
    let payload_bytes = samples
        .iter()
        .map(|s| s.payload_capacity_bytes)
        .sum::<usize>();
    println!(
        "serial_snapshot players={count} late_observers=1 trial={round} ticks={} p99_ns={p99} total_ns={total_ns} projection_ns={projection_ns} read_only_movement_ns={movement_ns} read_only_percent={share:.3} send_ns={send_ns} ack_ns={ack_ns} movement_capacity_bytes={movement_bytes} payload_capacity_bytes={payload_bytes}",
        samples.len(),
    );
    p99
}

#[test]
fn serial_snapshot_cost_and_delivery_repeat_across_viewers_and_ack_gaps() {
    let case: Contract = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/snapshot-serial-cost-v1.json"
    ))
    .unwrap();
    assert_eq!(case.schema_version, 1);
    assert_eq!(case.target_build, 104319);
    assert_eq!(case.case_id, "snapshot-serial-cost.synthetic-policy.v1");
    assert_eq!(case.input.participants, [1, 4, 12]);
    assert!(case.input.rounds >= 3 && case.input.sample_ticks >= 100);
    assert!(case.input.observer_join_offset > 0);
    assert!(case.input.warmup_ticks > case.input.observer_join_offset + BOT_RECORD_DELAY);
    assert_eq!(case.expected.max_order_differences, 0);
    for count in case.input.participants {
        let mut reference: Option<Vec<Trace>> = None;
        let mut p99 = Vec::new();
        for round in 1..=case.input.rounds {
            let (trace, samples) = serial_round(&case, count);
            if let Some(first) = &reference {
                assert_eq!(first.len(), trace.len());
                for (observed, expected) in trace.iter().zip(first) {
                    assert_eq!(
                        observed, expected,
                        "slot={} tick={}",
                        observed.slot, observed.tick
                    );
                }
            } else {
                reference = Some(trace);
            }
            p99.push(report_round(count, round, &samples));
        }
        let min = *p99.iter().min().unwrap();
        let max = *p99.iter().max().unwrap();
        let variation = 100.0 * (max - min) as f64 / min.max(1) as f64;
        let noise = variation.max(f64::from(case.measurement.noise_floor_percent));
        println!(
            "serial_snapshot players={count} p99_min_ns={min} p99_max_ns={max} spread_percent={variation:.3} noise_percent={noise:.3} max_added_percent={} decision=hold_for_allocation_and_paired_evidence",
            case.measurement.max_added_cost_percent,
        );
    }
}
