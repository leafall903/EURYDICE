use super::*;

const CONTRACT: &str = include_str!(
    "../../../../../../fixtures/behavior/projectile-authoritative-alias-impact-v1.json"
);

#[test]
fn one_authoritative_impact_survives_alias_reordering_and_grace_expiry() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let input = &contract["input"];
    let expected = &contract["expected"];
    let read = |key: &str| u32::try_from(input[key].as_u64().unwrap()).unwrap();
    let point: [f32; 3] = serde_json::from_value(input["point"].clone()).unwrap();
    let count = read("impacts");
    let impact = read("contact");
    let deadline = impact + DELIVERY_GRACE;
    let leases = ProjectileLeases::new(0, read("shot"), [HELIX]).unwrap();
    let mut tracker = OwnerProjectiles::new(BODY, leases);
    for (i, (first, second)) in [
        (impact, impact),
        (impact, impact + 1),
        (impact + 1, impact),
        (deadline, deadline),
        (deadline, impact),
        (impact, deadline),
    ]
    .into_iter()
    .enumerate()
    {
        let delta = u32::try_from(i).unwrap() * (DELIVERY_GRACE + REPORT_WINDOW);
        let event = shot(read("shot") + delta);
        let token = tracker.admit(event, HELIX, 80).unwrap();
        tracker.owner_sent(
            i as u32,
            event.frame + read("alias_delay"),
            |_, _| Some((event.activation, event.activation_ms)),
            |_, _| true,
        );
        tracker.owner_arrival(i as u32, true);
        let creates = tracker.advance(impact + delta);
        let [
            ProjectileDelivery::Confirm {
                entity: original, ..
            },
            ProjectileDelivery::Confirm { entity: alias, .. },
        ] = creates.as_slice()
        else {
            panic!("missing confirmation for one owner prediction: {creates:?}");
        };
        assert_eq!(tracker.original_entity(token), Some(*original));
        assert_ne!(original, alias);
        tracker.flight_ended_at_with_explosion_and_impacts(
            token,
            2,
            impact + delta,
            true,
            Some(point),
            true,
            count,
        );
        let mut releases = Vec::new();
        for tick in [impact, impact + 1, deadline] {
            if tick == first {
                tracker.create_arrived(token, *original);
            }
            if tick == second {
                tracker.create_arrived(token, *alias);
            }
            releases.extend(tracker.advance(tick + delta));
        }
        assert!(!tracker.contains(token));
        assert_eq!(
            releases.len() as u64,
            expected["destroys"].as_u64().unwrap()
        );
        let mut world = Vec::new();
        let mut suppressed = Vec::new();
        for &release in &releases {
            let ProjectileDelivery::Destroy {
                entity,
                explosion_frame: Some(frame),
                impact_point: Some(position),
                impact_count,
                ..
            } = release
            else {
                panic!("unexpected terminal delivery: {release:?}");
            };
            assert_eq!(position, point);
            assert_eq!(impact_count, count);
            let wire = release.update().unwrap().ch2.unwrap();
            if wire == projectile_wire::release_at(frame, point, count).unwrap() {
                world.push(entity);
            } else {
                assert_eq!(
                    wire,
                    projectile_wire::release_suppressed(frame, count).unwrap()
                );
                suppressed.push(entity);
            }
        }
        assert_eq!(
            world.len() as u64,
            expected["world_releases"].as_u64().unwrap()
        );
        assert_eq!(
            suppressed.len() as u64,
            expected["suppressed_releases"].as_u64().unwrap()
        );
        assert_eq!(world, [if first <= second { *original } else { *alias }]);
        assert_eq!(
            suppressed,
            [if first <= second { *alias } else { *original }]
        );
        assert!(tracker.advance(deadline + delta + 1).is_empty());
    }
}

#[test]
fn unconfirmed_primary_does_not_consume_the_final_alias_impact() {
    let contract: Json = serde_json::from_str(CONTRACT).unwrap();
    let input = &contract["input"];
    let event = shot(input["shot"].as_u64().unwrap() as u32);
    let impact = input["contact"].as_u64().unwrap() as u32;
    let point: [f32; 3] = serde_json::from_value(input["point"].clone()).unwrap();
    let count = input["impacts"].as_u64().unwrap() as u32;
    let later = event.frame + input["alias_delay"].as_u64().unwrap() as u32;
    let leases = ProjectileLeases::new(0, event.frame, [HELIX]).unwrap();
    let alias = leases.entity(HELIX, later, 0).unwrap();
    let mut tracker = OwnerProjectiles::new(BODY, leases);
    let token = tracker.admit(event, HELIX, 80).unwrap();
    tracker.owner_sent(
        1,
        later,
        |_, _| Some((event.activation, event.activation_ms)),
        |_, _| true,
    );
    tracker.owner_arrival(1, true);
    assert_eq!(tracker.advance(impact).len(), 2);
    tracker.flight_ended_at_with_explosion_and_impacts(
        token,
        2,
        impact,
        true,
        Some(point),
        true,
        count,
    );
    tracker.create_arrived(token, alias);
    let releases = tracker.advance(impact + DELIVERY_GRACE);
    assert_eq!(releases.len(), 2);
    assert!(releases[0].update().unwrap().ch2.is_none());
    let last = releases[1].update().unwrap();
    assert_eq!(last.entity, alias);
    assert_eq!(
        last.ch2,
        Some(
            projectile_wire::release_at(
                projectile_wire::release_frame(
                    impact + DELIVERY_GRACE,
                    projectile_wire::BUILD_104319_RELEASE_FRAME_WINDOW
                ),
                point,
                count
            )
            .unwrap()
        )
    );
    assert!(!tracker.contains(token));
}
