//! Regressions for predicted projectile viewer aliases and confirmation boundaries.
//!
//! OpenWatch provenance (read-only comparison):
//! `internal/game/projectiles/projectiles.go:530-605` (`ShotSeen`, `Release`,
//! `HoldsOwnerCreate`). EURYDICE retains per-shot `ProjectileToken` tracking and
//! explicit `Confirmation::{Pending, Arrived, Released}` states per entity ID.

use super::*;

const CONTRACT: &str =
    include_str!("../../../../../../fixtures/behavior/projectile-viewer-alias-v1.json");

fn read_u32(contract: &Json, key: &str) -> u32 {
    u32::try_from(contract["input"][key].as_u64().unwrap()).unwrap()
}

#[test]
fn same_frame_multi_shot_volley_aliases_stay_isolated() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let frame = read_u32(&contract, "shot_frame");
    let report_frame = read_u32(&contract, "report_frame");
    let terminate_tick = read_u32(&contract, "terminate_tick");

    let leases = ProjectileLeases::new(0, frame, [HELIX, CANISTER]).unwrap();
    let original_a = leases.entity(HELIX, frame, 0).unwrap();
    let original_b = leases.entity(CANISTER, frame, 0).unwrap();
    let alias_a = leases.entity(HELIX, report_frame, 0).unwrap();
    let alias_b = leases.entity(CANISTER, report_frame, 0).unwrap();
    assert_ne!(original_a, original_b);
    assert_ne!(alias_a, alias_b);

    let event_a = shot(frame);
    let event_b = ShotEvent {
        raw_state: event_a.raw_state + 1,
        ordinal: 1,
        ..event_a
    };
    let mut tracker = OwnerProjectiles::new(BODY, leases);
    let token_a = tracker.admit(event_a, HELIX, 80).unwrap();
    let token_b = tracker.admit(event_b, CANISTER, 80).unwrap();
    assert_ne!(token_a, token_b);
    assert!(
        tracker.admit(event_a, HELIX, 80).is_none(),
        "duplicate (definition, frame) must not allocate a second token"
    );

    let identity = |instance, state| {
        if instance == event_a.instance && state == event_a.raw_state {
            Some((event_a.activation, event_a.activation_ms))
        } else if instance == event_b.instance && state == event_b.raw_state {
            Some((event_b.activation, event_b.activation_ms))
        } else {
            None
        }
    };
    tracker.owner_sent(1, report_frame, identity, |_, _| true);
    tracker.owner_arrival(1, true);

    let confirms = tracker.advance(report_frame);
    assert_eq!(
        confirms,
        [
            ProjectileDelivery::Confirm {
                token: token_a,
                entity: original_a,
                definition: HELIX,
            },
            ProjectileDelivery::Confirm {
                token: token_a,
                entity: alias_a,
                definition: HELIX,
            },
            ProjectileDelivery::Confirm {
                token: token_b,
                entity: original_b,
                definition: CANISTER,
            },
            ProjectileDelivery::Confirm {
                token: token_b,
                entity: alias_b,
                definition: CANISTER,
            },
        ]
    );

    tracker.create_arrived(token_a, original_a);
    tracker.create_arrived(token_a, alias_a);
    tracker.create_arrived(token_b, original_b);
    tracker.create_arrived(token_b, alias_b);

    // Ending shot A must not disturb shot B's confirmed aliases.
    tracker.flight_ended(token_a, 2, terminate_tick, true);
    let releases = tracker.advance(terminate_tick);
    assert_eq!(releases.len(), 2);
    assert!(releases.iter().all(|delivery| matches!(
        delivery,
        ProjectileDelivery::Destroy { token, .. } if *token == token_a
    )));
    assert!(!tracker.contains(token_a));
    assert!(tracker.contains(token_b));
    assert!(tracker.confirmed_entity(original_b));
    assert!(tracker.confirmed_entity(alias_b));
}

#[test]
fn queued_for_send_is_not_treated_as_peer_owned_entity() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let frame = read_u32(&contract, "shot_frame");

    let leases = ProjectileLeases::new(0, frame, [HELIX]).unwrap();
    let original = leases.entity(HELIX, frame, 0).unwrap();
    let event = shot(frame);
    let mut tracker = OwnerProjectiles::new(BODY, leases);
    let token = tracker.admit(event, HELIX, 80).unwrap();
    tracker.owner_sent(
        1,
        frame,
        |instance, state| {
            (instance == event.instance && state == event.raw_state)
                .then_some((event.activation, event.activation_ms))
        },
        |_, _| true,
    );
    tracker.owner_arrival(1, true);

    assert_eq!(
        tracker.advance(frame),
        [ProjectileDelivery::Confirm {
            token,
            entity: original,
            definition: HELIX,
        }]
    );

    // Equivalent to OpenWatch HoldsOwnerCreate: queued-for-send is still Pending,
    // not peer-owned, until create_arrived acknowledges the create record.
    assert!(!tracker.confirmed_entity(original));
    assert!(tracker.confirmed_entities(token).next().is_none());
    assert!(tracker.confirmation_current(token, original));

    tracker.create_arrived(token, original);
    assert!(tracker.confirmed_entity(original));
    assert_eq!(
        tracker.confirmed_entities(token).collect::<Vec<_>>(),
        vec![original]
    );
}

#[test]
fn stale_ack_does_not_resurrect_terminated_before_create_ack() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let frame = read_u32(&contract, "shot_frame");
    let terminate_tick = read_u32(&contract, "terminate_tick");
    let cancel_frame = read_u32(&contract, "cancel_frame");

    let leases = ProjectileLeases::new(0, frame, [HELIX]).unwrap();
    let original = leases.entity(HELIX, frame, 0).unwrap();
    let cancel_entity = leases.entity(HELIX, cancel_frame, 0).unwrap();
    let mut tracker = OwnerProjectiles::new(BODY, leases);

    // Case 1: flight ends and passes delivery grace before create ack arrives.
    let event = shot(frame);
    let token = tracker.admit(event, HELIX, 80).unwrap();
    tracker.owner_sent(
        1,
        frame,
        |instance, state| {
            (instance == event.instance && state == event.raw_state)
                .then_some((event.activation, event.activation_ms))
        },
        |_, _| true,
    );
    tracker.owner_arrival(1, true);
    assert_eq!(
        tracker.advance(frame),
        [ProjectileDelivery::Confirm {
            token,
            entity: original,
            definition: HELIX,
        }]
    );
    tracker.flight_ended(token, 1, terminate_tick, true);
    let deadline = terminate_tick + DELIVERY_GRACE;
    assert_eq!(
        tracker.advance(deadline),
        [ProjectileDelivery::Destroy {
            token,
            entity: original,
            explosion_frame: None,
            impact_point: None,
            authoritative_explosion: false,
            impact_count: 1,
        }]
    );
    assert!(!tracker.contains(token));
    tracker.create_arrived(token, original);
    assert!(!tracker.confirmed_entity(original));
    assert!(!tracker.confirmation_current(token, original));
    assert!(tracker.advance(deadline + 1).is_empty());

    // Case 2: shot cancelled before create ack arrives.
    let cancel_event = shot(cancel_frame);
    let cancel_token = tracker.admit(cancel_event, HELIX, 80).unwrap();
    tracker.owner_sent(
        2,
        cancel_frame,
        |instance, state| {
            (instance == cancel_event.instance && state == cancel_event.raw_state)
                .then_some((cancel_event.activation, cancel_event.activation_ms))
        },
        |_, _| true,
    );
    tracker.owner_arrival(2, true);
    assert_eq!(
        tracker.advance(cancel_frame),
        [ProjectileDelivery::Confirm {
            token: cancel_token,
            entity: cancel_entity,
            definition: HELIX,
        }]
    );
    let mut cancelled = Vec::new();
    tracker.cancel(cancel_token, &mut cancelled);
    assert_eq!(
        cancelled,
        [ProjectileDelivery::Destroy {
            token: cancel_token,
            entity: cancel_entity,
            explosion_frame: None,
            impact_point: None,
            authoritative_explosion: false,
            impact_count: 1,
        }]
    );
    tracker.create_arrived(cancel_token, cancel_entity);
    assert!(!tracker.contains(cancel_token));
    assert!(!tracker.confirmed_entity(cancel_entity));
    assert!(!tracker.confirmation_current(cancel_token, cancel_entity));
    assert!(tracker.advance(cancel_frame + REPORT_WINDOW).is_empty());
}
