use super::*;
use crate::{
    commands::Command,
    contact_world::ContactWorld,
    game_clock::TICK_PERIOD,
    game_replication::{BodyStep, OwnerBodyRuntime},
    mover::Mover,
    mover_settings::{MoverCatalog, MoverSettings},
    script_init::{DeflectState, HitTags, InitFault, Snapshot},
    script_player::fixture_body_factory,
    script_snapshot_wire::SnapshotEncoder,
    vitals::{Damage, Death, Vitals},
};
use serde_json::{Value as Json, json};

mod owner_fuses;

// The authored VM publishes this exact control API. Keep all health and
// damage processing in the real body runtime and room production path.
struct Deflector(Box<dyn OwnerBodyRuntime>, DeflectState);
impl OwnerBodyRuntime for Deflector {
    fn receive_applied_damage(
        &mut self,
        damage: crate::game_combat::AppliedDamage,
    ) -> std::io::Result<()> {
        self.0.receive_applied_damage(damage)
    }
    fn begin_state(&mut self, instance: u16, raw: u16) -> Result<(), InitFault> {
        self.0.begin_state(instance, raw)
    }
    fn receive_room_message(
        &mut self,
        sender: u32,
        message: crate::script_init::RoomMessage,
    ) -> Result<usize, InitFault> {
        self.0.receive_room_message(sender, message)
    }
    fn receive_host_event(
        &mut self,
        event: crate::script_init::HostEvent,
        context: crate::script_init::HostHealthContext,
    ) -> Result<usize, InitFault> {
        self.0.receive_host_event(event, context)
    }
    fn receive_authored_hit_feedback(
        &mut self,
        event: crate::script_init::HostEvent,
        context: &crate::script_init::HostHealthContext,
        variant: f32,
    ) -> Result<usize, InitFault> {
        self.0
            .receive_authored_hit_feedback(event, context, variant)
    }
    fn receive_authored_elimination_feedback(
        &mut self,
        target: Arc<crate::script_init::HealthTargetFacts>,
    ) -> Result<usize, InitFault> {
        self.0.receive_authored_elimination_feedback(target)
    }
    fn deflect_state(&self) -> Option<DeflectState> {
        Some(self.1)
    }
    fn snapshot(&self) -> Option<&Snapshot> {
        self.0.snapshot()
    }
    fn encoder(&self) -> SnapshotEncoder<'_> {
        self.0.encoder()
    }
    fn advance(&mut self, c: Command, m: &Mover, s: BodyStep) -> std::io::Result<()> {
        self.0.advance(c, m, s)
    }
    fn frame_ms(&self) -> u32 {
        self.0.frame_ms()
    }
    fn vitals(&self) -> Option<&Vitals> {
        self.0.vitals()
    }
    fn take_vitals(&mut self) -> Option<Vitals> {
        self.0.take_vitals()
    }
    fn heal(&mut self, amount: f64) -> f64 {
        self.0.heal(amount)
    }
    fn receive_damage(&mut self, amount: f64, source: Death, tags: &HitTags) -> Damage {
        self.0.receive_damage(amount, source, tags)
    }
    fn publish_death(
        &mut self,
        killer: u32,
        impact: Option<&Impact>,
        source: Option<DeathSourceFacts>,
    ) -> Result<(), InitFault> {
        self.0.publish_death(killer, impact, source)
    }
    fn take_health_update(&mut self) -> Option<crate::world::Component> {
        self.0.take_health_update()
    }
}

fn fixture() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/deflect-aimed-trajectory-v1.json"
    ))
    .unwrap()
}

fn setup(case: &Json) -> (RoomSimulation, [BodyId; 3]) {
    setup_bodies(case, ["shooter", "deflector", "aimed_target"])
}

fn setup_bodies<const N: usize>(case: &Json, keys: [&str; N]) -> (RoomSimulation, [BodyId; N]) {
    let (factory, spawn) = fixture_body_factory();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    let ids = std::array::from_fn(|i| BodyId {
        entity: spawn.entity + i as u32,
        generation: 1,
    });
    for (index, key) in keys.into_iter().enumerate() {
        let point: Vec3 = serde_json::from_value(case["input"][key].clone()).unwrap();
        let yaw = if index == 1 {
            case["input"]["deflector_yaw"].as_i64().unwrap() as i32
        } else {
            0
        };
        let mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).unwrap()),
            point,
            yaw,
            0x18,
        )
        .unwrap();
        let mut owner_spawn = spawn;
        owner_spawn.entity = ids[index].entity;
        owner_spawn.controller += index as u32;
        owner_spawn.slot = index as u8;
        owner_spawn.pose = mover.pose();
        let runtime: Box<dyn OwnerBodyRuntime> = Box::new(factory.start(owner_spawn).unwrap());
        let runtime: Box<dyn OwnerBodyRuntime> = if index == 1 {
            Box::new(Deflector(
                runtime,
                DeflectState {
                    reflect: case["input"]["reflect"].as_bool().unwrap_or(true),
                    half_angle_deg: 90.,
                    range: case["input"]["range"].as_f64().unwrap_or_default(),
                    width: case["input"]["width"].as_f64().unwrap_or_default(),
                },
            ))
        } else {
            runtime
        };
        room.spawn_player_body(PlayerBodyState::new(
            ids[index],
            owner_spawn.controller,
            index as u8,
            if index == 1 { 0 } else { 1 },
            crate::game_heroes::SOLDIER,
            mover,
            Some(runtime),
            FIXTURE_CONTEXT.tick,
            None,
        ))
        .unwrap();
    }
    (room, ids)
}

fn wall(case: &Json, enabled: bool) -> crate::collision_scene::CollisionScene {
    use crate::collision_cache::{CollisionCache, Mesh, Triangle};
    if !enabled {
        return fixture_ground();
    }
    let x = case["input"]["wall_x"].as_f64().unwrap() as f32;
    let cache = CollisionCache {
        header: serde_json::from_value(
            json!({"meshes":[[4,2]],"hulls":0,"models":0,"placements":0,"identifiers":[]}),
        )
        .unwrap(),
        meshes: vec![Mesh {
            vertices: vec![[x, 0., -20.], [x, 5., -20.], [x, 5., 1.], [x, 0., 1.]],
            triangles: vec![
                Triangle {
                    corners: [0, 1, 2],
                    wings: [-1; 3],
                    mask: 0x18,
                    surface: 0,
                },
                Triangle {
                    corners: [0, 2, 3],
                    wings: [-1; 3],
                    mask: 0x18,
                    surface: 0,
                },
            ],
        }],
        hulls: vec![],
        models: vec![],
        placements: vec![],
    };
    crate::collision_scene::CollisionScene::movement_probe(&cache, &Default::default()).unwrap()
}

fn health(room: &RoomSimulation, id: BodyId) -> f64 {
    room.player_body(id).unwrap().vitals().unwrap().total()
}

fn matrix_case() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/projectile-matrix-contact-v1.json"
    ))
    .unwrap()
}

fn hitscan_case() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/hitscan-defense-contact-v1.json"
    ))
    .unwrap()
}

fn encounter_ray(case: &Json) -> HitscanShot {
    let input = &case["input"];
    let mut origin: Vec3 = serde_json::from_value(input["shooter"].clone()).unwrap();
    origin[1] += 1.0;
    HitscanShot {
        origin,
        direction: [1.0, 0.0, 0.0],
        reach: input["reach"].as_f64().unwrap(),
        hit: HitDefinition {
            tags: HitTags::EMPTY,
            amount: input["damage"].as_f64().unwrap(),
            critical: 1.0,
            loadout: None,
            falloff: None,
        },
    }
}

#[test]
fn npc_hitscan_respects_matrix_team_actor_and_terrain_order() {
    use crate::game_combat::combat_settlement::npc_hitscan::NpcRayContext;

    let movers = fixture_movers();
    for (friendly, near_actor, near_wall) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let mut case = hitscan_case();
        if near_actor {
            case["input"]["aimed_target"][0] = case["input"]["wall_x"].clone();
        }
        let (mut room, ids) = setup(&case);
        let team = u8::from(!friendly);
        room.player_body_mut(ids[0]).unwrap().team = team;
        room.player_body_mut(ids[2]).unwrap().team = 1 - team;
        let ground = wall(&case, near_wall);
        let queries = BotQueries::new(false, &movers, &ground, None);
        let targets = room
            .npc_weapon_targets(&queries, FIXTURE_CONTEXT.tick)
            .unwrap();
        let context = NpcRayContext {
            source: ids[0].entity,
            team,
            tick: FIXTURE_CONTEXT.tick,
            now: FIXTURE_CONTEXT.now,
            targets: &targets,
        };
        let scale = case["input"]["scale"].as_f64().unwrap();
        let hit = room
            .resolve_npc_hitscan(&queries, &context, encounter_ray(&case), &|n| n * scale)
            .unwrap();
        let events = room.debug_defense_events();
        let (rays, truncated) = room.spatial().debug_rays.snapshot();
        assert!(!truncated);
        assert_eq!(rays.len(), 1);
        let expected = case["expected"]["adjusted_damage"].as_f64().unwrap();
        if friendly || near_actor {
            let hit = hit.unwrap();
            assert_eq!(hit.target, ids[2].entity);
            assert_eq!(hit.amount, expected);
            assert_eq!(
                hit.impact.unwrap().damage,
                case["input"]["damage"].as_f64().unwrap()
            );
            assert!(events.is_empty());
            assert_eq!(rays[0].hit, "actor");
        } else if near_wall {
            assert!(hit.is_none() && events.is_empty());
            assert_eq!(rays[0].hit, "world");
        } else {
            assert!(hit.is_none());
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].defender, ids[1].entity);
            assert_eq!(events[0].damage, expected);
            assert!(!events[0].is_projectile);
            assert_eq!(rays[0].hit, "absorbed");
            let entry: Vec3 =
                serde_json::from_value(case["expected"]["matrix_entry"].clone()).unwrap();
            assert_eq!(rays[0].end, entry);
        }
    }
}

#[test]
fn hitscan_starting_inside_matrix_keeps_zero_contact_reach() {
    let movers = fixture_movers();
    let ground = fixture_ground();
    let queries = BotQueries::new(false, &movers, &ground, None);
    for active in [true, false] {
        let mut case = hitscan_case();
        case["input"]["shooter"][0] = case["input"]["inside_x"].clone();
        if !active {
            case["input"]["width"] = json!(0);
        }
        let (mut room, ids) = setup(&case);
        room.player_body_mut(ids[2]).unwrap().team = 0;
        let before = health(&room, ids[2]);
        let ray = encounter_ray(&case);
        let _ = room
            .hitscan(
                &queries,
                PosedHitscan {
                    ray_category: None,
                    source: ids[0].entity,
                    origin: ray.origin,
                    direction: ray.direction,
                    command: Command {
                        frame: FIXTURE_CONTEXT.tick,
                        ..Default::default()
                    },
                    shot_frame: FIXTURE_CONTEXT.tick,
                    reach: ray.reach,
                    hit: ray.hit,
                    knockback: None,
                },
                ShotContext {
                    team: 1,
                    ..FIXTURE_CONTEXT
                },
                |_| true,
            )
            .unwrap();
        let events = room.debug_defense_events();
        if active {
            assert_eq!(health(&room, ids[2]), before);
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].point, ray.origin);
        } else {
            assert!(events.is_empty());
            assert_eq!(health(&room, ids[2]), before - ray.hit.amount);
        }
    }
}

fn matrix_flight(case: &Json, room: &mut RoomSimulation, source: BodyId, team: u8, healing: bool) {
    let input = &case["input"];
    let mut origin: Vec3 = serde_json::from_value(input["shooter"].clone()).unwrap();
    origin[1] += 1.0;
    let flight = ProjectileFlight::new(
        ProjectileBallistics {
            speed: input["travel"].as_f64().unwrap() / TICK_PERIOD.as_secs_f64(),
            lifetime: input["lifetime_ticks"].as_f64().unwrap() * TICK_PERIOD.as_secs_f64(),
            max_distance: None,
            radius: 0.0,
            terrain_radius: 0.0,
            sticks_on_impact: false,
            terrain_rebound: None,
            definition: None,
            direct: Some(HitDefinition {
                tags: HitTags::EMPTY,
                amount: input["damage"].as_f64().unwrap(),
                critical: 1.0,
                falloff: None,
                loadout: None,
            }),
            blast: None,
        },
        origin,
        [1.0, 0.0, 0.0],
        Some(FIXTURE_CONTEXT.tick),
    )
    .unwrap()
    .with_target_policy(crate::game_hitscan::HitTargetPolicy {
        healing,
        ..Default::default()
    });
    room.spawn_stock_shots(vec![
        crate::game_combat::observed_projectiles::StockShotBatch {
            flights: vec![crate::script_enemy::EnemyProjectile {
                source: source.entity,
                team,
                flight,
                damage_tags: Arc::from([]),
                split: None,
            }],
            presentation: None,
        },
    ]);
}

fn fixture_movers() -> MoverCatalog {
    MoverCatalog::with_entries([
        (
            crate::mover_settings::SOLDIER_BODY,
            MoverSettings::default(),
        ),
        (0x0400_0000_0000_1403, MoverSettings::default()),
    ])
}

#[test]
fn npc_flight_matrix_protects_a_teammate_without_overriding_nearer_contacts() {
    let movers = fixture_movers();
    for (friendly, near_actor, near_wall) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let mut case = matrix_case();
        if near_actor {
            case["input"]["aimed_target"][0] = case["input"]["wall_x"].clone();
        }
        let (mut room, ids) = setup(&case);
        let team = u8::from(!friendly);
        room.player_body_mut(ids[0]).unwrap().team = team;
        room.player_body_mut(ids[2]).unwrap().team = 1 - team;
        let ground = wall(&case, near_wall);
        let queries = BotQueries::new(false, &movers, &ground, None);
        matrix_flight(&case, &mut room, ids[0], team, false);
        let mut damage = Vec::new();
        for offset in 1..=2 {
            room.advance_enemy_projectiles(&queries, FIXTURE_CONTEXT.tick + offset, &mut damage)
                .unwrap();
            assert!(room.enemy_projectile_entities_ordered().is_empty());
        }
        let events = room.debug_defense_events();
        let expected = &case["expected"];
        if friendly || near_actor {
            assert_eq!(json!(damage.len()), expected["unprotected_damage_events"]);
            assert_eq!(damage[0].target, ids[2].entity);
            assert_eq!(damage[0].amount, case["input"]["damage"].as_f64().unwrap());
            assert!(events.is_empty());
        } else if near_wall {
            assert!(damage.is_empty() && events.is_empty());
        } else {
            assert_eq!(json!(damage.len()), expected["absorbed_damage_events"]);
            assert_eq!(json!(events.len()), expected["absorption_count"]);
            assert_eq!(events[0].kind, "absorbed");
            assert_eq!(events[0].source, ids[0].entity);
            assert_eq!(events[0].defender, ids[1].entity);
            assert!(events[0].is_projectile);
            assert_eq!(events[0].damage, case["input"]["damage"].as_f64().unwrap());
            let point: Vec3 = serde_json::from_value(expected["absorption_point"].clone()).unwrap();
            assert_eq!(events[0].point, point);
        }
    }
}

#[test]
fn npc_non_absorbable_or_missed_matrix_flight_survives_until_expiry() {
    let movers = fixture_movers();
    let ground = fixture_ground();
    let queries = BotQueries::new(false, &movers, &ground, None);
    for healing in [false, true] {
        let mut case = matrix_case();
        case["input"]["aimed_target"][2] = json!(-4);
        if !healing {
            case["input"]["deflector"][2] = json!(-20);
        }
        let (mut room, ids) = setup(&case);
        matrix_flight(&case, &mut room, ids[0], 1, healing);
        let mut damage = Vec::new();
        for offset in 1..=2 {
            room.advance_enemy_projectiles(&queries, FIXTURE_CONTEXT.tick + offset, &mut damage)
                .unwrap();
            assert_eq!(
                room.enemy_projectile_entities_ordered().is_empty(),
                offset == 2
            );
            assert!(room.debug_defense_events().is_empty() && damage.is_empty());
        }
    }
}

fn run_projectile(blocked: bool) {
    let case = fixture();
    let (mut room, ids) = setup(&case);
    let ground = wall(&case, blocked);
    let movers = fixture_movers();
    let queries = BotQueries::new(false, &movers, &ground, None);
    let mut context = ShotContext {
        team: 1,
        ..FIXTURE_CONTEXT
    };
    let mut launch = flight_fixture(ids[0], case["input"]["speed"].as_f64().unwrap());
    let token = launch.token;
    let mut point: Vec3 = serde_json::from_value(case["input"]["shooter"].clone()).unwrap();
    point[1] += 1.;
    let damage = case["input"]["damage"].as_f64().unwrap();
    launch.flight = ProjectileFlight::new(
        ProjectileBallistics {
            speed: case["input"]["speed"].as_f64().unwrap(),
            lifetime: 3.,
            max_distance: None,
            radius: 0.,
            terrain_radius: 0.,
            definition: Some(0x0400_0000_0000_072c),
            sticks_on_impact: false,
            terrain_rebound: None,
            direct: Some(HitDefinition {
                tags: HitTags::EMPTY,
                amount: damage,
                loadout: Some(0x0b40_0000_0000_0234),
                critical: 1.,
                falloff: None,
            }),
            blast: None,
        },
        point,
        [0., 0., 1.],
        Some(context.tick),
    )
    .unwrap();
    let before = ids.map(|id| health(&room, id));
    let mut launches = vec![launch];
    let mut observed_continuation = false;
    let mut terminal = Vec::new();
    let mut kill_feed = Vec::new();
    for offset in 1..=case["input"]["ticks"].as_u64().unwrap() as u32 {
        context.tick = FIXTURE_CONTEXT.tick + offset;
        context.now = FIXTURE_CONTEXT.now + TICK_PERIOD * offset;
        let (outcomes, hits) = room
            .advance_projectiles(
                &queries,
                7,
                ids[0],
                std::mem::take(&mut launches),
                context,
                |_| true,
            )
            .unwrap();
        assert_eq!(
            health(&room, ids[0]),
            before[0],
            "a reflection must never apply immediate fake damage to the original shooter"
        );
        assert_eq!(
            health(&room, ids[1]),
            before[1],
            "deflector remains protected"
        );
        if offset == 12 {
            assert!(
                outcomes.is_empty(),
                "transport cannot complete the projectile at the reflection point"
            );
            assert_eq!(
                health(&room, ids[2]),
                before[2],
                "the aimed target is reached after actual flight time"
            );
            observed_continuation = true;
        }
        terminal.extend(outcomes);
        for hit in hits {
            for notice in hit.notices.into_iter().flatten() {
                if let crate::game_combat_messages::CombatNotice::Elimination {
                    killer,
                    victim,
                    loadout,
                    ..
                } = notice
                {
                    kill_feed.push((killer, victim, loadout));
                }
            }
        }
    }
    assert!(observed_continuation);
    assert_eq!(
        terminal.len(),
        1,
        "one terminal outcome after reflected wall/actor contact"
    );
    assert!(
        matches!(terminal[0], FlightOutcome::Ended { token: observed, impact: true, .. } if observed == token)
    );
    if blocked {
        assert!(kill_feed.is_empty());
        assert_eq!(
            health(&room, ids[2]),
            before[2],
            "the reflected ray must obey a wall between Genji and the aimed target"
        );
    } else {
        assert_eq!(
            kill_feed,
            vec![(ids[1].entity, ids[2].entity, 0x0b40_0000_0000_0234)],
            "reflected kill feed retains the actual weapon and credits Genji"
        );
        let vitals = room.player_body(ids[2]).unwrap().vitals().unwrap();
        assert_eq!(vitals.total(), 0.);
        assert_eq!(
            vitals.death().unwrap().killer,
            ids[1].entity,
            "kill credit follows the deflector, independently of the transport owner"
        );
    }
}

#[test]
fn deflect_projectile_continues_toward_aimed_third_actor_with_deflector_credit() {
    run_projectile(false)
}

#[test]
fn deflect_projectile_continues_until_a_wall_and_cannot_damage_through_it() {
    run_projectile(true)
}

#[test]
fn deflect_hitscan_resolves_the_aimed_third_actor_and_obeys_walls() {
    for blocked in [false, true] {
        let case = fixture();
        let (mut room, ids) = setup(&case);
        let ground = wall(&case, blocked);
        let movers = fixture_movers();
        let queries = BotQueries::new(false, &movers, &ground, None);
        let mut origin: Vec3 = serde_json::from_value(case["input"]["shooter"].clone()).unwrap();
        origin[1] += 1.;
        let before = ids.map(|id| health(&room, id));
        let _ = room
            .hitscan(
                &queries,
                PosedHitscan {
                    ray_category: None,
                    source: ids[0].entity,
                    origin,
                    direction: [0., 0., 1.],
                    command: Command {
                        frame: FIXTURE_CONTEXT.tick,
                        ..Default::default()
                    },
                    shot_frame: FIXTURE_CONTEXT.tick,
                    reach: 50.,
                    hit: HitDefinition {
                        tags: HitTags::EMPTY,
                        amount: 250.,
                        critical: 1.,
                        loadout: Some(0x0b40_0000_0000_0234),
                        falloff: None,
                    },
                    knockback: None,
                },
                ShotContext {
                    team: 1,
                    ..FIXTURE_CONTEXT
                },
                |_| true,
            )
            .unwrap();
        assert_eq!(health(&room, ids[0]), before[0]);
        assert_eq!(health(&room, ids[1]), before[1]);
        if blocked {
            assert_eq!(health(&room, ids[2]), before[2]);
        } else {
            assert_eq!(health(&room, ids[2]), 0.);
            assert_eq!(
                room.player_body(ids[2])
                    .unwrap()
                    .vitals()
                    .unwrap()
                    .death()
                    .unwrap()
                    .killer,
                ids[1].entity
            );
        }
    }
}

#[test]
fn deflect_npc_projectile_uses_the_same_aimed_trajectory_and_wall_limit() {
    for blocked in [false, true] {
        let case = fixture();
        let (mut room, ids) = setup(&case);
        let ground = wall(&case, blocked);
        let movers = fixture_movers();
        let queries = BotQueries::new(false, &movers, &ground, None);
        let mut point: Vec3 = serde_json::from_value(case["input"]["shooter"].clone()).unwrap();
        point[1] += 1.;
        let flight = ProjectileFlight::new(
            ProjectileBallistics {
                speed: 60.,
                lifetime: 3.,
                max_distance: None,
                radius: 0.,
                terrain_radius: 0.,
                sticks_on_impact: false,
                terrain_rebound: None,
                definition: Some(0x0400_0000_0000_072c),
                direct: Some(HitDefinition {
                    tags: HitTags::EMPTY,
                    amount: 250.,
                    critical: 1.,
                    falloff: None,
                    loadout: Some(0x0b40_0000_0000_0234),
                }),
                blast: None,
            },
            point,
            [0., 0., 1.],
            Some(FIXTURE_CONTEXT.tick),
        )
        .unwrap();
        let order = room.alloc_ecs_order();
        room.world.spawn((
            crate::script_enemy::EnemyProjectile {
                source: ids[0].entity,
                team: 1,
                flight,
                damage_tags: Arc::from([]),
                split: None,
            },
            EnemyFlightOrderComponent(order),
        ));
        let mut damage = Vec::new();
        for offset in 1..=70 {
            room.advance_enemy_projectiles(&queries, FIXTURE_CONTEXT.tick + offset, &mut damage)
                .unwrap();
            assert!(
                damage.iter().all(|hit| hit.target == ids[2].entity),
                "a reflection never creates direct damage against the old source"
            );
            if offset == 12 {
                assert_eq!(
                    room.enemy_projectile_entities_ordered().len(),
                    1,
                    "NPC projectile remains alive during the physical return"
                );
                assert!(damage.is_empty());
            }
        }
        if blocked {
            assert!(damage.is_empty());
        } else {
            assert_eq!(damage.len(), 1);
            assert_eq!(
                (damage[0].source, damage[0].target, damage[0].amount),
                (ids[1].entity, ids[2].entity, 250.)
            );
            assert_eq!(
                damage[0].impact.unwrap().loadout,
                Some(0x0b40_0000_0000_0234)
            );
        }
    }
}

#[test]
fn piercing_hits_before_absorption_are_independent_of_tick_partition() {
    let contract: Json = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/piercing-before-absorption-v1.json"
    ))
    .unwrap();
    let input = &contract["input"];
    let expected = &contract["expected"];
    let movers = fixture_movers();
    let ground = fixture_ground();
    let queries = BotQueries::new(false, &movers, &ground, None);
    let speed = input["distance_per_tick"].as_f64().unwrap() / TICK_PERIOD.as_secs_f64();
    let damage = input["damage"].as_f64().unwrap();
    let mut tags = HitTags::EMPTY;
    assert!(tags.push(crate::script_graph::asset_guid(&input["tag"]).unwrap()));
    let hit = HitDefinition {
        tags,
        amount: damage,
        critical: 1.0,
        loadout: None,
        falloff: None,
    };
    for (friendly, key) in [(false, "enemy_field_hits"), (true, "friendly_field_hits")] {
        for offsets in [&[4_u32][..], &[1, 2, 3, 4][..]] {
            let (mut room, ids) = setup_bodies(&contract, ["shooter", "deflector", "near", "far"]);
            let [owner, defender, near, far] = ids;
            room.player_body_mut(defender).unwrap().team = u8::from(friendly);
            room.player_body_mut(near).unwrap().team = 0;
            room.player_body_mut(far).unwrap().team = 0;
            let before = ids.map(|id| health(&room, id));
            let mut launch = flight_fixture(owner, speed);
            let token = launch.token;
            launch.launch_frame = FIXTURE_CONTEXT.tick;
            let mut origin: Vec3 = serde_json::from_value(input["shooter"].clone()).unwrap();
            origin[1] += 1.0;
            launch.flight = ProjectileFlight::new(
                ProjectileBallistics {
                    speed,
                    lifetime: 1.0,
                    max_distance: Some(input["travel_limit"].as_f64().unwrap()),
                    radius: 0.0,
                    terrain_radius: 0.0,
                    sticks_on_impact: false,
                    terrain_rebound: None,
                    definition: None,
                    direct: Some(hit),
                    blast: Some(crate::projectile_flight::Blast {
                        hit,
                        rings: vec![(input["blast_radius"].as_f64().unwrap(), 1.0)],
                        self_damage_scale: 1.0,
                        self_knockback_scale: 0.0,
                        knockback: None,
                        detonate_on_expiry: false,
                    }),
                },
                origin,
                [1.0, 0.0, 0.0],
                Some(FIXTURE_CONTEXT.tick),
            )
            .unwrap()
            .with_piercing(true);
            let mut launches = vec![launch];
            let mut terminal = Vec::new();
            let mut targets = Vec::new();
            for &offset in offsets {
                let context = ShotContext {
                    team: 1,
                    tick: FIXTURE_CONTEXT.tick + offset,
                    now: FIXTURE_CONTEXT.now + TICK_PERIOD * offset,
                    ..FIXTURE_CONTEXT
                };
                let (outcomes, hits) = room
                    .advance_projectiles(
                        &queries,
                        7,
                        owner,
                        std::mem::take(&mut launches),
                        context,
                        |_| true,
                    )
                    .unwrap();
                terminal.extend(outcomes);
                for applied in hits.into_iter().map(|hit| hit.damage) {
                    assert_eq!(applied.source, owner.entity);
                    assert_eq!(applied.amount, damage);
                    assert_eq!(applied.tags, tags);
                    targets.push(match applied.target_facts.target {
                        wire if wire == near.entity => "near",
                        wire if wire == far.entity => "far",
                        wire => panic!("unexpected piercing hit on {wire}"),
                    });
                }
            }
            assert_eq!(json!(targets), expected[key]);
            assert_eq!(health(&room, owner), before[0]);
            assert_eq!(health(&room, defender), before[1]);
            assert_eq!(health(&room, near), before[2] - damage);
            assert_eq!(
                health(&room, far),
                before[3] - if friendly { damage } else { 0.0 }
            );
            let events = room.debug_defense_events();
            if friendly {
                assert!(events.is_empty());
            } else {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].kind, "absorbed");
                assert_eq!(events[0].defender, defender.entity);
                assert_eq!(events[0].source, owner.entity);
                let point: Vec3 =
                    serde_json::from_value(expected["absorption_point"].clone()).unwrap();
                assert_eq!(events[0].point, point);
            }
            assert_eq!(json!(terminal.len()), expected["terminal_count"]);
            assert!(matches!(
                terminal[0],
                FlightOutcome::Ended {
                    token: observed,
                    impact: false,
                    point: None,
                    authoritative_explosion: false,
                    ..
                } if observed == token
            ));
            assert!(room.player_flight_entities_by_connection(7).is_none());
        }
    }
}

#[test]
fn sticky_defense_is_decided_at_travel_contact_and_not_at_fuse_expiry() {
    let mut case = matrix_case();
    let sticky = case["input"]["sticky"].clone();
    case["input"]["deflector"] = sticky["target"].clone();
    case["input"]["range"] = sticky["range"].clone();
    let ground = fixture_ground();
    let movers = fixture_movers();
    let queries = BotQueries::new(false, &movers, &ground, None);
    let speed = case["input"]["travel"].as_f64().unwrap() / TICK_PERIOD.as_secs_f64();
    let delay = sticky["delay_ticks"].as_f64().unwrap() * TICK_PERIOD.as_secs_f64();
    let damage = case["input"]["damage"].as_f64().unwrap();
    let hit = HitDefinition {
        tags: HitTags::EMPTY,
        amount: damage,
        critical: 1.0,
        loadout: None,
        falloff: None,
    };
    for front in [true, false] {
        case["input"]["deflector_yaw"] =
            sticky[if front { "front_yaw" } else { "back_yaw" }].clone();
        let expected = &case["expected"];
        let mut elapsed = None;
        for partition in sticky["partitions"].as_array().unwrap() {
            let (mut room, [owner, defender, _]) = setup(&case);
            let before = health(&room, defender);
            let mut launch = flight_fixture(owner, speed);
            let token = launch.token;
            let mut origin: Vec3 =
                serde_json::from_value(case["input"]["shooter"].clone()).unwrap();
            origin[1] += 1.0;
            launch.launch_frame = FIXTURE_CONTEXT.tick;
            launch.flight = ProjectileFlight::new(
                ProjectileBallistics {
                    speed,
                    lifetime: 1.0,
                    max_distance: None,
                    radius: 0.0,
                    terrain_radius: 0.0,
                    sticks_on_impact: false,
                    terrain_rebound: None,
                    definition: None,
                    direct: Some(hit),
                    blast: Some(crate::projectile_flight::Blast {
                        hit,
                        rings: vec![(sticky["blast_radius"].as_f64().unwrap(), 1.0)],
                        self_damage_scale: 0.0,
                        self_knockback_scale: 0.0,
                        knockback: None,
                        detonate_on_expiry: false,
                    }),
                },
                origin,
                [1.0, 0.0, 0.0],
                Some(FIXTURE_CONTEXT.tick),
            )
            .unwrap()
            .with_sticky_delay(Some(delay));
            let mut launches = vec![launch];
            let mut terminal = Vec::new();
            let mut hits = Vec::new();
            for offset in partition.as_array().unwrap() {
                let offset = u32::try_from(offset.as_u64().unwrap()).unwrap();
                let context = ShotContext {
                    team: 1,
                    tick: FIXTURE_CONTEXT.tick + offset,
                    now: FIXTURE_CONTEXT.now + TICK_PERIOD * offset,
                    ..FIXTURE_CONTEXT
                };
                let (outcomes, applied) = room
                    .advance_projectiles(
                        &queries,
                        7,
                        owner,
                        std::mem::take(&mut launches),
                        context,
                        |_| true,
                    )
                    .unwrap();
                terminal.extend(outcomes);
                hits.extend(applied);
                if !front && offset <= 2 {
                    assert!(terminal.is_empty());
                    assert_eq!(hits.len(), 1);
                }
            }
            let [
                FlightOutcome::Ended {
                    token: observed,
                    impact,
                    travelled,
                    authoritative_explosion,
                    ..
                },
            ] = terminal.as_slice()
            else {
                panic!("expected exactly one terminal outcome")
            };
            assert_eq!(*observed, token);
            assert_eq!((*impact, *authoritative_explosion), (!front, !front));
            assert_eq!(*elapsed.get_or_insert(*travelled), *travelled);
            assert!(room.player_flight_entities_by_connection(7).is_none());
            assert!(
                hits.iter()
                    .all(|hit| hit.damage.target_facts.target == defender.entity)
            );
            assert_eq!(health(&room, defender), before - damage * hits.len() as f64);
            if front {
                assert_eq!(json!(hits.len()), expected["absorbed_damage_events"]);
                assert_eq!(
                    json!(room.debug_defense_events().len()),
                    expected["absorption_count"]
                );
                assert!(room.debug_explosions().is_empty());
            } else {
                assert_eq!(json!(hits.len()), expected["sticky_back_damage_events"]);
                assert!(room.debug_defense_events().is_empty());
                assert_eq!(
                    json!(room.debug_explosions().len()),
                    expected["sticky_back_explosions"]
                );
            }
        }
    }
}

#[test]
fn projectile_absorption_ends_token_without_damage_splash_status_or_impact_spawn() {
    let mut case = fixture();
    case["input"]["reflect"] = json!(false);
    let (mut room, ids) = setup(&case);
    // Both downstream actors can receive the large hostile splash if the
    // absorption hook ever executes impact delivery before retiring the shot.
    room.player_body_mut(ids[2]).unwrap().team = 0;
    let ground = fixture_ground();
    let movers = fixture_movers();
    let queries = BotQueries::new(false, &movers, &ground, None);
    let mut launch = flight_fixture(ids[0], 60.);
    let token = launch.token;
    let hit = HitDefinition {
        tags: HitTags::EMPTY,
        amount: 25.,
        critical: 1.,
        falloff: None,
        loadout: Some(0x0b40_0000_0000_0234),
    };
    launch.flight = ProjectileFlight::new(
        ProjectileBallistics {
            speed: 60.,
            lifetime: 3.,
            max_distance: None,
            radius: 0.,
            terrain_radius: 0.,
            sticks_on_impact: false,
            terrain_rebound: None,
            definition: Some(0x0400_0000_0000_072c),
            direct: Some(hit),
            blast: Some(crate::projectile_flight::Blast {
                hit,
                rings: vec![(20., 1.)],
                self_damage_scale: 1.,
                self_knockback_scale: 0.,
                knockback: None,
                detonate_on_expiry: false,
            }),
        },
        [0., 1., -8.],
        [0., 0., 1.],
        Some(FIXTURE_CONTEXT.tick),
    )
    .unwrap();
    launch.stun = Some(Stun { ticks: 60 });
    launch.impact_spawn = Some(crate::game_projectiles::ImpactSpawn {
        definition: 0x0400_0000_00aa_0172,
        on_spawn_graph: None,
    });
    let before = ids.map(|id| health(&room, id));
    let before_objects = (
        room.actors_index().pet_entities.len(),
        room.actors_index().deployable_entities.len(),
    );
    let mut launches = vec![launch];
    let mut terminal = Vec::new();
    for offset in 1..=70 {
        let context = ShotContext {
            team: 1,
            tick: FIXTURE_CONTEXT.tick + offset,
            now: FIXTURE_CONTEXT.now + TICK_PERIOD * offset,
            ..FIXTURE_CONTEXT
        };
        let (outcomes, hits) = room
            .advance_projectiles(
                &queries,
                7,
                ids[0],
                std::mem::take(&mut launches),
                context,
                |_| true,
            )
            .unwrap();
        assert!(
            hits.is_empty(),
            "absorption cannot produce a direct or splash hit"
        );
        assert_eq!(
            ids.map(|id| health(&room, id)),
            before,
            "no actor is damaged by an absorbed projectile"
        );
        assert_eq!(
            room.world
                .query::<&ActorStatusComponent>()
                .iter(&room.world)
                .count(),
            0,
            "absorbed control payload must not apply status"
        );
        assert_eq!(
            room.world
                .query::<&status_scripts::ActiveStatusScriptComponent>()
                .iter(&room.world)
                .count(),
            0,
            "absorbed control payload must not attach status scripts"
        );
        assert!(
            ids.into_iter()
                .all(|id| !room.player_body(id).unwrap().mover.is_stunned())
        );
        assert_eq!(
            (
                room.actors_index().pet_entities.len(),
                room.actors_index().deployable_entities.len()
            ),
            before_objects,
            "no impact actor may be spawned"
        );
        terminal.extend(outcomes);
    }
    assert_eq!(terminal.len(), 1);
    assert!(
        matches!(terminal[0], FlightOutcome::Ended { token: observed, impact: false, .. } if observed == token),
        "absorption terminates the original token without an impact"
    );
    assert!(
        room.player_flight_entities_by_connection(7).is_none(),
        "absorbed flight cannot remain alive or reflect later"
    );
    assert!(
        room.events().player_cues.is_empty(),
        "absorption emits no hit or elimination feedback"
    );
}
