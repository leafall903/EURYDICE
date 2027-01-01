use super::super::{ControlHud, MAX_INIT_WORK, RoomPublicationSubject};
use super::*;
use crate::{
    game_combat::RoomSimulation,
    game_content::MapCatalog,
    pvp_mode::{ControlRound, MODE_CONTROL, PvpObjectiveRuntime, START_IMMEDIATELY},
    scene_assets::PreparedScene,
};
use serde_json::{Value as Json, json};
use std::time::Duration;

fn contract() -> Json {
    let contract: Json = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/control-phase-source-v1.json"
    )))
    .unwrap();
    assert_eq!(contract["schema_version"], 1);
    assert_eq!(contract["case_id"], "control-phase-source-v1");
    contract
}

#[test]
fn control_phase_checks_source_instance_site_and_start_time() {
    let case = contract();
    let input = &case["input"];
    let source = input["source"].as_u64().unwrap() as u32;
    let bundle = json!({
        "version":1,"bodies":{},"missing":[],"graphs":[{
            "index":1,"items":2,"states":[1],"entries":[0],"nodes":[
                {"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"class":"STUStatescriptEntry",
                 "client_only":false,"server_only":false,
                 "fields":{"m_outPlug":{"$":"STUStatescriptOutputPlug","links":[[1,"m_beginPlug"]]}}},
                {"pos":1,"uid":1,"rid":1,"remote":-1,"state":0,"class":"STU_38EE1100",
                 "client_only":false,"server_only":false,
                 "fields":{"m_2BBEEAB8":1,"m_67FD6A60":0,"m_gameMessage":{"m_gameMessage":input["topic"]},
                     "m_target":{"$":"STU_1D719351","m_111E4A0E":0,"m_1199BFE0":0,"m_6A8DB059":1},
                     "m_params":[]}}
            ],
            "remote":[],"sync_vars":[],"containers":{},"unknown_nodes":[],"fields":{},
            "header":{"m_nodesBitCount":4,"m_statesBitCount":4,"m_remoteSyncNodesBitCount":4,"m_syncVarsBitCount":4}
        }]
    });
    let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    let binding = PublicationBinding::bind(graphs.graph(1).unwrap().node(1).unwrap()).unwrap();
    let mut ecs = bevy_ecs::world::World::new();
    let subject = ecs
        .spawn(RoomPublicationSubject {
            wire: source,
            position: None,
        })
        .id();
    let mut host = RoomScriptWorld::new(&mut ecs, subject);
    let mut mode = Component::start(
        Arc::new(graphs),
        source,
        Variables::new(),
        vec![Root::new(MODE_ROOT_INSTANCE, 1), Root::new(RECEIVER, 1)],
        0,
        &mut host,
        MAX_INIT_WORK,
    )
    .unwrap();
    let mut rows = phase_publications(&mut mode, &mut host).unwrap();
    assert_eq!(rows.len(), 2);
    rows.sort_by_key(|row| row.source.instance);
    assert_eq!(rows[0].message, rows[1].message);
    let mut candidates: [_; 6] = std::array::from_fn(|_| rows[0].clone());
    candidates[1] = rows[1].clone();
    candidates[2].source.entity += 1;
    candidates[3].source.graph += 1;
    candidates[4].source.node = None;
    candidates[5].started_ms += 1;
    let accepted: Vec<_> = candidates
        .iter()
        .map(|row| matches_body(&mode, Some(binding), Some(row)))
        .collect();
    assert_eq!(json!(accepted), case["expected"]["accept_publications"]);
    assert!(!matches_body(&mode, None, Some(&rows[0])));
    assert!(!matches_body(&mode, Some(binding), None));
}

fn prepare(input: &Json) -> PreparedScene {
    let runtime = crate::test_support::runtime::shared_runtime_104319();
    let mut map = MapCatalog::load(runtime.root_dir().join("data/game_maps_174.json"))
        .unwrap()
        .game_map(
            orpheus_core::parse_guid(input["map"].as_str().unwrap()).unwrap(),
            MODE_CONTROL,
            "Control",
            false,
            &[6, 6],
        )
        .unwrap();
    map.capture_course
        .as_mut()
        .unwrap()
        .control
        .as_mut()
        .unwrap()
        .rules
        .points_to_win = Some(input["points_to_win"].as_u64().unwrap() as u32);
    runtime
        .scene_assets()
        .prepare_custom(map, 0, START_IMMEDIATELY)
        .unwrap()
}

fn round(room: &mut RoomSimulation) -> &mut ControlRound {
    let Some(PvpObjectiveRuntime::Control(round)) = room.pvp_objective_mut() else {
        panic!("missing Control objective");
    };
    round
}

fn assert_phase(room: &RoomSimulation, expected: &Json, winner: Option<u8>) -> RoomPublication {
    let hud = room.world.resource::<ControlHud>();
    let view = &hud.view.phase;
    let index = hud.phase.live_phase(&hud.mode).unwrap().unwrap();
    assert_eq!(
        json!([index, view.provider, view.body_publication]),
        *expected
    );
    assert_eq!(
        view.receiver_inputs.get(&WINNER).cloned(),
        winner.map(|team| Value::Integer(i64::from(team)))
    );
    let row = hud.body_phase_publication.as_ref().unwrap();
    assert!(matches_body(
        &hud.mode,
        hud.phase.publishers[index].body,
        Some(row)
    ));
    row.clone()
}

// Match the room tick order. HUD sync binds the authored deadlines at the
// result edge. Later samples must advance the objective before projecting it.
fn advance(room: &mut RoomSimulation, at: Duration) {
    round(room).advance(at.as_secs_f64(), &[]);
    room.sync_control_hud(at).unwrap();
}

#[test]
#[ignore = "tier:t3a-runtime: requires prepared 104319 Control map and mode graph"]
fn prepared_control_phase_sources_follow_repeated_and_alternating_winners() {
    let case = contract();
    let timing: Json = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/control-round-v1.json"
    )))
    .unwrap();
    let clock = &timing["expected"]["intermission_clock"];
    let offset = |key: &str| Duration::from_nanos(clock[key].as_u64().unwrap());
    let expected = &case["expected"];
    let input = &case["input"];
    let series: Vec<Vec<u8>> = serde_json::from_value(input["winners"].clone()).unwrap();
    for (game, winners) in series.iter().enumerate() {
        let mut scene = prepare(input);
        let room = scene.simulation_mut();
        let mut now = 1;
        round(room).start_setup(now as f64);
        room.sync_control_hud(Duration::from_secs(now)).unwrap();
        let mut wins = [0; 2];
        for (index, &winner) in winners.iter().enumerate() {
            assert_eq!(round(room).phase, MatchPhase::Setup);
            assert_eq!(round(room).round_index, index);
            now += 90;
            advance(room, Duration::from_secs(now));
            assert_eq!(round(room).phase, MatchPhase::Active);
            let active = assert_phase(room, &expected["active"], None);
            now += 1;
            round(room).finish_round(winner, now as f64);
            wins[usize::from(winner)] += 1;
            let ended = Duration::from_secs(now);
            room.sync_control_hud(ended).unwrap();
            assert_eq!(round(room).round_wins, wins);
            assert_eq!(round(room).round_winner, Some(winner));
            if index + 1 == winners.len() {
                assert_eq!(expected["winning_team"][game], winner);
                assert_eq!(round(room).phase, MatchPhase::Complete);
                assert_eq!(round(room).winner, Some(winner));
                let result = assert_phase(room, &expected["terminal"], Some(winner));
                advance(room, Duration::from_secs(now + 1));
                assert_eq!(
                    assert_phase(room, &expected["terminal"], Some(winner)),
                    result
                );
                assert_eq!(round(room).round_wins, wins);
                room.world.resource_scope(
                    |ecs, mut hud: bevy_ecs::change_detection::Mut<'_, ControlHud>| {
                        let mut host = RoomScriptWorld::new(ecs, hud.subject).with_viewer_team(-1);
                        hud.mode
                            .set_instance_variable(
                                RECEIVER,
                                WINNER,
                                Value::Integer(i64::from(1 - winner)),
                                &mut host,
                            )
                            .unwrap();
                        assert!(hud.phase.view(&hud.mode).is_err());
                    },
                );
                let error = room
                    .sync_control_hud(Duration::from_secs(now + 1))
                    .unwrap_err();
                assert!(error.to_string().contains("winner and receiver disagree"));
            } else {
                let summary = assert_phase(room, &expected["summary"], None);
                assert_ne!(summary.source, active.source);
                let release = ended + offset("summary_wall_ns");
                let setup = ended + offset("setup_wall_ns");
                assert_eq!(round(room).deadline, release.as_secs_f64());
                advance(room, release - Duration::from_millis(1));
                assert_eq!(round(room).phase, MatchPhase::RoundEnd);
                assert!(room.world.resource::<ControlHud>().slow_active());
                assert_eq!(assert_phase(room, &expected["summary"], None), summary);
                for at in [
                    release,
                    release,
                    ended + Duration::from_secs(9),
                    ended + offset("number_wall_ns"),
                ] {
                    advance(room, at);
                    assert_eq!(round(room).phase, MatchPhase::Complete);
                    assert_eq!(round(room).deadline, setup.as_secs_f64());
                    assert_eq!(round(room).winner, None);
                    assert_eq!(round(room).round_winner, Some(winner));
                    assert_eq!(round(room).round_index, index);
                    assert_eq!(round(room).round_wins, wins);
                    assert!(!room.world.resource::<ControlHud>().slow_active());
                    assert_eq!(assert_phase(room, &expected["summary"], None), summary);
                }
                now += 16;
                for at in [setup, Duration::from_secs(now)] {
                    advance(room, at);
                    assert_eq!(round(room).phase, MatchPhase::Setup);
                    assert_eq!(round(room).round_index, index + 1);
                    assert_eq!(round(room).round_winner, None);
                    assert_eq!(round(room).round_wins, wins);
                    let hud = room.world.resource::<ControlHud>();
                    assert_eq!(hud.phase.live_phase(&hud.mode).unwrap(), Some(2));
                    assert!(hud.body_phase_publication.is_none());
                }
            }
        }
    }
}

#[test]
#[ignore = "tier:t3a-runtime: requires prepared 104319 Control map and mode graph"]
fn prepared_control_unchanged_round_rejects_conflicting_phase_projection() {
    let case = contract();
    let mut scene = prepare(&case["input"]);
    let room = scene.simulation_mut();
    round(room).start_setup(0.0);
    round(room).advance(90.0, &[]);
    let now = Duration::from_secs(90);
    room.sync_control_hud(now).unwrap();
    let previous = assert_phase(room, &case["expected"]["active"], None);
    let conflict = case["expected"]["summary"][0].as_i64().unwrap();
    // A stale local view is recoverable while the root and its live sends agree.
    {
        let mut hud = room.world.resource_mut::<ControlHud>();
        hud.view.phase.mode_phase = Value::Integer(conflict);
        hud.view.phase.provider = case["expected"]["summary"][1].as_u64().unwrap() as u16;
    }
    room.sync_control_hud(now).unwrap();
    assert_eq!(
        assert_phase(room, &case["expected"]["active"], None),
        previous
    );
    let hud = room.world.resource::<ControlHud>();
    assert_eq!(
        Some(hud.view.phase.mode_phase.clone()),
        hud.mode.resolved_variable(MODE_ROOT_INSTANCE, MODE_PHASE)
    );
    // A contradictory live stack must fail before any replacement is published.
    room.world.resource_scope(
        |ecs, mut hud: bevy_ecs::change_detection::Mut<'_, ControlHud>| {
            let mut host = RoomScriptWorld::new(ecs, hud.subject).with_viewer_team(-1);
            hud.mode
                .set_instance_variable(
                    MODE_ROOT_INSTANCE,
                    MODE_PHASE_INPUT.id,
                    Value::Integer(conflict),
                    &mut host,
                )
                .unwrap();
            hud.mode.run_now(&mut host).unwrap();
            assert!(hud.phase.view(&hud.mode).is_err());
        },
    );
    let error = room.sync_control_hud(now).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("phase stack and live publishers disagree")
    );
    let hud = room.world.resource::<ControlHud>();
    assert_eq!(hud.body_phase_publication.as_ref(), Some(&previous));
}
