use super::*;
use crate::{
    collision_scene::BreakableState,
    game_clock::TICK_PERIOD,
    game_combat::tests::{
        FIXTURE_CONTEXT, fixture_bots_at, flight_fixture,
        practice_range_combat::{PanelGeometry, breakable_panels},
    },
    game_hitscan::DamageTags,
    mover_settings::{MoverCatalog, MoverSettings},
    projectile_flight::{Blast, FlightEnd},
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Contract {
    input: Input,
    expected: Expected,
}

#[derive(Deserialize)]
struct Input {
    origin: Vec3,
    direction: Vec3,
    second_panel: [f32; 3],
    travel: f64,
    terrain_radii: [f32; 2],
    actor_center_z: [f64; 2],
    actor_radius: f64,
    barrier_z: f64,
    matrix_eye: Vec3,
    matrix_depth: f64,
    expiry_distance: f64,
    splash_skin_panel: [f32; 3],
    blast_radius: f64,
    behind_panel_z: f64,
    mine_target: Vec3,
    rebound: serde_json::Value,
}

#[derive(Deserialize)]
struct Expected {
    actor_contacts_z: [f64; 2],
    front_panel_z: f64,
    blocked_fractures: usize,
    direct_fractures: usize,
    rebound_fractures: usize,
    rebound_count: u32,
    splash_hits_after_break: usize,
}

struct Scene {
    input: Input,
    expected: Expected,
    panels: PanelGeometry,
    broken: Arc<BreakableState>,
    movers: MoverCatalog,
}

impl Scene {
    fn new() -> Self {
        let Contract { input, expected } = serde_json::from_str(include_str!(
            "../../../../../../fixtures/behavior/projectile-surface-commit-v1.json"
        ))
        .unwrap();
        Self {
            panels: breakable_panels(input.second_panel),
            input,
            expected,
            broken: Arc::new(BreakableState::new()),
            movers: MoverCatalog::with_entries([(2, MoverSettings::default())]),
        }
    }

    fn queries(&self) -> BotQueries<'_> {
        BotQueries::new(false, &self.movers, &self.panels.rays, None)
            .with_combat_geometry(&self.panels.rays, Some(&self.panels.sweeps))
            .with_breakables(&self.broken)
    }

    fn room(&self, bots: Vec<Bot>) -> (RoomSimulation, BodyId) {
        let owner = BodyId {
            entity: 9,
            generation: 1,
        };
        let mut room = RoomSimulation::new(bots).unwrap();
        room.enable_spatial_queries(
            false,
            Arc::clone(&self.panels.rays),
            RoomSpatialNeeds::Queries,
        );
        room.set_breakables(Arc::clone(&self.broken));
        let mover = Mover::new(
            MoverSettings::default(),
            Arc::clone(&self.panels.sweeps),
            [0.0; 3],
            0,
            0x18,
        )
        .unwrap();
        room.spawn_player_body(PlayerBodyState::new(
            owner,
            1,
            0,
            0,
            1,
            mover,
            None,
            FIXTURE_CONTEXT.tick,
            None,
        ))
        .unwrap();
        (room, owner)
    }

    fn profile(&self, radius: f32) -> ProjectileBallistics {
        ProjectileBallistics {
            speed: self.input.travel / TICK_PERIOD.as_secs_f64(),
            lifetime: 1.0,
            max_distance: None,
            terrain_radius: radius,
            radius: 0.0,
            definition: None,
            sticks_on_impact: false,
            terrain_rebound: None,
            direct: Some(HitDefinition {
                tags: DamageTags::EMPTY,
                amount: 10.0,
                critical: 1.0,
                loadout: None,
                falloff: None,
            }),
            blast: None,
        }
    }

    fn target(&self, z: f64) -> TargetPose {
        TargetPose {
            feet: [0.0, 0.0, z],
            height: 2.0,
            radius: self.input.actor_radius,
            eye: 1.5,
        }
    }

    fn fire(
        &self,
        profile: ProjectileBallistics,
        targets: &[(u32, TargetPose)],
        walls: &mut ProjectileWalls<'_, '_>,
    ) -> Option<FlightEnd> {
        let mut flight = self.flight(profile);
        advance(&mut flight, targets, walls)
    }

    fn flight(&self, profile: ProjectileBallistics) -> ProjectileFlight {
        ProjectileFlight::new(profile, self.input.origin, self.input.direction, None).unwrap()
    }
}

fn advance(
    flight: &mut ProjectileFlight,
    targets: &[(u32, TargetPose)],
    walls: &mut ProjectileWalls<'_, '_>,
) -> Option<FlightEnd> {
    flight
        .advance_with_wall_amplified(
            FIXTURE_CONTEXT.tick,
            targets,
            None,
            walls,
            |_, _, _| Vec::new(),
            &|_| false,
        )
        .unwrap()
}

fn surfaces<'a, 'scene>(queries: &'a BotQueries<'scene>) -> ProjectileWalls<'a, 'scene> {
    ProjectileWalls {
        flight: FlightOrigin::Player,
        queries,
        barriers: &[],
        absorption: &[],
        owner: 1,
        team: 0,
        ffa: false,
        selected: None,
        category: None,
    }
}

#[test]
fn nearer_or_tied_actor_preserves_the_panel() {
    let scene = Scene::new();
    let queries = scene.queries();
    let hit = queries
        .projectile_wall_readonly(
            scene.input.origin,
            scene.input.direction,
            scene.input.travel,
            0.0,
        )
        .unwrap()
        .unwrap();
    assert_eq!(hit.distance, scene.expected.front_panel_z);
    for (center, expected) in scene
        .input
        .actor_center_z
        .into_iter()
        .zip(scene.expected.actor_contacts_z)
    {
        let mut walls = surfaces(&queries);
        let end = scene
            .fire(scene.profile(0.0), &[(2, scene.target(center))], &mut walls)
            .unwrap();
        assert_eq!(end.contact, Some(2));
        assert_eq!(end.point[2], expected);
        assert!(walls.selected.is_none());
        assert_eq!(
            scene.broken.broken_count(),
            scene.expected.blocked_fractures
        );
    }
}

fn shield(scene: &Scene) -> deployables::BarrierProbeEntry {
    deployables::BarrierProbeEntry {
        wire: 2,
        definition: 1,
        is_pet: true,
        team: 1,
        solid_wall: false,
        attached_barrier: true,
        has_proximity: false,
        max_health: 1000.0,
        position: [0.0; 3],
        yaw: 0,
        pitch: 0,
        local_offset: Some([0.0, 1.0, scene.input.barrier_z]),
        receiver: None,
    }
}

#[test]
fn barrier_and_absorption_intercept_before_terrain() {
    let scene = Scene::new();
    let queries = scene.queries();
    let barrier = shield(&scene);
    let volumes = [(
        3,
        1,
        scene.input.matrix_eye,
        [0.0, 0.0, -1.0],
        scene.input.matrix_depth,
        1.0,
    )];
    for radius in scene.input.terrain_radii {
        let mut walls = surfaces(&queries);
        walls.barriers = std::slice::from_ref(&barrier);
        let end = scene.fire(scene.profile(radius), &[], &mut walls).unwrap();
        assert_eq!(end.point[2], scene.input.barrier_z);
        assert!(matches!(walls.selected, Some(Surface::Barrier(2, true))));
        walls.absorption = &volumes;
        let end = scene.fire(scene.profile(radius), &[], &mut walls).unwrap();
        assert_eq!(
            end.point[2],
            scene.input.matrix_eye[2] - scene.input.matrix_depth
        );
        assert!(matches!(walls.selected, Some(Surface::Absorber(3))));
        assert_eq!(
            scene.broken.broken_count(),
            scene.expected.blocked_fractures
        );
    }
}

#[test]
fn coincident_surfaces_preserve_actor_then_matrix_then_shield_priority() {
    let scene = Scene::new();
    let queries = scene.queries();
    let mut barrier = shield(&scene);
    let z = scene.expected.front_panel_z;
    barrier.local_offset = Some([0.0, 1.0, z]);
    let volumes = [(
        3,
        1,
        [0.0, 1.0, z],
        scene.input.direction,
        scene.input.matrix_depth,
        1.0,
    )];
    for origin in [FlightOrigin::Player, FlightOrigin::Npc] {
        let mut walls = surfaces(&queries);
        walls.flight = origin;
        walls.barriers = std::slice::from_ref(&barrier);
        walls.absorption = &volumes;
        let actor = scene.target(z + scene.input.actor_radius);
        let end = scene
            .fire(scene.profile(0.0), &[(4, actor)], &mut walls)
            .unwrap();
        assert_eq!(end.contact, Some(4));
        assert!(walls.selected.is_none());
        let end = scene.fire(scene.profile(0.0), &[], &mut walls).unwrap();
        assert_eq!(end.point[2], z);
        assert!(matches!(walls.selected, Some(Surface::Absorber(3))));
        walls.absorption = &[];
        let end = scene.fire(scene.profile(0.0), &[], &mut walls).unwrap();
        assert_eq!(end.point[2], z);
        assert!(matches!(walls.selected, Some(Surface::Barrier(2, true))));
        assert_eq!(
            scene.broken.broken_count(),
            scene.expected.blocked_fractures
        );
    }
}

#[test]
fn absorption_consumes_rebounding_and_sticky_flights_before_impact_response() {
    let scene = Scene::new();
    let queries = scene.queries();
    let volumes = [(
        3,
        1,
        scene.input.matrix_eye,
        [0.0, 0.0, -1.0],
        scene.input.matrix_depth,
        1.0,
    )];
    let rebound = ProjectileBallistics::from_fields(&scene.input.rebound, |value| {
        crate::script_expr::evaluate(value, &mut crate::script_expr::EmptyContext)
    })
    .unwrap()
    .unwrap();
    let mut sticky = scene.profile(0.0);
    sticky.blast = Some(Blast {
        hit: sticky.direct.unwrap(),
        rings: vec![(scene.input.blast_radius, 1.0)],
        self_damage_scale: 0.0,
        self_knockback_scale: 0.0,
        knockback: None,
        detonate_on_expiry: false,
    });
    for origin in [FlightOrigin::Player, FlightOrigin::Npc] {
        let mut walls = surfaces(&queries);
        walls.flight = origin;
        walls.absorption = &volumes;
        for mut flight in [
            scene.flight(rebound.clone()),
            scene.flight(sticky.clone()).with_sticky_delay(Some(0.5)),
        ] {
            let end = advance(&mut flight, &[], &mut walls).unwrap();
            assert!(matches!(walls.selected, Some(Surface::Absorber(3))));
            assert_eq!(
                end.point[2],
                scene.input.matrix_eye[2] - scene.input.matrix_depth
            );
            assert_eq!(flight.terrain_rebounds(), 0);
            assert!(!flight.is_stuck());
            assert!(end.impacts.is_empty() && end.contact.is_none() && !end.expired);
            assert_eq!(
                scene.broken.broken_count(),
                scene.expected.blocked_fractures
            );
        }
    }
}

#[test]
fn npc_travel_preserves_nearer_barrier_and_read_only_breakable_contact() {
    let scene = Scene::new();
    let queries = scene.queries();
    let mut walls = surfaces(&queries);
    walls.flight = FlightOrigin::Npc;
    let volumes = [(
        3,
        1,
        [0.0, 1.0, scene.input.behind_panel_z],
        [0.0, 0.0, -1.0],
        scene.input.matrix_depth,
        1.0,
    )];
    walls.absorption = &volumes;
    for radius in scene.input.terrain_radii {
        let end = scene.fire(scene.profile(radius), &[], &mut walls).unwrap();
        assert!(matches!(walls.selected, Some(Surface::Terrain(_))));
        assert!(end.point[2] <= scene.expected.front_panel_z);
        assert_eq!(
            scene.broken.broken_count(),
            scene.expected.blocked_fractures
        );
    }
    let barriers = [shield(&scene)];
    walls.barriers = &barriers;
    let end = scene.fire(scene.profile(0.0), &[], &mut walls).unwrap();
    assert!(matches!(walls.selected, Some(Surface::Barrier(2, true))));
    assert_eq!(end.point[2], scene.input.barrier_z);
    assert_eq!(
        scene.broken.broken_count(),
        scene.expected.blocked_fractures
    );
}

#[test]
fn splash_visibility_is_read_only_until_area_destruction() {
    let scene = Scene::new();
    let queries = scene.queries();
    let mut profile = scene.profile(0.0);
    profile.max_distance = Some(scene.input.expiry_distance);
    profile.blast = Some(Blast {
        hit: profile.direct.unwrap(),
        rings: vec![(scene.input.blast_radius, 1.0)],
        self_damage_scale: 0.0,
        self_knockback_scale: 0.0,
        knockback: None,
        detonate_on_expiry: true,
    });
    let targets = [(2, scene.target(scene.input.behind_panel_z))];
    let fire = || {
        scene
            .fire(profile.clone(), &targets, &mut surfaces(&queries))
            .unwrap()
    };
    let blocked = fire();
    assert!(blocked.expired && blocked.impact && blocked.impacts.is_empty());
    assert_eq!(
        scene.broken.broken_count(),
        scene.expected.blocked_fractures
    );
    queries.break_in_sphere(blocked.point, scene.input.blast_radius);
    assert!(scene.broken.is_broken(scene.panels.placement));
    assert_eq!(fire().impacts.len(), scene.expected.splash_hits_after_break);
}

#[test]
fn splash_skips_the_origin_skin_without_losing_a_second_occluder() {
    let mut scene = Scene::new();
    scene.panels = breakable_panels(scene.input.splash_skin_panel);
    let queries = scene.queries();
    let mut profile = scene.profile(0.0);
    profile.max_distance = Some(scene.input.expiry_distance);
    profile.blast = Some(Blast {
        hit: profile.direct.unwrap(),
        rings: vec![(scene.input.blast_radius, 1.0)],
        self_damage_scale: 0.0,
        self_knockback_scale: 0.0,
        knockback: None,
        detonate_on_expiry: true,
    });
    let targets = [(2, scene.target(scene.input.behind_panel_z))];
    let fire = || {
        let mut walls = surfaces(&queries);
        let end = scene.fire(profile.clone(), &targets, &mut walls).unwrap();
        assert!(end.expired && end.impact && walls.selected.is_none());
        end.impacts.len()
    };
    assert_eq!(fire(), 0);
    assert_eq!(
        scene.broken.broken_count(),
        scene.expected.blocked_fractures
    );
    queries.mark_breakable(scene.panels.placement);
    assert_eq!(fire(), scene.expected.splash_hits_after_break);
    assert_eq!(scene.broken.broken_count(), scene.expected.direct_fractures);
    scene.broken.clear();
    assert_eq!(fire(), 0);
    assert_eq!(
        scene.broken.broken_count(),
        scene.expected.blocked_fractures
    );
}

#[test]
fn rebound_resolves_each_travel_segment_in_order() {
    let scene = Scene::new();
    let queries = scene.queries();
    let profile = ProjectileBallistics::from_fields(&scene.input.rebound, |value| {
        crate::script_expr::evaluate(value, &mut crate::script_expr::EmptyContext)
    })
    .unwrap()
    .unwrap();
    let mut flight = scene.flight(profile);
    assert!(advance(&mut flight, &[], &mut surfaces(&queries)).is_none());
    assert_eq!(flight.terrain_rebounds(), scene.expected.rebound_count);
    assert_eq!(
        scene.broken.broken_count(),
        scene.expected.rebound_fractures
    );
    assert!(flight.position()[2] > scene.expected.front_panel_z);
}

#[test]
fn player_flight_hits_the_nearer_body_without_breaking_the_panel() {
    let scene = Scene::new();
    let queries = scene.queries();
    for radius in scene.input.terrain_radii {
        let bots = fixture_bots_at([(1, [0.0, 0.0, scene.input.actor_center_z[0]])]);
        let target = bots[0].entity;
        let (mut room, owner) = scene.room(bots);
        let profile = scene.profile(radius);
        let damage = profile.direct.unwrap().amount;
        let before = room.body_healths().unwrap()[&target];
        let mut launch = flight_fixture(owner, profile.speed);
        launch.flight = scene.flight(profile);
        let (outcomes, hits) = room
            .advance_projectiles(&queries, 1, owner, vec![launch], FIXTURE_CONTEXT, |_| true)
            .unwrap();
        assert!(matches!(
            outcomes.as_slice(),
            [FlightOutcome::Ended { impact: true, .. }]
        ));
        assert_eq!(hits.len(), 1);
        assert_eq!(room.body_healths().unwrap()[&target], before - damage);
        assert_eq!(
            scene.broken.broken_count(),
            scene.expected.blocked_fractures
        );
    }
}

#[test]
fn player_flight_commits_direct_ray_and_sweep_contacts() {
    let scene = Scene::new();
    let queries = scene.queries();
    for radius in scene.input.terrain_radii {
        scene.broken.clear();
        let (mut room, owner) = scene.room(Vec::new());
        let profile = scene.profile(radius);
        let mut launch = flight_fixture(owner, profile.speed);
        launch.flight = scene.flight(profile);
        let (outcomes, _) = room
            .advance_projectiles(&queries, 1, owner, vec![launch], FIXTURE_CONTEXT, |_| true)
            .unwrap();
        assert!(matches!(
            outcomes.as_slice(),
            [FlightOutcome::Ended { impact: true, .. }]
        ));
        assert_eq!(scene.broken.broken_count(), scene.expected.direct_fractures);
        assert!(scene.broken.is_broken(scene.panels.placement));
        assert!(
            queries
                .projectile_wall_readonly(
                    scene.input.origin,
                    scene.input.direction,
                    scene.input.travel,
                    radius,
                )
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn mine_sight_stays_blocked_until_the_panel_is_destroyed() {
    let scene = Scene::new();
    let queries = scene.queries();
    let (mut room, owner) = scene.room(fixture_bots_at([(1, scene.input.mine_target)]));
    let tick = FIXTURE_CONTEXT.tick;
    room.fixture_deploy_mine(owner, scene.input.origin, tick);
    for offset in 0..2 {
        let now = FIXTURE_CONTEXT.now + TICK_PERIOD * offset;
        assert!(
            room.step_mines(tick + offset, now, &queries)
                .unwrap()
                .is_empty()
        );
        assert_eq!(room.live_mines().len(), 1);
        assert_eq!(
            scene.broken.broken_count(),
            scene.expected.blocked_fractures
        );
    }
    queries.mark_breakable(scene.panels.placement);
    room.step_mines(tick + 2, FIXTURE_CONTEXT.now + TICK_PERIOD * 2, &queries)
        .unwrap();
    assert!(room.live_mines().is_empty());
}

mod blast_occlusion {
    use super::*;
    use crate::{
        collision_index::TriangleIndex,
        game_hitscan::HitTargetPolicy,
        projectile_flight::Knockback,
        script_snapshot_wire::{
            ProjectedInstance, ProjectedSnapshot, ProjectedState, View, VolleyActivation,
        },
        script_wire::Value,
        vitals::Vitals,
    };

    #[derive(Deserialize)]
    struct Blasts {
        radius: f64,
        ally: Vec3,
        enemy: Vec3,
        self_damage_scale: f64,
        self_knockback_scale: f32,
        knockback: serde_json::Value,
        contact: [Case; 2],
        expiry: [Case; 3],
        independent: [Case; 4],
    }

    #[derive(Deserialize, Debug)]
    struct Case {
        front_z: f32,
        rear_broken: bool,
        amount: f64,
        push: bool,
        #[serde(default)]
        heal: bool,
        health_delta: [f64; 3],
        impulse_z: [f64; 3],
    }

    fn contract() -> Blasts {
        serde_json::from_str(include_str!(
            "../../../../../../fixtures/behavior/blast-occlusion-v1.json"
        ))
        .unwrap()
    }

    // Supply one observed volley corresponding to flight_fixture's shot. The
    // room must publish its completion even when no enemy damage was dealt.
    fn presentation(scene: &Scene, owner: BodyId) -> Arc<ObservedShot> {
        let frame = FIXTURE_CONTEXT.tick;
        let start_ms = 0;
        let event = ShotEvent {
            entity: owner.entity,
            instance: 1,
            graph: 42,
            raw_state: 0,
            frame,
            time_ms: start_ms,
            activation: 1,
            activation_ms: start_ms,
            ordinal: 0,
        };
        let state = ProjectedState {
            active: false,
            payload: BTreeMap::from([("volleys".into(), Value::Integer(1))]),
            link: None,
            volley: Some(VolleyActivation {
                identity: (event.activation, start_ms),
                ammo: None,
            }),
        };
        let instance = ProjectedInstance {
            graph: event.graph,
            start_ms,
            parent: None,
            source_entity: None,
            variables: Default::default(),
            states: BTreeMap::from([(event.raw_state, state)]),
            events: Vec::new(),
            revision: 0,
            variables_revision: 0,
            time_dependent: true,
        };
        let snapshot = ProjectedSnapshot {
            entity: owner.entity,
            view: View::Observer,
            entity_exclusions: Default::default(),
            default_health_exclusion: false,
            variables: Default::default(),
            instances: BTreeMap::from([(event.instance, Arc::new(instance))]),
            callout: 0,
            callouts: Vec::new(),
            emit_events: false,
        };
        Arc::new(ObservedShot::new(
            snapshot.freeze_volley(event, Vec::new()).unwrap(),
            0x0400_0000_0000_072c,
            scene.input.origin,
            scene.input.direction,
            frame,
            1.0,
        ))
    }

    impl Blasts {
        fn actors(&self, scene: &Scene) -> (RoomSimulation, [BodyId; 3]) {
            let (mut room, owner) = scene.room(Vec::new());
            room.player_body_mut(owner)
                .unwrap()
                .set_test_halted_vitals(Vitals::new(100.0, 0.0, 0.0));
            let mut add = |slot: u8, team, position| {
                let id = BodyId {
                    entity: owner.entity + u32::from(slot),
                    generation: 1,
                };
                let mover = Mover::new(
                    MoverSettings::default(),
                    Arc::clone(&scene.panels.sweeps),
                    position,
                    0,
                    0x18,
                )
                .unwrap();
                let mut state = PlayerBodyState::new(
                    id,
                    u32::from(slot) + 1,
                    slot,
                    team,
                    1,
                    mover,
                    None,
                    FIXTURE_CONTEXT.tick,
                    None,
                )
                .with_body_template(2);
                // A full-health ally would hide accidental healing.
                let current = if team == FIXTURE_CONTEXT.team {
                    80.0
                } else {
                    100.0
                };
                state.set_test_halted_vitals(Vitals::with_current_health(100.0, 0.0, 0.0, current));
                room.spawn_player_body(state).unwrap();
                id
            };
            let ids = [owner, add(1, 0, self.ally), add(2, 1, self.enemy)];
            (room, ids)
        }

        fn launch(
            &self,
            scene: &Scene,
            owner: BodyId,
            case: &Case,
            expiry: bool,
        ) -> AdmittedFlight {
            let mut profile = scene.profile(0.0);
            let mut launch = flight_fixture(owner, profile.speed);
            let mut hit = profile.direct.take().unwrap();
            hit.amount = case.amount;
            profile.max_distance = expiry.then_some(scene.input.expiry_distance);
            profile.blast = Some(Blast {
                hit,
                rings: vec![(self.radius, 1.0)],
                self_damage_scale: if case.heal {
                    0.0
                } else {
                    self.self_damage_scale
                },
                self_knockback_scale: self.self_knockback_scale,
                knockback: case.push.then(|| {
                    Knockback::from_authored(&self.knockback, &mut |v| {
                        Ok(Value::Float(v.as_f64().unwrap()))
                    })
                    .unwrap()
                }),
                detonate_on_expiry: expiry,
            });
            launch.flight = scene.flight(profile).with_target_policy(HitTargetPolicy {
                healing: case.heal,
                affects_allies: case.heal,
                affects_enemies: !case.heal,
                ..Default::default()
            });
            launch.launch_frame = FIXTURE_CONTEXT.tick;
            launch.presentation = Some(presentation(scene, owner));
            launch
        }

        fn check(&self, case: &Case, expiry: bool) {
            let mut scene = Scene::new();
            scene.panels = breakable_panels([0.0, 0.0, case.front_z]);
            let queries = scene.queries();
            let (mut room, ids) = self.actors(&scene);
            let owner = ids[0];
            if case.rear_broken {
                queries.mark_breakable(scene.panels.placement);
            }
            assert_eq!(scene.broken.broken_count(), usize::from(case.rear_broken));
            let center = [
                0.0,
                1.0,
                if expiry {
                    scene.input.expiry_distance
                } else {
                    f64::from(case.front_z)
                },
            ];
            assert!(self.enemy[2] - center[2] > self.radius);
            let health = |room: &RoomSimulation| {
                ids.map(|id| room.player_body(id).unwrap().vitals().unwrap().total())
            };
            let positions = |room: &RoomSimulation| {
                ids.map(|id| room.player_body(id).unwrap().mover.pose().position)
            };
            let before = health(&room);
            let starts = positions(&room);
            let launch = self.launch(&scene, owner, case, expiry);
            let (ends, hits) = room
                .advance_projectiles(&queries, 1, owner, vec![launch], FIXTURE_CONTEXT, |_| true)
                .unwrap();
            let [
                FlightOutcome::Ended {
                    impact: true,
                    impact_count: 1,
                    point: Some(point),
                    authoritative_explosion,
                    ..
                },
            ] = ends.as_slice()
            else {
                panic!("expected one impact for {case:?}");
            };
            assert_eq!(*point, center);
            assert_eq!(*authoritative_explosion, expiry);
            // The rear panel must shield this blast even though area destruction
            // has removed it by the time the room publishes the frame.
            assert_eq!(scene.broken.broken_count(), 2);
            assert!(scene.broken.is_broken(scene.panels.placement));
            assert_eq!(starts, positions(&room));
            let settled = health(&room);
            let delta: [f64; 3] = std::array::from_fn(|i| settled[i] - before[i]);
            let matches = |expected: [f64; 3], pushes: [f64; 3]| {
                let trace = &room.services().combat_impulse_trace;
                delta == expected
                    && trace.len() == pushes.iter().filter(|&&z| z != 0.0).count()
                    && ids.iter().zip(pushes).all(|(id, z)| {
                        z == 0.0
                            || trace.contains(&(id.entity, FIXTURE_CONTEXT.tick, [0.0, 0.0, z]))
                    })
            };
            let mut wrong = case.impulse_z;
            wrong[2] += 1.0;
            assert!(!matches(case.health_delta, wrong));
            let mut wrong = case.health_delta;
            wrong[0] += 1.0;
            assert!(!matches(wrong, case.impulse_z));
            assert!(
                matches(case.health_delta, case.impulse_z),
                "{case:?}: {delta:?}, {:?}",
                room.services().combat_impulse_trace
            );
            check_reports(&mut room, &hits, case, ids, center);

            let next = ShotContext {
                tick: FIXTURE_CONTEXT.tick + 1,
                now: FIXTURE_CONTEXT.now + TICK_PERIOD,
                ..FIXTURE_CONTEXT
            };
            let (ends, hits) = room
                .advance_projectiles(&queries, 1, owner, Vec::new(), next, |_| true)
                .unwrap();
            assert!(
                ends.is_empty() && hits.is_empty() && room.take_projectile_reports().is_empty()
            );
            assert_eq!(health(&room), settled);
            assert!(room.take_scripted_health().is_empty());
            check_movement(&mut room, case, ids, starts, next.tick);
        }
    }

    fn check_reports(
        room: &mut RoomSimulation,
        hits: &[BotHit],
        case: &Case,
        ids: [BodyId; 3],
        center: Vec3,
    ) {
        let updates = room.take_scripted_health();
        for (id, delta) in ids.into_iter().zip(case.health_delta) {
            assert_eq!(
                updates
                    .iter()
                    .filter(|update| update.entity == id.entity)
                    .count(),
                usize::from(delta != 0.0),
                "{case:?}, health publication for {}",
                id.entity
            );
        }
        let damage = -case.health_delta[2];
        assert_eq!(hits.len(), usize::from(damage > 0.0));
        if let Some(hit) = hits.first() {
            assert_eq!(hit.damage.target_facts.target, ids[2].entity);
            assert_eq!(hit.damage.amount, damage);
        }
        let board = room.services().scoreboard.player(1).unwrap();
        assert_eq!(board.shots_fired, u32::from(!case.heal));
        assert_eq!(board.shots_hit, u32::from(damage > 0.0));
        assert_eq!(board.all_damage, damage);
        let reports = room.take_projectile_reports();
        let [
            ObservedProjectileEvent::Launched { id, count: 1, .. },
            ObservedProjectileEvent::Completed {
                id: ended,
                ordinal: 0,
                frame,
                impact: true,
                point: Some(at),
            },
        ] = reports.as_slice()
        else {
            panic!("expected one launch and one completion for {case:?}");
        };
        assert_eq!(id, ended);
        assert_eq!(*frame, FIXTURE_CONTEXT.tick);
        assert_eq!(*at, center.map(|v| v as f32));
    }

    fn check_movement(
        room: &mut RoomSimulation,
        case: &Case,
        ids: [BodyId; 3],
        starts: [Vec3; 3],
        frame: u32,
    ) {
        let rays = TriangleIndex::new([]).unwrap();
        for (i, id) in ids.into_iter().enumerate() {
            let mover = &mut room.player_body_mut(id).unwrap().mover;
            mover
                .step(
                    &rays,
                    Command {
                        frame,
                        ..Default::default()
                    },
                    TICK_PERIOD.as_secs_f64(),
                    |_, _| {},
                )
                .unwrap();
            let [x, _, z] = mover.pose().position;
            assert_eq!(x, starts[i][0]);
            let dz = z - starts[i][2];
            let push = case.impulse_z[i];
            assert!(
                if push == 0.0 {
                    dz == 0.0
                } else {
                    dz * push > 0.0
                },
                "{case:?}, actor {i}, dz {dz}"
            );
        }
    }

    #[test]
    fn contact_breaks_the_struck_panel_but_the_rear_shields_this_blast() {
        let blasts = contract();
        for case in &blasts.contact {
            blasts.check(case, false);
        }
    }

    #[test]
    fn expiry_skips_only_the_origin_skin_before_area_destruction() {
        let blasts = contract();
        for case in &blasts.expiry {
            blasts.check(case, true);
        }
    }

    #[test]
    fn push_damage_and_healing_settle_independently_for_self_ally_and_enemy() {
        let blasts = contract();
        for case in &blasts.independent {
            blasts.check(case, false);
        }
    }
}
