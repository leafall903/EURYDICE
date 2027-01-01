use super::*;
use crate::script_init::Root;
use serde_json::json;

const CONTRACT: &str =
    include_str!("../../../../../../fixtures/behavior/projectile-scripted-prediction-v1.json");

fn authored_leases(event: ShotEvent) -> ProjectileLeases {
    let volley = |index: u16, definition: u64, predicted: bool| {
        json!({
            "pos": index, "rid": index, "uid": index, "state": index, "remote": index,
            "class": "STUStatescriptStateWeaponVolley", "client_only": false, "server_only": false,
            "fields": {
                (crate::schema::fields::IMPACT_SPAWN_OPTIONS): predicted,
                (crate::schema::fields::VOLLEY_EXPLICIT_BURST_FLAG): {
                    "$": "STUConfigVarInt", "m_value": 1
                },
                "m_projectileEntity": {
                    "$": crate::schema::classes::VOLLEY_ENTITY_DEF_WRAPPER,
                    "m_entityDef": format!("0x{definition:016X}")
                }
            }
        })
    };
    let header = json!({
        "m_nodesBitCount": 2, "m_statesBitCount": 2,
        "m_remoteSyncNodesBitCount": 2, "m_syncVarsBitCount": 0
    });
    let bundle = json!({
        "version": 1, "bodies": {}, "missing": [],
        "graphs": [{
            "index": event.graph, "header": header, "items": 3,
            "fields": {}, "containers": {}, "unknown_nodes": [], "entries": [], "sync_vars": [],
            "states": [0, 1, 2], "remote": [0, 1, 2],
            "nodes": [volley(0, CANISTER, true), volley(1, HELIX, true), volley(2, VISOR, false)]
        }, {
            "index": 1, "header": header, "items": 1,
            "fields": {}, "containers": {}, "unknown_nodes": [], "entries": [], "sync_vars": [],
            "states": [0], "remote": [],
            "nodes": [{
                "pos": 0, "rid": 0, "uid": 0, "state": 0, "remote": -1,
                "class": "STUStatescriptStateWait", "client_only": false, "server_only": false,
                "fields": {"m_timeout": 10}
            }]
        }],
        "persistent_projectiles": {
            (format!("0x{CANISTER:016X}")): {
                "components": ["STUStatescriptComponent"], "graphs": [{"graph": 1, "m_75408640": 0}]
            },
            (format!("0x{HELIX:016X}")): {"components": ["STUProjectileVisualComponent"], "graphs": []}
        }
    });
    let graphs = Arc::new(GraphStore::from_json(bundle.to_string().as_bytes()).unwrap());
    let component = Component::start(
        Arc::clone(&graphs),
        event.entity,
        Default::default(),
        vec![Root::new(event.instance, event.graph)],
        event.frame,
        &mut EmptyWorld,
        MAX_INIT_WORK,
    )
    .unwrap();
    ProjectileLeases::from_authored(
        &graphs,
        component.snapshot().unwrap(),
        0,
        event.frame,
        |instance, state, config| {
            component.evaluate_state_config(instance, state, config, &mut EmptyWorld)
        },
    )
    .unwrap()
}

#[test]
fn delayed_introduction_keeps_one_scripted_actor_and_ordinary_aliases() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let input = |key: &str| u32::try_from(contract["input"][key].as_u64().unwrap()).unwrap();
    let expected = &contract["expected"];
    let frame = input("shot_frame");
    let event = ShotEvent {
        raw_state: 0,
        ..shot(frame)
    };
    let leases = authored_leases(event);
    let disabled = leases
        .blocks()
        .iter()
        .filter(|b| b.definition == VISOR)
        .count();
    assert_eq!(json!(disabled), expected["disabled_lease_count"]);
    for (definition, raw_state, key) in [
        (CANISTER, 0, "scripted_confirm_frames"),
        (HELIX, 1, "ordinary_confirm_frames"),
    ] {
        let event = ShotEvent { raw_state, ..event };
        let original = leases.entity(definition, frame, 0).unwrap();
        let mut tracker = OwnerProjectiles::new(BODY, leases.clone());
        let token = tracker.admit(event, definition, 80).unwrap();
        let identity = |instance, state| {
            (instance == event.instance && state == raw_state)
                .then_some((event.activation, event.activation_ms))
        };
        tracker.owner_sent(1, input("lost_frame"), identity, |_, _| true);
        tracker.owner_sent(2, input("introduction_frame"), identity, |_, _| true);
        tracker.owner_sent(3, input("delayed_frame"), identity, |_, _| true);
        tracker.owner_arrival(1, false);
        assert!(tracker.advance(input("delayed_frame")).is_empty());
        tracker.owner_arrival(2, true);
        let confirms = tracker.advance(input("delayed_frame") + 1);
        let ids: Vec<_> = expected[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| {
                let frame = u32::try_from(value.as_u64().unwrap()).unwrap();
                leases.entity(definition, frame, 0).unwrap()
            })
            .collect();
        assert_eq!(confirms.len(), ids.len());
        for (confirm, &entity) in confirms.into_iter().zip(&ids) {
            assert_eq!(
                confirm,
                ProjectileDelivery::Confirm {
                    token,
                    entity,
                    definition
                }
            );
            let update = confirm.update().unwrap();
            assert_eq!(update.entity, entity);
            assert!(
                matches!(update.operation, Some(Operation::Create(c)) if c.definition == definition)
            );
            tracker.create_arrived(token, entity);
        }
        assert_eq!(tracker.original_entity(token), Some(original));
        assert_eq!(tracker.confirmed_entities(token).collect::<Vec<_>>(), ids);
        if definition == CANISTER {
            let end = input("end_tick");
            tracker.flight_ended(token, 1, end, false);
            let releases = tracker.advance(end);
            assert_eq!(json!(releases.len()), expected["scripted_release_count"]);
            assert!(
                matches!(releases.as_slice(), [ProjectileDelivery::Destroy { entity, .. }] if *entity == original)
            );
            assert!(!tracker.contains(token));
            tracker.owner_arrival(3, true);
            assert!(tracker.advance(end + 1).is_empty());
        }
    }
}

#[test]
fn scripted_fallback_keeps_the_primary_after_a_late_report() {
    let event = ShotEvent {
        raw_state: 0,
        ..shot(1000)
    };
    let mut tracker = OwnerProjectiles::new(BODY, authored_leases(event));
    let token = tracker.admit(event, CANISTER, 80).unwrap();
    let entity = tracker.original_entity(token).unwrap();
    let tick = event.frame + UNREPORTED_TICKS;
    assert!(tracker.advance(tick - 1).is_empty());
    assert_eq!(
        tracker.advance(tick),
        [ProjectileDelivery::Confirm {
            token,
            entity,
            definition: CANISTER
        }]
    );
    tracker.create_arrived(token, entity);
    tracker.owner_sent(
        1,
        tick + 1,
        |_, _| Some((event.activation, event.activation_ms)),
        |_, _| true,
    );
    tracker.owner_arrival(1, true);
    assert!(tracker.advance(tick + 2).is_empty());
    assert_eq!(
        tracker.confirmed_entities(token).collect::<Vec<_>>(),
        [entity]
    );
}

#[test]
fn volley_introductions_cannot_capture_another_shots_primary_lease() {
    let contract: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/projectile-primary-reservation-v1.json"
    ))
    .unwrap();
    let input = |key: &str| u32::try_from(contract["input"][key].as_u64().unwrap()).unwrap();
    let first = shot(input("first_frame"));
    let second = ShotEvent {
        ordinal: first.ordinal + 1,
        activation_ms: first.activation_ms,
        ..shot(input("second_frame"))
    };
    let other = ShotEvent {
        raw_state: first.raw_state + 1,
        ..first
    };
    let leases = ProjectileLeases::new(0, first.frame, [HELIX, CANISTER]).unwrap();
    let identity = |instance, state| {
        (instance == first.instance && (state == first.raw_state || state == other.raw_state))
            .then_some((first.activation, first.activation_ms))
    };
    for report_before_admission in [false, true] {
        let mut tracker = OwnerProjectiles::new(BODY, leases.clone());
        let a = tracker.admit(first, HELIX, 80).unwrap();
        let independent = tracker.admit(other, CANISTER, 80).unwrap();
        if report_before_admission {
            tracker.owner_sent(1, second.frame, identity, |_, _| true);
        }
        let b = tracker.admit(second, HELIX, 80).unwrap();
        assert_ne!(a, b);
        assert!(tracker.admit(second, HELIX, 80).is_none());
        if !report_before_admission {
            tracker.owner_sent(1, second.frame, identity, |_, _| true);
        }
        tracker.owner_sent(2, second.frame, identity, |_, _| true);
        tracker.owner_arrival(2, true);
        let creates = tracker.advance(second.frame + 1);
        let mut expected = Vec::new();
        for (token, definition, key) in [
            (a, HELIX, "first_frames"),
            (independent, CANISTER, "independent_frames"),
            (b, HELIX, "second_frames"),
        ] {
            for frame in contract["expected"][key].as_array().unwrap() {
                let frame = u32::try_from(frame.as_u64().unwrap()).unwrap();
                let entity = leases.entity(definition, frame, 0).unwrap();
                expected.push(ProjectileDelivery::Confirm {
                    token,
                    entity,
                    definition,
                });
            }
        }
        assert_eq!(creates, expected);
        for create in creates {
            let ProjectileDelivery::Confirm { token, entity, .. } = create else {
                panic!("unexpected release");
            };
            tracker.create_arrived(token, entity);
        }
        let b_id = tracker.original_entity(b).unwrap();
        let second_end = input("second_ends");
        tracker.flight_ended(b, 1, second_end, false);
        assert!(matches!(
            tracker.advance(second_end).as_slice(),
            [ProjectileDelivery::Destroy { token, entity, .. }] if *token == b && *entity == b_id
        ));
        tracker.owner_arrival(1, true);
        assert!(tracker.advance(second_end + 1).is_empty());
        assert!(!tracker.contains(b));
        assert!(!tracker.confirmed_entity(b_id));
        let first_end = input("first_ends");
        tracker.flight_ended(a, 1, first_end, false);
        tracker.flight_ended(independent, 1, first_end, false);
        let releases = tracker.advance(first_end);
        assert_eq!(releases.len(), expected.len() - 1);
        assert!(releases.iter().all(|release| matches!(
            release,
            ProjectileDelivery::Destroy { token, entity, .. } if *token != b && *entity != b_id
        )));
        assert!(tracker.retire().is_empty());
    }
}
