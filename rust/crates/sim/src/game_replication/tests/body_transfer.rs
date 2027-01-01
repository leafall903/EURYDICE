use super::*;
use crate::{
    commands::FIRE,
    game_combat::PlayerBodyEvent,
    game_heroes::HeroCatalog,
    script_wire::Value as ScriptValue,
    vitals::{Death, Vitals},
};
use orpheus_core::parse_guid;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Startup {
    Error,
    BadEncoding,
    Absent,
    Ready,
}

#[derive(Deserialize)]
struct Contract {
    schema_version: u32,
    input: Input,
    expected: Expected,
}

#[derive(Deserialize)]
struct Input {
    hero: String,
    source: String,
    target: String,
    temporary_target: u32,
    factory: VecDeque<Startup>,
    source_health: f64,
    revert_floor: f64,
}

#[derive(Deserialize)]
struct Expected {
    rejections: usize,
    generation: u64,
    retained_on_transfer: usize,
    retained_on_revert: usize,
}

fn damaged_owner(entity: u32, frame: u32, health: f64) -> SyntheticOwner {
    let mut vitals = Vitals::new(100.0, 0.0, 0.0);
    vitals.damage(
        100.0 - health,
        Death {
            time: 0.0,
            frame,
            killer: 0,
        },
    );
    assert_eq!(vitals.total(), health);
    synthetic_owner_with_vitals(entity, frame, Arc::default(), Some(vitals))
}

fn contract() -> Contract {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/body-change-atomic-v1.json"
    ))
    .unwrap()
}

fn check_transfer(revert: bool) {
    let Contract {
        schema_version,
        input,
        expected,
    } = contract();
    assert_eq!(schema_version, 1);
    let hero = parse_guid(&input.hero).unwrap();
    let source = parse_guid(&input.source).unwrap();
    let target = parse_guid(&input.target).unwrap();
    let heroes = HeroCatalog::from_json(
        &json!({
            (&input.hero): {"name":"Fixture","class":"Damage","body":input.target}
        })
        .to_string(),
    )
    .unwrap();
    let mut scene = PreparedScene::fixture_for_owner_admission(heroes);
    let bundle = json!({
        "version":1,"bodies":{},"missing":[],
        "entities":{(&input.source):{
            "name":"Possessable","weapons":[],"graphs":[{"graph":42,"m_75408640":0}]
        }},
        "graphs":[{
            "index":42,"items":0,"nodes":[],"states":[],"entries":[],"remote":[],
            "sync_vars":[],"containers":{},"unknown_nodes":[],"fields":{},
            "header":{"m_nodesBitCount":4,"m_statesBitCount":4,
                "m_remoteSyncNodesBitCount":4,"m_syncVarsBitCount":4}
        }]
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    assert!(graphs.entity_body(source).is_some());
    scene
        .simulation_mut()
        .set_script_graphs(Arc::new(graphs), 1);
    let card = PlayerCard::default();
    let viewer = PlayerAppearance {
        entity: OWNER,
        slot: 0,
        team: 0,
        card: &card,
    };
    let mut world = WorldDelivery::new(OWNER);
    world.started = Some(FIRST_TICK);
    world.created.insert(OWNER);
    world.input.processed = Some(FIRST_TICK);
    world
        .controller
        .full_owner(FIRST_TICK, |_| Ok(crate::bits::BitWriter::new()))
        .unwrap();
    world.controller.arrived(1);
    let before = world.controller.latest_data();
    let active = avatar(4, 1);
    let candidate = avatar(5, expected.generation);
    let old = damaged_owner(active.entity, FIRST_TICK, input.source_health);
    let request = Arc::clone(&old.pending_transfer);
    activate_synthetic_runtime(&mut world, scene.simulation_mut(), active, hero, old);
    scene
        .simulation_mut()
        .player_body_mut(active)
        .unwrap()
        .body_template = source;
    world.bound = Some(active);
    world.created.insert(active.entity);
    let pet = input.temporary_target;
    scene.simulation_mut().spawn_room_pet(
        active.entity,
        0,
        pet,
        target,
        None,
        [0.0; 3],
        0,
        None,
        None,
        FIRST_TICK,
    );
    assert_eq!(scene.simulation_mut().take_created()[0].entity, pet);
    let outcomes = Arc::new(Mutex::new(input.factory));
    let attempts = Arc::clone(&outcomes);
    scene.owner_body_factory = Some(Arc::new(move |definition, spawn, setup| {
        assert!(setup.is_transfer_spawn);
        assert_eq!(
            (definition.guid, definition.body, spawn.entity),
            (hero, target, candidate.entity)
        );
        let mut runtime = damaged_owner(spawn.entity, spawn.frame, input.source_health);
        match attempts.lock().unwrap().pop_front().unwrap() {
            Startup::Error => return Err(io::Error::other("transfer factory rejected")),
            Startup::Absent => return Ok(None),
            Startup::BadEncoding => {
                runtime.component = Component::start(
                    Arc::clone(&runtime.graphs),
                    spawn.entity,
                    [(0, ScriptValue::Bool(true))].into_iter().collect(),
                    vec![Root::new(1, 42)],
                    spawn.frame,
                    &mut EmptyWorld,
                    MAX_INIT_WORK,
                )
                .unwrap();
                let encoder = runtime.encoder();
                let owner = encoder
                    .project(runtime.snapshot().unwrap(), View::Owner)
                    .unwrap();
                assert!(encoder.full(&owner).is_err());
            }
            Startup::Ready => {}
        }
        Ok(Some(Box::new(runtime)))
    }));
    let submit = |scene: &mut PreparedScene| {
        if revert {
            scene
                .simulation_mut()
                .insert_pending_duplicate_revert_with_hp(
                    OWNER,
                    target,
                    Some(input.revert_floor),
                    0,
                );
        } else {
            *request.lock().unwrap() = Some(target);
        }
    };
    let fire = FIRST_TICK + 1;
    world.queue_commands(
        fire,
        &[
            Command {
                buttons: FIRE,
                ..forward(fire)
            },
            forward(fire + 1),
        ],
    );
    for rejected in 1..=expected.rejections {
        submit(&mut scene);
        for _ in 0..2 {
            world
                .advance_body_swap(&mut scene, &viewer, fire, RETAIL_QUANTA, Duration::ZERO)
                .unwrap();
        }
        assert_eq!(world.runtime_diagnostics.len(), rejected);
        assert_eq!(world.active_body_id(), Some(active));
        assert_eq!(world.body_script.as_ref().unwrap().id, active);
        assert_eq!(world.bound, Some(active));
        assert!(world.queued.is_empty());
        assert_eq!(world.controller.latest_data(), before);
        assert_eq!(world.input.processed, Some(FIRST_TICK));
        assert_eq!(world.next_body(Duration::ZERO), Some(candidate.entity));
        let state = scene.simulation().player_body(active).unwrap();
        assert!(state.runtime.is_some());
        assert_eq!(state.body_template, source);
        assert_eq!(state.vitals().unwrap().total(), input.source_health);
        assert_eq!(scene.simulation().active_room_pets(), 1);
        assert!(scene.simulation_mut().take_created().is_empty());
        assert!(scene.simulation_mut().take_retired_enemies().is_empty());
        assert!(scene.simulation_mut().take_player_events().is_empty());
    }

    for (frame, held) in [(fire, FIRE), (fire + 1, 0)] {
        assert_eq!(
            world
                .advance_input(&mut scene, &viewer, RETAIL_QUANTA, 1)
                .unwrap(),
            (1, false)
        );
        assert_eq!(world.input.processed, Some(frame));
        assert_eq!(world.body_script.as_ref().unwrap().frame, frame);
        assert_eq!(
            scene.simulation().player_body(active).unwrap().last_buttons,
            held
        );
    }
    let state = scene.simulation().player_body(active).unwrap();
    assert_eq!(
        (
            state.pending_pressed_buttons,
            state.pending_released_buttons
        ),
        (FIRE, FIRE)
    );
    submit(&mut scene);
    for tick in [fire + 2, fire + 3] {
        world
            .advance_body_swap(&mut scene, &viewer, tick, RETAIL_QUANTA, Duration::ZERO)
            .unwrap();
    }
    assert!(outcomes.lock().unwrap().is_empty());
    assert_eq!(world.active_body_id(), Some(candidate));
    assert_eq!(world.body_script.as_ref().unwrap().id, candidate);
    assert_eq!(world.input.processed, Some(fire + 1));
    assert!(scene.simulation().player_body(active).is_none());
    let state = scene.simulation().player_body(candidate).unwrap();
    assert_eq!(state.body_template, target);
    assert_eq!(state.last_buttons, 0);
    assert_eq!(
        state.vitals().unwrap().total(),
        if revert {
            input.revert_floor
        } else {
            input.source_health
        }
    );
    assert_eq!(scene.simulation_mut().take_retired_enemies(), vec![pet]);
    let retained = if revert {
        expected.retained_on_revert
    } else {
        expected.retained_on_transfer
    };
    assert_eq!(scene.simulation().active_room_pets(), retained);
    assert_eq!(scene.simulation_mut().take_created().len(), retained);
    assert!(matches!(
        scene.simulation_mut().take_player_events().as_slice(),
        [PlayerBodyEvent::Retired { id: retired, .. }, PlayerBodyEvent::Created { id: created, .. }]
            if *retired == active && *created == candidate
    ));
    let stale = Arc::new(record(OWNER, Delivery::Possession(active)));
    let queued = world.queued.len();
    for arrived in [false, true] {
        world.acknowledge(outcome(Arc::clone(&stale), arrived), Duration::ZERO);
        assert_eq!(world.bound, None);
        assert_eq!(world.queued.len(), queued);
    }
}

#[test]
fn rejected_script_transfers_preserve_runtime_boarded_pet_and_command_edges() {
    check_transfer(false);
}

#[test]
fn rejected_combat_reverts_only_apply_health_to_the_committed_generation() {
    check_transfer(true);
}

#[test]
fn rejected_owner_wire_keeps_temporary_control_and_pending_revert_until_commit() {
    let Contract {
        input, expected, ..
    } = contract();
    let hero = parse_guid(&input.hero).unwrap();
    let source = parse_guid(&input.source).unwrap();
    let catalog = HeroCatalog::from_json(
        &json!({
            (&input.hero): {"name":"Fixture","class":"Damage","body":input.target}
        })
        .to_string(),
    )
    .unwrap();
    let mut scene = PreparedScene::fixture_for_owner_admission(catalog);
    scene.owner_body_factory = Some(Arc::new(move |_, spawn, _| {
        Ok(Some(Box::new(synthetic_owner(
            spawn.entity,
            spawn.frame,
            Arc::default(),
        ))))
    }));
    let selection = scene.heroes().get(hero).unwrap().clone();
    let card = PlayerCard::default();
    let viewer = PlayerAppearance {
        entity: OWNER,
        slot: 0,
        team: 0,
        card: &card,
    };
    let mut world = WorldDelivery::new(OWNER);
    world.started = Some(FIRST_TICK);
    world.created.insert(OWNER);
    world.input.processed = Some(FIRST_TICK);
    world
        .controller
        .full_owner(FIRST_TICK, |_| Ok(crate::bits::BitWriter::new()))
        .unwrap();
    world.controller.arrived(1);
    let active = avatar(4, 1);
    activate_script(
        &mut world,
        scene.simulation_mut(),
        active,
        hero,
        Arc::default(),
    );
    world.bound = Some(active);
    world.created.insert(active.entity);
    let target = input.temporary_target;
    scene.simulation_mut().spawn_room_pet(
        active.entity,
        0,
        target,
        source,
        None,
        [0.0; 3],
        0,
        None,
        None,
        FIRST_TICK,
    );
    assert_eq!(scene.simulation_mut().take_created()[0].entity, target);
    world.temporary_control = Some(TemporaryControlDelivery {
        source: active,
        lease: TemporaryControl {
            key: crate::script_init::MoveToKey {
                instance: 1,
                raw: 1,
                activation: 1,
                start_ms: 0,
            },
            target,
        },
        active: true,
        possession_acked: true,
        stream: BodyStream::new(target),
    });
    let occupied = avatar(5, 1);
    scene
        .simulation_mut()
        .spawn_player_body(PlayerBodyState::new(
            occupied,
            OWNER + 0x100,
            1,
            0,
            hero,
            empty_mover(),
            None,
            FIRST_TICK,
            None,
        ))
        .unwrap();
    let submit = |scene: &mut PreparedScene| {
        scene
            .simulation_mut()
            .insert_pending_duplicate_revert_with_hp(OWNER, source, Some(input.revert_floor), 0);
    };
    let replace = |world: &mut WorldDelivery, scene: &mut PreparedScene| {
        world.switch(
            scene,
            &viewer,
            FIRST_TICK,
            RETAIL_QUANTA,
            occupied.entity,
            (&selection, SkinTheme::default()),
        )
    };
    submit(&mut scene);
    let error = replace(&mut world, &mut scene).unwrap_err();
    assert!(error.to_string().contains("is owned by"), "{error}");
    assert_eq!(world.active_body_id(), Some(active));
    assert_eq!(world.bound, Some(active));
    assert!(world.queued.is_empty());
    let control = world.temporary_control.as_ref().unwrap();
    assert!(control.active && control.possession_acked);
    assert_eq!((control.source, control.lease.target), (active, target));
    assert_eq!(scene.simulation().active_room_pets(), 1);
    assert!(scene.simulation_mut().take_retired_enemies().is_empty());
    assert_eq!(
        scene
            .simulation_mut()
            .take_pending_duplicate_revert_with_hp(OWNER),
        Some((source, Some(input.revert_floor)))
    );
    assert!(
        scene
            .simulation()
            .player_body(active)
            .unwrap()
            .runtime
            .is_some()
    );
    assert!(scene.simulation().player_body(occupied).is_some());
    assert!(scene.simulation_mut().take_player_events().is_empty());

    assert!(scene.simulation_mut().retire_player_body(occupied));
    submit(&mut scene);
    replace(&mut world, &mut scene).unwrap();
    assert_eq!(world.active_body_id(), Some(avatar(5, expected.generation)));
    assert!(world.temporary_control.is_none());
    assert_eq!(scene.simulation_mut().take_retired_enemies(), vec![target]);
    assert_eq!(
        scene.simulation_mut().take_pending_duplicate_revert(OWNER),
        None
    );
}
