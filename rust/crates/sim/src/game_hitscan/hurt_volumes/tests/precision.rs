use std::time::Duration;

use super::*;
use crate::{
    commands::Command,
    game_bots::{BOT_ENTITY, Bot},
    game_combat::{PosedHitscan, ShotContext},
    game_combat_messages::CombatNotice,
    game_instance::RETAIL_QUANTA,
};

fn contract() -> Value {
    let data: Value = serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/separated-hurt-regions-v1.json"
    ))
    .unwrap();
    assert_eq!(data["case_id"], "separated-hurt-regions.synthetic.v1");
    data
}

fn hit() -> HitDefinition {
    HitDefinition {
        tags: DamageTags::EMPTY,
        amount: 20.0,
        critical: 2.0,
        falloff: None,
        loadout: None,
    }
}

fn scene(input: &Value, body: u64, yaw: f64) -> PreparedScene {
    let bot = Bot::practice_target(
        BOT_ENTITY,
        1,
        body,
        "Fixture".into(),
        100.0,
        serde_json::from_value(input["feet"].clone()).unwrap(),
        yaw,
        Default::default(),
        0,
    );
    let mut scene = PreparedScene::fixture_for_bots(vec![bot]);
    scene.fixture_set_hurt_volumes(
        HurtVolumeCatalog::from_json(&input["catalog"].to_string()).unwrap(),
    );
    scene
}

#[test]
fn hero_target_settles_the_first_region_even_when_the_ray_reaches_another_bone() {
    let fixture = contract();
    let input = &fixture["input"];
    for (body, yaw, reach, critical) in [
        (2, 0.0, "short_reach", true),
        (2, 0.0, "long_reach", true),
        (2, 180.0, "long_reach", false),
        (3, 0.0, "long_reach", false),
    ] {
        let mut scene = scene(input, body, yaw);
        let (room, queries) = scene.bot_simulation();
        let tick = 1000;
        let result = room
            .hitscan(
                &queries,
                PosedHitscan {
                    ray_category: None,
                    source: 0xa000_0101,
                    origin: serde_json::from_value(input["origin"].clone()).unwrap(),
                    direction: [0.0, 0.0, 1.0],
                    command: Command {
                        frame: tick,
                        ..Command::default()
                    },
                    shot_frame: tick,
                    reach: input[reach].as_f64().unwrap(),
                    hit: hit(),
                    knockback: None,
                },
                ShotContext {
                    team: 0,
                    quanta: RETAIL_QUANTA,
                    tick,
                    now: Duration::ZERO,
                },
                |wire| wire == BOT_ENTITY,
            )
            .unwrap()
            .unwrap();
        let key = if critical {
            "direct_head"
        } else {
            "direct_body"
        };
        let dealt = fixture["expected"][key].as_f64().unwrap();
        assert_eq!(result.damage.amount, dealt);
        assert_eq!(room.body_healths().unwrap()[&BOT_ENTITY], 100.0 - dealt);
        assert_eq!(
            result.notices[0],
            Some(CombatNotice::Hit {
                target: BOT_ENTITY,
                dealt,
                critical,
                killed: false,
                shot_frame: tick,
            })
        );
    }
}

#[test]
fn separated_bone_contact_respects_occlusion_and_projectile_radius() {
    let fixture = contract();
    let input = &fixture["input"];
    let mut scene = scene(input, 2, 0.0);
    let (room, queries) = scene.bot_simulation();
    let bot = room.bodies().unwrap().next().unwrap();
    let pose = queries.hurt_pose(bot.spawn.body, queries.target(bot));
    let origin = serde_json::from_value(input["origin"].clone()).unwrap();
    let direction = [0.0, 0.0, 1.0];
    let shot = HitscanShot::with_direction(
        origin,
        direction,
        input["long_reach"].as_f64().unwrap(),
        hit(),
    );
    let resolve = |wall: &str| {
        shot.resolve_combat([(BOT_ENTITY, pose.clone())], |_, _, _| {
            Ok(Some(input[wall].as_f64().unwrap()))
        })
        .unwrap()
    };
    assert!(resolve("near_wall").is_none());
    let impact = resolve("intervening_wall").unwrap();
    let first = fixture["expected"]["first_contact"].as_f64().unwrap();
    assert!((impact.distance - first).abs() < 1e-8);
    assert!(impact.critical);
    let mut flight = ProjectileFlight::new(
        ProjectileBallistics {
            speed: 600.0,
            lifetime: 0.5,
            max_distance: None,
            sticks_on_impact: false,
            terrain_rebound: None,
            terrain_radius: 0.0,
            radius: input["projectile_radius"].as_f64().unwrap(),
            definition: None,
            direct: Some(hit()),
            blast: None,
        },
        origin,
        direction,
        None,
    )
    .unwrap();
    let end = flight
        .advance_combat(1, &[(BOT_ENTITY, pose)], None, |_, _, _, _| Ok(None))
        .unwrap()
        .unwrap();
    assert_eq!(end.impacts.len(), 1);
    let direct = &end.impacts[0];
    assert!(direct.critical);
    assert!(direct.distance < first);
    assert_eq!(
        direct.damage,
        fixture["expected"]["direct_head"].as_f64().unwrap()
    );
}

#[test]
fn uncalibrated_height_does_not_override_active_head_protection() {
    let fixture = contract();
    let input = &fixture["input"];
    let shape = &input["uncalibrated"];
    let pose = HurtPose::from(TargetPose {
        feet: serde_json::from_value(input["feet"].clone()).unwrap(),
        eye: shape["eye"].as_f64().unwrap(),
        radius: shape["radius"].as_f64().unwrap(),
        height: shape["height"].as_f64().unwrap(),
    });
    let shot = HitscanShot::with_direction(
        serde_json::from_value(shape["upper_ray"].clone()).unwrap(),
        [0.0, 0.0, 1.0],
        input["long_reach"].as_f64().unwrap(),
        hit(),
    );
    for (protected, key) in [(true, "direct_body"), (false, "direct_head")] {
        let target = pose.clone().with_stance(SkeletalStance {
            yaw: 0,
            speed: 0.0,
            crouched: false,
            head_protected: protected,
            posture: HurtPosture::Standard,
        });
        let impact = shot
            .resolve_combat([(BOT_ENTITY, target)], |_, _, _| Ok(None))
            .unwrap()
            .unwrap();
        assert_eq!(impact.critical, !protected);
        assert_eq!(impact.damage, fixture["expected"][key].as_f64().unwrap());
    }
}
