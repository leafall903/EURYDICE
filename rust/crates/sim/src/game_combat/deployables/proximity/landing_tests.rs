use super::*;
use crate::{
    commands::Command,
    contact_world::ContactWorld,
    game_combat::{
        AdmittedFlight, FlightOutcome, ObservedProjectileEvent, PosedShot, ShotContext,
        projectile_controllers::PROJECTILE_TERMINATED, tests::fixture_ground,
    },
    game_projectiles::ProjectileToken,
    game_replication::{BodyId, BodyStep, OwnerBodyRuntime},
    mover::Mover,
    mover_settings::{MoverCatalog, MoverSettings},
    projectile_flight::{ProjectileBallistics, ProjectileFlight},
    scene_assets::BotQueries,
    script_graph::RoomSpatialNeeds,
    script_player::{fixture_body_factory, fixture_projectile_factory},
};
use serde_json::json;

fn contract() -> Json {
    let contract: Json = serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/projectile-proximity-landing-v1.json"
    ))
    .unwrap();
    assert_eq!(contract["case_id"], "projectile-proximity-landing-v1");
    contract
}

fn ballistics(input: &Json) -> ProjectileBallistics {
    ProjectileBallistics::from_fields(&input["projectile"], |field| {
        script_expr::evaluate(field, &mut EmptyContext)
    })
    .unwrap()
    .unwrap()
}

fn synthetic_graphs(definition: u64, message: u64, valid_radius: bool) -> Arc<GraphStore> {
    let mut bundle = fixture_bundle(definition, false);
    let nodes = &mut bundle["graphs"][0]["nodes"];
    nodes[0]["fields"]["m_gameMessage"] =
        json!({"$":"STUConfigVarGameMessage","m_gameMessage":format!("0x{message:016X}")});
    if !valid_radius {
        nodes[4]["fields"]["m_radius"]["m_value"] = json!(0.0);
    }
    Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap())
}

struct Launched {
    room: RoomSimulation,
    owner: BodyId,
    controller: Option<u32>,
    flight: Entity,
    tick: u32,
}

impl Launched {
    fn new(profile: ProjectileBallistics, graphs: Arc<GraphStore>, hero: u64) -> Self {
        let input = &contract()["input"];
        let origin: Vec3 = serde_json::from_value(input["origin"].clone()).unwrap();
        let direction: Vec3 = serde_json::from_value(input["direction"].clone()).unwrap();
        let definition = profile.definition.unwrap();
        let on_spawn_graph = graphs
            .entity_body(definition)
            .and_then(|body| body.graphs.first()?.graph)
            .map(|index| 0x0580_0000_0000_0000 | u64::from(index));
        let (_, spawn) = fixture_body_factory();
        let mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).unwrap()),
            spawn.pose.position,
            0,
            0x18,
        )
        .unwrap();
        let fire = Command {
            frame: spawn.frame + 1,
            buttons: crate::commands::SECONDARY,
            ..Default::default()
        };
        let mut runtime = fixture_projectile_factory(0.0).start(spawn).unwrap();
        runtime.advance(fire, &mover, BodyStep::Posed).unwrap();
        let mut shots = runtime.take_shots(Some(fire), &mover);
        let PosedShot::Projectile(projectile) = shots.remove(0) else {
            panic!("expected projectile");
        };
        let mut presentation = projectile.presentation.clone().unwrap();
        let native = Arc::make_mut(&mut presentation);
        native.definition = definition;
        native.origin = origin.map(|x| x as f32);
        native.direction = direction;
        let mut flight =
            ProjectileFlight::new(profile, origin, direction, Some(fire.frame)).unwrap();
        flight.source_volley = Some(projectile.shot);
        let impact_spawn = ImpactSpawn {
            definition,
            on_spawn_graph,
        };
        let arms_on_impact = impact_spawn.arms_on_impact(&graphs, definition);
        let launch = AdmittedFlight {
            expiry_volley: None,
            flight,
            token: ProjectileToken::server_only(8101),
            launch_frame: fire.frame,
            stun: None,
            hit_effect: None,
            impact_spawn: Some(impact_spawn),
            mine: None,
            presentation: Some(presentation),
        };
        let owner = BodyId {
            entity: spawn.entity,
            generation: 1,
        };
        let mut room = RoomSimulation::new(Vec::new()).unwrap();
        room.enable_spatial_queries(
            false,
            Arc::new(fixture_ground()),
            RoomSpatialNeeds::EntityFacts,
        );
        room.set_script_graphs(graphs, crate::game_content::PRACTICE_RANGE_MODE);
        room.spawn_player_body(PlayerBodyState::new(
            owner,
            spawn.controller,
            0,
            0,
            hero,
            mover,
            None,
            spawn.frame,
            None,
        ))
        .unwrap();
        room.prepare_spatial_frame(fire.frame).unwrap();
        assert!(advance(&mut room, owner, fire.frame, vec![launch]).is_empty());
        let reports = room.take_projectile_reports();
        let [ObservedProjectileEvent::Launched { script_actors, .. }] = reports.as_slice() else {
            panic!("expected one native launch");
        };
        let (flight, active) = room
            .world
            .query::<(Entity, &AdmittedFlight)>()
            .iter(&room.world)
            .next()
            .unwrap();
        let controller = if arms_on_impact {
            let [None] = script_actors.as_slice() else {
                panic!("arming-on-impact launch must not allocate a flight script alias");
            };
            assert_eq!(active.flight.script_entity, None);
            assert_eq!(room.iter_deployables().count(), 0);
            None
        } else {
            let [Some(controller)] = script_actors.as_slice() else {
                panic!("one script alias");
            };
            assert_eq!(active.flight.script_entity, Some(*controller));
            assert_eq!(room.iter_deployables().count(), 1);
            Some(*controller)
        };
        assert!(room.initial_deployable_creates().next().is_none());
        assert!(room.take_created().is_empty());
        Self {
            room,
            owner,
            controller,
            flight,
            tick: fire.frame,
        }
    }

    fn step(&mut self) -> Vec<FlightOutcome> {
        self.tick += 1;
        advance(&mut self.room, self.owner, self.tick, Vec::new())
    }

    fn land(&mut self) -> u32 {
        assert!(matches!(
            self.step().as_slice(),
            [FlightOutcome::Ended { impact: true, .. }]
        ));
        assert!(self.room.world.get::<AdmittedFlight>(self.flight).is_none());
        if let Some(controller) = self.controller {
            assert!(self.room.deployable(controller).is_none());
            assert!(
                self.room
                    .actors_index()
                    .retired_entity_ids
                    .contains(&controller)
            );
        }
        assert!(matches!(
            self.room.take_projectile_reports().as_slice(),
            [ObservedProjectileEvent::Completed { impact: true, .. }]
        ));
        let creates = self.room.take_created();
        assert_eq!(contract()["expected"]["landed_creates"], creates.len());
        let wire = creates[0].entity;
        if let Some(controller) = self.controller {
            assert_ne!(wire, controller);
        }
        assert_eq!(self.room.iter_deployables().count(), 1);
        let dep = self.room.deployable(wire).unwrap();
        if self.controller.is_none() {
            assert!(dep.armed_effects.is_some());
        }
        assert_eq!(dep.owner, self.owner.entity);
        assert_eq!(dep.spawned_tick, self.tick);
        assert!(dep.component.is_none() && dep.native_projectile_token.is_none());
        assert!(dep.proximity.is_some());
        assert_eq!(
            self.room
                .initial_deployable_creates()
                .map(|u| u.entity)
                .collect::<Vec<_>>(),
            [wire]
        );
        wire
    }
}

fn advance(
    room: &mut RoomSimulation,
    owner: BodyId,
    tick: u32,
    launches: Vec<AdmittedFlight>,
) -> Vec<FlightOutcome> {
    let movers = MoverCatalog::with_entries([(
        crate::mover_settings::SOLDIER_BODY,
        MoverSettings::default(),
    )]);
    let ground = fixture_ground();
    let queries = BotQueries::new(false, &movers, &ground, None);
    let (outcomes, hits) = room
        .advance_projectiles(
            &queries,
            7,
            owner,
            launches,
            ShotContext {
                team: 0,
                quanta: 16,
                tick,
                now: crate::game_clock::TICK_PERIOD * tick,
            },
            |_| true,
        )
        .unwrap();
    assert!(hits.is_empty());
    outcomes
}

#[test]
fn terminal_terrain_contact_retires_the_native_alias_then_creates_one_timed_actor() {
    let data = contract();
    let expected = &data["expected"];
    let profile = ballistics(&data["input"]);
    let graphs = synthetic_graphs(profile.definition.unwrap(), fuse::LANDED, true);
    let mut scene = Launched::new(profile, graphs, 1);
    let wire = scene.land();
    let dep = scene.room.deployable(wire).unwrap();
    assert_eq!(expected["health"], dep.vitals.as_ref().unwrap().maximum());
    assert_eq!(
        expected["arm_ticks"],
        dep.proximity.as_ref().unwrap().arm_ticks
    );
    assert_eq!(expected["lifetime_ticks"], dep.max_ticks);
    let deadline = scene.tick + dep.max_ticks;
    assert!(scene.step().is_empty());
    assert!(scene.room.take_created().is_empty());
    scene.room.advance_deployables(deadline - 1);
    assert!(scene.room.deployable(wire).is_some());
    scene.room.advance_deployables(deadline);
    assert!(scene.room.deployable(wire).is_none());
}

#[test]
fn live_or_retiring_controllers_cannot_create_a_second_actor() {
    let profile = ballistics(&contract()["input"]);
    let definition = profile.definition.unwrap();
    let graphs = synthetic_graphs(definition, fuse::LANDED, true);
    let mut scene = Launched::new(profile, graphs, 1);
    let active = scene
        .room
        .world
        .get::<AdmittedFlight>(scene.flight)
        .unwrap();
    let controller_id = scene.controller.unwrap();
    let controller = scene
        .room
        .landing_controller(controller_id, active.token)
        .unwrap();
    let spawn = active.impact_spawn.unwrap();
    assert!(
        scene
            .room
            .landing_controller(controller_id, ProjectileToken::server_only(8102))
            .is_none()
    );
    scene.room.spawn_impact_deployable_with_normal(
        scene.owner.entity,
        0,
        spawn,
        [-1.0, 0.5, 0.25],
        0,
        Some([1.0, 0.0, 0.0]),
        scene.tick,
        Some(controller),
    );
    assert_eq!(scene.room.iter_deployables().count(), 1);
    assert!(scene.room.take_created().is_empty());
    scene
        .room
        .deployable_mut(controller_id)
        .unwrap()
        .retirement_requested = true;
    assert!(matches!(
        scene.step().as_slice(),
        [FlightOutcome::Ended { impact: true, .. }]
    ));
    assert!(scene.room.take_created().is_empty());
    assert!(scene.room.iter_deployables().next().is_none());
}

#[test]
fn expiry_or_an_unresolved_landing_profile_never_restarts_the_flight_vm() {
    for expires in [true, false] {
        let mut profile = ballistics(&contract()["input"]);
        if expires {
            profile.lifetime = 0.001;
        }
        let graphs = synthetic_graphs(profile.definition.unwrap(), fuse::LANDED, expires);
        let mut scene = Launched::new(profile, graphs, 1);
        assert!(
            matches!(scene.step().as_slice(), [FlightOutcome::Ended {impact,..}] if *impact != expires)
        );
        assert!(scene.room.take_created().is_empty());
        assert!(scene.room.iter_deployables().next().is_none());
    }
}

#[test]
fn remote_and_termination_listeners_keep_the_original_script_actor() {
    for topic in [0x0240_0000_0000_003f, PROJECTILE_TERMINATED] {
        let profile = ballistics(&contract()["input"]);
        assert!(profile.sticks_on_impact);
        let graphs = synthetic_graphs(profile.definition.unwrap(), topic, true);
        let mut scene = Launched::new(profile, graphs, 1);
        assert!(
            scene
                .room
                .world
                .get::<AdmittedFlight>(scene.flight)
                .unwrap()
                .impact_spawn
                .is_none()
        );
        assert!(scene.step().is_empty());
        assert!(
            scene
                .room
                .deployable(scene.controller.unwrap())
                .unwrap()
                .projectile_controller_stopped
        );
        assert!(scene.room.take_created().is_empty());
        assert_eq!(scene.room.iter_deployables().count(), 1);
    }
}

#[test]
fn terrain_rebound_keeps_the_native_flight_until_a_terminal_contact() {
    let data = contract();
    let mut input = data["input"].clone();
    input["projectile"]["m_E365DB20"] = input["rebound"].clone();
    let profile = ballistics(&input);
    let graphs = synthetic_graphs(profile.definition.unwrap(), fuse::LANDED, true);
    let mut scene = Launched::new(profile, graphs, 1);
    assert!(scene.step().is_empty());
    let active = scene
        .room
        .world
        .get::<AdmittedFlight>(scene.flight)
        .unwrap();
    assert_eq!(
        data["expected"]["wall_rebounds"],
        active.flight.terrain_rebounds()
    );
    assert!(scene.room.deployable(scene.controller.unwrap()).is_some());
    assert!(scene.room.take_created().is_empty());
}

#[test]
#[ignore = "tier:t3a-runtime: requires local 104319 runtime in ORPHEUS_RUNTIME_DIR"]
fn prepared_minefield_lands_with_its_bound_profile_and_creator_rules() {
    let graphs = crate::test_support::runtime::shared_runtime_104319().graphs();
    let mut profile = ballistics(&contract()["input"]);
    let definition = 0x0400_0000_0000_2578;
    let hero = 0x02e0_0000_0000_01ca;
    profile.definition = Some(definition);
    let mut scene = Launched::new(profile, Arc::clone(&graphs), hero);
    let wire = scene.land();
    let initial = Proximity::from_definition(
        graphs.persistent_projectile(definition).unwrap(),
        Inputs {
            entity: wire,
            creator: scene.owner.entity,
            frame: scene
                .room
                .spatial()
                .spatial_frame
                .as_ref()
                .map(|(_, f)| f.as_ref()),
            rules: &graphs,
            mode: crate::game_content::PRACTICE_RANGE_MODE,
            hero,
            tick: scene.tick,
        },
    )
    .expect("the native creator and its rules must resolve the landing profile");
    let dep = scene.room.deployable(wire).unwrap();
    let proximity = dep.proximity.as_ref().unwrap();
    assert_eq!(proximity.arm_ticks, 94);
    assert_eq!(proximity.health, 50.0);
    assert_eq!(proximity.hit.amount, 130.0);
    assert_eq!(proximity.trigger_radius, 1.5);
    assert_eq!(proximity.damage_radius, 1.5);
    assert_eq!(dep.max_ticks, initial.lifetime);
    assert!((1125..=1250).contains(&dep.max_ticks));
}
