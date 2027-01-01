use super::*;
use crate::script_init::{HealthTargetFacts, RoomEntityStatus};

#[test]
#[ignore = "tier:t3a-runtime: requires a tagged separately prepared 104319 statescript catalog"]
fn prepared_final_blow_resets_authored_cooldown_and_emits_one_shared_effect() {
    let fixture: Json = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/room-confirmed-elimination-v1.json"
    )))
    .unwrap();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let (mut factory, spawn) = fixture_body_factory();
    factory.graphs = crate::test_support::runtime::shared_runtime_104319().graphs();
    // Isolate the actual native listeners without replaying a hero spawn or
    // selecting individual nodes. Both graphs receive the same room event.
    let graph = |key: &str| u32::try_from(input[key].as_u64().unwrap()).unwrap();
    let mut gameplay = Root::new(1, graph("gameplay_graph")).into_listener();
    let initial = Value::Integer(input["initial_cooldown"].as_i64().unwrap());
    gameplay.variables = Variables::from([(61, initial.clone()), (4072, Value::Bool(false))]);
    factory.roots = vec![
        gameplay,
        Root::new(2, graph("presentation_graph")).into_listener(),
    ];
    let mut runtime = factory.start(spawn).unwrap();
    let before = runtime.component.snapshot().unwrap();
    assert_eq!(before.instances[&1].variables[&61], initial);
    let action_count = before.frame_actions.len();
    let victim = 0xc000_0001;
    let target = Arc::new(HealthTargetFacts {
        target: victim,
        filter_flags: Some(
            crate::match_scene::team_bit(1).unwrap()
                | crate::match_scene::HERO_BIT
                | crate::match_scene::DEAD_BIT,
        ),
        room_status: Some(RoomEntityStatus {
            team: Some(1),
            alive: false,
        }),
        tags: TargetTagEffects::default().snapshot(Some(&BTreeSet::new())),
        script_state: crate::script_entity_state::EntityScriptState::Absent,
    });
    assert_eq!(
        runtime
            .receive_authored_elimination_feedback(target)
            .unwrap(),
        expected["queued_listeners"].as_u64().unwrap() as usize
    );
    let snapshot = runtime.component.snapshot().unwrap();
    let gameplay = &snapshot.instances[&1].variables;
    assert_eq!(gameplay[&393], Value::Entity(victim));
    assert_eq!(gameplay[&4072], Value::Bool(true));
    assert_eq!(
        gameplay[&61],
        Value::Integer(expected["cooldown"].as_i64().unwrap())
    );
    let presenter = &snapshot.instances[&2].variables;
    assert_eq!(presenter[&393], Value::Entity(victim));
    assert_eq!(presenter[&1798], Value::Bool(true));
    assert_eq!(
        snapshot
            .frame_actions
            .iter()
            .skip(action_count)
            .filter(|action| action.callout.instance == 2)
            .count(),
        expected["presentation_actions"].as_u64().unwrap() as usize
    );
}
