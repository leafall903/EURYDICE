//! Per-observer revocation for retired placed receivers.
//!
//! Adapted from OpenWatch `internal/game/mapobjs/runner.go` (`contained` / `Drop`)
//! combined with EURYDICE's per-connection acknowledgment contract:
//! - OpenWatch drops a faulting object runner and leaves client notification to callers.
//! - Here each observer checks whether it actually received the placed entity (`created`),
//!   so late joiners never receive ghost `Destroy` records.
//! - Revocation reuses `Delivery::ObjectivePlacement { appearing: false }` so
//!   `WorldDelivery::acknowledge` automatically retries only unacknowledged revocations.

use super::WorldDelivery;

impl WorldDelivery {
    /// Queue a revocation (`Destroy`) for a retired placed receiver wire on this
    /// observer, reusing the existing `Delivery::ObjectivePlacement` ack path.
    ///
    /// Returns `true` when no revocation is pending (either this observer never saw
    /// the entity — e.g. a late joiner — or the revocation has already been acked).
    /// Returns `false` while an unacknowledged revocation is in flight.
    pub fn revoke_placed_receiver(&mut self, wire: u32) -> bool {
        let placeable = wire & !crate::room_primitives::MAP_ENTITY_BIT;
        if !self.world_started() || !self.identity_ready(wire) {
            return true;
        }
        self.queue_objective_placement(placeable, false)
    }

    /// Apply a batch of room placed-receiver retirements to this observer.
    /// Returns the number of newly queued `Destroy` revocation records.
    pub fn apply_placed_receiver_retirements(
        &mut self,
        retirements: &[crate::game_combat::PlacedReceiverRetirement],
    ) -> usize {
        let before = self.queued.len();
        for retirement in retirements {
            if !self.revoke_placed_receiver(retirement.wire) {
                // Pending revocation stays tracked in `objective_placements` until acked.
            }
        }
        self.queued.len().saturating_sub(before)
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::{
        game_clock::FIRST_TICK,
        game_combat::{PlacedReceiverRetirement, PlacedReceiverRetirementReason},
        game_egress::PacketDelivery,
        room_primitives::MAP_ENTITY_BIT,
    };

    fn retirement(wire: u32, frame: u32) -> PlacedReceiverRetirement {
        PlacedReceiverRetirement {
            wire,
            frame,
            reason: PlacedReceiverRetirementReason::IndependentFault("synthetic fault".into()),
        }
    }

    fn report(packets: Vec<(u32, bool, Arc<Record>)>) -> DeliveryReport<Arc<Record>> {
        DeliveryReport {
            requeued_reliable: 0,
            owner_correction: None,
            packets: packets
                .into_iter()
                .map(|(sequence, arrived, record)| PacketDelivery {
                    sequence,
                    arrived,
                    records: vec![record],
                })
                .collect(),
        }
    }

    #[test]
    fn observer_revocation_skips_late_joiners_and_resends_only_unacked() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../../fixtures/behavior/placed-receiver-retirement-v1.json"
        ))
        .expect("parse placed-receiver-retirement-v1.json");
        let wire_a = u32::from_str_radix(
            fixture["input"]["faulting_wire"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap();
        let wire_b = u32::from_str_radix(
            fixture["input"]["adjacent_wire"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap();
        assert_ne!(wire_a & MAP_ENTITY_BIT, 0);
        assert_ne!(wire_b & MAP_ENTITY_BIT, 0);

        let batch = vec![retirement(wire_a, 2), retirement(wire_b, 2)];

        // Late joiner never received either placed receiver -> zero ghost Destroy records.
        let mut late_joiner = WorldDelivery::new(0x0100_0002);
        late_joiner.started = Some(FIRST_TICK);
        assert_eq!(
            late_joiner.apply_placed_receiver_retirements(&batch),
            fixture["expected"]["late_joiner_revocation_records"]
                .as_u64()
                .unwrap() as usize
        );
        assert!(late_joiner.queued.is_empty());

        // Active observer saw both receivers -> exactly one Destroy queued per wire.
        let mut observer = WorldDelivery::new(0x0100_0001);
        observer.started = Some(FIRST_TICK);
        observer.created.insert(wire_a);
        observer.created.insert(wire_b);
        assert_eq!(
            observer.apply_placed_receiver_retirements(&batch),
            fixture["expected"]["observer_revocation_records"]
                .as_u64()
                .unwrap() as usize
        );
        // Re-applying while unacked must not queue duplicates.
        assert_eq!(observer.apply_placed_receiver_retirements(&batch), 0);
        assert_eq!(observer.queued.len(), 2);

        let sent = std::mem::take(&mut observer.queued);
        let rec_a = sent
            .iter()
            .find(|r| r.update.entity == wire_a)
            .cloned()
            .expect("revocation for wire_a");
        let rec_b = sent
            .iter()
            .find(|r| r.update.entity == wire_b)
            .cloned()
            .expect("revocation for wire_b");

        // Ack wire_a, drop wire_b -> only wire_b's revocation is resent.
        observer.acknowledge(
            report(vec![(1, true, rec_a), (2, false, rec_b.clone())]),
            Duration::from_millis(50),
        );
        assert!(!observer.identity_ready(wire_a));
        assert!(observer.identity_ready(wire_b));
        assert_eq!(
            observer.queued.len(),
            fixture["expected"]["unacked_resent_records"]
                .as_u64()
                .unwrap() as usize
        );
        assert_eq!(observer.queued[0].update.entity, wire_b);
        assert!(matches!(
            observer.queued[0].delivery,
            Delivery::ObjectivePlacement { appearing: false }
        ));

        // Ack wire_b -> both revocations complete, re-applying queues nothing.
        let resend = std::mem::take(&mut observer.queued);
        observer.acknowledge(
            report(vec![(3, true, resend.into_iter().next().unwrap())]),
            Duration::from_millis(100),
        );
        assert!(!observer.identity_ready(wire_b));
        assert!(observer.queued.is_empty());
        assert_eq!(observer.apply_placed_receiver_retirements(&batch), 0);
    }
}
