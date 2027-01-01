use std::sync::Arc;

use serde_json::{Value as Json, json};

use super::{DeathmatchRound, EliminationRound, MatchPhase, PvpObjectiveRuntime, RoomSimulation};
use crate::pvp_mode::{CtfRound, FlagState};
use crate::{
    collision_cache::{CollisionCache, Mesh, Triangle},
    collision_scene::CollisionScene,
    contact_world::ContactWorld,
    game_clock::TICK_PERIOD,
    game_combat::PlayerBodyState,
    game_instance::FREE_FOR_ALL_TEAM,
    game_replication::BodyId,
    mover::Mover,
    mover_settings::{MoverCatalog, MoverSettings, SOLDIER_BODY},
    scene_assets::BotQueries,
    script_player::fixture_body_factory,
    vitals::Death,
};

fn contract() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/room-death-credit-v1.json"
    ))
    .unwrap()
}

fn spawn(
    room: &mut RoomSimulation,
    slot: u8,
    team: u8,
    position: [f64; 3],
    generation: u64,
    new_owner: bool,
) -> (BodyId, u32) {
    let (factory, mut spawn) = fixture_body_factory();
    spawn.entity += u32::from(slot) * 16;
    spawn.controller += u32::from(slot) * 16 + u32::from(new_owner) * 8;
    spawn.slot = slot;
    spawn.pose.position = position;
    let id = BodyId {
        entity: spawn.entity,
        generation,
    };
    room.spawn_player_body(PlayerBodyState::new(
        id,
        spawn.controller,
        slot,
        team,
        crate::game_heroes::SOLDIER,
        mover(position),
        Some(Box::new(factory.start(spawn).unwrap())),
        spawn.frame,
        None,
    ))
    .unwrap();
    (id, spawn.controller)
}

fn mover(position: [f64; 3]) -> Mover {
    Mover::new(
        MoverSettings::default(),
        Arc::new(ContactWorld::new(Vec::new()).unwrap()),
        position,
        0,
        0x18,
    )
    .unwrap()
}

fn step(room: &mut RoomSimulation, frame: u32) {
    let movers = MoverCatalog::with_entries([(SOLDIER_BODY, MoverSettings::default())]);
    let cache = CollisionCache {
        header: serde_json::from_value(
            json!({"meshes":[[3,1]],"hulls":0,"models":0,"placements":0,"identifiers":[]}),
        )
        .unwrap(),
        meshes: vec![Mesh {
            vertices: vec![[-5.0, 0.0, 0.0], [-5.0, 2.0, 0.0], [-5.0, 0.0, 1.0]],
            triangles: vec![Triangle {
                corners: [0, 1, 2],
                wings: [-1; 3],
                mask: 0x18,
                surface: 0,
            }],
        }],
        hulls: vec![],
        models: vec![],
        placements: vec![],
    };
    let ground = CollisionScene::movement_probe(&cache, &Default::default()).unwrap();
    let ffa = matches!(room.pvp_objective(), Some(PvpObjectiveRuntime::Deathmatch(r)) if r.ffa);
    let queries = BotQueries::new(ffa, &movers, &ground, None);
    assert!(
        room.finish_tick(&queries, frame, TICK_PERIOD * frame)
            .unwrap()
            .is_empty()
    );
}

fn kill(room: &mut RoomSimulation, input: &Json, victim: BodyId, source: u32, frame: u32) {
    let now = TICK_PERIOD * frame;
    let death = Death {
        killer: source,
        frame,
        time: now.as_secs_f64(),
    };
    assert!(
        room.apply_test_damage(victim.entity, input["damage"].as_f64().unwrap(), death, now)
            .unwrap()
    );
    assert!(!room.player_body(victim).unwrap().alive());
    // Delivery can drain its own notices before the objective step.
    let notices = room.take_player_deaths();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].body, victim);
    assert_eq!(notices[0].source, source);
}

fn deathmatch(room: &RoomSimulation) -> &DeathmatchRound {
    let Some(PvpObjectiveRuntime::Deathmatch(round)) = room.pvp_objective() else {
        panic!("missing deathmatch");
    };
    round
}

#[test]
fn final_blow_requires_both_original_bodies_through_the_room_step() {
    let case = contract();
    let input = &case["input"];
    let expected = &case["expected"];
    let frame = serde_json::from_value::<u32>(input["active_frame"].clone()).unwrap();
    let [a, b]: [[f64; 3]; 2] = serde_json::from_value(input["positions"].clone()).unwrap();
    for ffa in [true, false] {
        for change in ["none", "killer", "victim", "leave", "new_owner", "team"] {
            let mut room = RoomSimulation::new(Vec::new()).unwrap();
            room.set_free_for_all(ffa);
            let mut round = if ffa {
                DeathmatchRound::new_ffa(Default::default(), false)
            } else {
                DeathmatchRound::new_tdm(Default::default())
            };
            round.score_to_win = serde_json::from_value(input["limit"].clone()).unwrap();
            room.set_pvp_objective(PvpObjectiveRuntime::Deathmatch(round), false);
            let teams = if ffa { [FREE_FOR_ALL_TEAM; 2] } else { [0, 1] };
            let (killer, owner) = spawn(&mut room, 0, teams[0], a, 1, false);
            let (victim, _) = spawn(&mut room, 1, teams[1], b, 1, false);
            step(&mut room, frame - 1);
            kill(&mut room, input, victim, killer.entity, frame);
            match change {
                "killer" => {
                    spawn(&mut room, 0, teams[0], a, 2, false);
                }
                "victim" => {
                    spawn(&mut room, 1, teams[1], b, 2, false);
                }
                "leave" | "new_owner" => {
                    assert_eq!(room.retire_player_owner(owner), Some(killer));
                    if change == "new_owner" {
                        spawn(&mut room, 0, teams[0], a, 2, true);
                    }
                }
                "team" => room.player_body_mut(killer).unwrap().team = 1,
                "none" => {}
                _ => unreachable!(),
            }
            step(&mut room, frame);
            let credited = change == "none";
            let round = deathmatch(&room);
            let score = if ffa {
                assert_eq!(round.player_scores.len(), usize::from(credited));
                round.player_scores.get(&owner).copied().unwrap_or_default()
            } else {
                assert_eq!(round.team_scores[1], 0);
                round.team_scores[0]
            };
            let key = if credited {
                "current_credit"
            } else {
                "stale_credit"
            };
            assert_eq!(json!(score), expected[key]);
            assert_eq!(room.take_match_winner(), credited.then_some(0));
            step(&mut room, frame + 1);
            assert_eq!(room.take_match_winner(), None);
            assert!(room.take_player_deaths().is_empty());
            assert_eq!(
                json!(room.scoreboard_mut().player(owner).unwrap().final_blows),
                expected["original_final_blows"]
            );
            if change == "new_owner" {
                let new_owner = room
                    .player_body(room.player_handle_for_wire(killer.entity).unwrap())
                    .unwrap()
                    .owner;
                assert_ne!(new_owner, owner);
                assert_eq!(
                    json!(room.scoreboard_mut().player(new_owner).unwrap().final_blows),
                    expected["replacement_final_blows"]
                );
            }
        }
    }
}

#[test]
fn team_credit_precedes_penalties_and_unresolved_attackers_are_not_suicides() {
    let case = contract();
    let input = &case["input"];
    let expected = &case["expected"];
    let frame = serde_json::from_value::<u32>(input["active_frame"].clone()).unwrap();
    let [a, b]: [[f64; 3]; 2] = serde_json::from_value(input["positions"].clone()).unwrap();
    for source in [
        None,
        Some(0),
        Some(serde_json::from_value(input["unknown_source"].clone()).unwrap()),
    ] {
        let mut room = RoomSimulation::new(Vec::new()).unwrap();
        room.set_pvp_objective(
            PvpObjectiveRuntime::Deathmatch(DeathmatchRound::new_tdm(Default::default())),
            false,
        );
        let (killer, _) = spawn(&mut room, 0, 0, a, 1, false);
        let (victim, _) = spawn(&mut room, 1, 1, b, 1, false);
        step(&mut room, frame - 1);
        kill(&mut room, input, victim, killer.entity, frame);
        kill(
            &mut room,
            input,
            killer,
            source.unwrap_or(killer.entity),
            frame,
        );
        let scores = if source.is_some_and(|s| s != 0) {
            "team_win"
        } else {
            "penalty_score"
        };
        for offset in 0..=1 {
            step(&mut room, frame + offset);
            assert_eq!(json!(deathmatch(&room).team_scores), expected[scores]);
            assert_eq!(room.take_match_winner(), None);
        }
    }
}

#[test]
fn elimination_awards_the_live_team_once_after_the_last_body_is_lost() {
    let case = contract();
    let input = &case["input"];
    let frame = serde_json::from_value::<u32>(input["active_frame"].clone()).unwrap();
    let [a, b]: [[f64; 3]; 2] = serde_json::from_value(input["positions"].clone()).unwrap();
    for leave in [false, true] {
        let mut room = RoomSimulation::new(Vec::new()).unwrap();
        let mut round = EliminationRound::new(Default::default());
        round.rounds_to_win = serde_json::from_value(input["limit"].clone()).unwrap();
        room.set_pvp_objective(PvpObjectiveRuntime::Elimination(round), false);
        let (victim, owner) = spawn(&mut room, 0, 0, a, 1, false);
        let (survivor, _) = spawn(&mut room, 1, 1, b, 1, false);
        step(&mut room, frame - 1);
        if leave {
            assert_eq!(room.retire_player_owner(owner), Some(victim));
        } else {
            kill(&mut room, input, victim, survivor.entity, frame);
        }
        for offset in 0..=1 {
            step(&mut room, frame + offset);
            let Some(PvpObjectiveRuntime::Elimination(round)) = room.pvp_objective() else {
                panic!("missing elimination");
            };
            assert_eq!(json!(round.scores), case["expected"]["elimination_win"]);
            assert_eq!(round.phase, MatchPhase::Complete);
            assert_eq!(room.take_match_winner(), (offset == 0).then_some(1));
        }
    }
}

fn flag_contract() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/room-flag-possession-v1.json"
    ))
    .unwrap()
}

fn flags(room: &RoomSimulation) -> &CtfRound {
    let Some(PvpObjectiveRuntime::Ctf(round)) = room.pvp_objective() else {
        panic!("missing flags");
    };
    round
}

fn take_flag(input: &Json) -> (RoomSimulation, BodyId, u32, u32) {
    let frame: u32 = serde_json::from_value(input["pickup_frame"].clone()).unwrap();
    let ticks: u32 = serde_json::from_value(input["regulation_ticks"].clone()).unwrap();
    let bases: [[f64; 3]; 2] = serde_json::from_value(input["bases"].clone()).unwrap();
    let mut room = RoomSimulation::new(Vec::new()).unwrap();
    let mut round = CtfRound::new(bases, Default::default());
    round.match_seconds = (TICK_PERIOD * ticks).as_secs_f64();
    room.set_pvp_objective(PvpObjectiveRuntime::Ctf(round), false);
    let (id, owner) = spawn(&mut room, 0, 0, bases[1], 1, false);
    step(&mut room, frame - ticks - 1);
    assert_eq!(flags(&room).flags, [FlagState::AtBase; 2]);
    step(&mut room, frame);
    assert_eq!(flags(&room).phase, MatchPhase::Unlock);
    assert_eq!(
        flags(&room).flags[1],
        FlagState::Carried { carrier: id.entity }
    );
    (room, id, owner, frame)
}

#[test]
fn overtime_capture_requires_the_body_and_team_that_took_the_flag() {
    let case = flag_contract();
    let input = &case["input"];
    for change in ["none", "replacement", "leave", "new_owner", "team"] {
        let (mut room, carrier, owner, frame) = take_flag(input);
        let home = flags(&room).base_positions[0];
        match change {
            "replacement" => {
                spawn(&mut room, 0, 0, home, 2, false);
            }
            "leave" | "new_owner" => {
                assert_eq!(room.retire_player_owner(owner), Some(carrier));
                if change == "new_owner" {
                    spawn(&mut room, 0, 0, home, 2, true);
                }
            }
            "team" | "none" => {
                let body = room.player_body_mut(carrier).unwrap();
                body.mover = mover(home);
                if change == "team" {
                    body.team = 1;
                }
            }
            _ => unreachable!(),
        }
        let captured = change == "none";
        for offset in 1..=2 {
            step(&mut room, frame + offset);
            let round = flags(&room);
            let scores = if captured { "capture" } else { "revoked" };
            assert_eq!(json!(round.scores), case["expected"][scores]);
            assert_eq!(round.flags[1], FlagState::AtBase);
            assert_eq!(
                round.phase,
                if captured {
                    MatchPhase::Complete
                } else {
                    MatchPhase::Unlock
                }
            );
            assert_eq!(
                room.take_match_winner(),
                (captured && offset == 1).then_some(0)
            );
        }
        if matches!(change, "leave" | "new_owner" | "replacement") {
            let away = flags(&room).base_positions[1];
            let fresh = if change == "leave" {
                spawn(&mut room, 0, 0, away, 2, true).0
            } else {
                let id = room.player_handle_for_wire(carrier.entity).unwrap();
                room.player_body_mut(id).unwrap().mover = mover(away);
                id
            };
            assert_ne!(fresh, carrier);
            step(&mut room, frame + 3);
            assert_eq!(
                flags(&room).flags[1],
                FlagState::Carried {
                    carrier: fresh.entity
                }
            );
            room.player_body_mut(fresh).unwrap().mover = mover(home);
            step(&mut room, frame + 4);
            assert_eq!(json!(flags(&room).scores), case["expected"]["capture"]);
            assert_eq!(room.take_match_winner(), Some(0));
            step(&mut room, frame + 5);
            assert_eq!(room.take_match_winner(), None);
        }
    }
}

#[test]
fn death_drops_the_flag_and_a_later_pickup_binds_its_own_generation() {
    let case = flag_contract();
    let input = &case["input"];
    let drop: [f64; 3] = serde_json::from_value(input["drop"].clone()).unwrap();
    let delay: u32 = serde_json::from_value(input["pickup_after_ticks"].clone()).unwrap();
    for replace in [false, true] {
        let (mut room, original, _, frame) = take_flag(input);
        room.player_body_mut(original).unwrap().mover = mover(drop);
        kill(&mut room, input, original, 0, frame + 1);
        step(&mut room, frame + 1);
        let (next, _) = spawn(&mut room, 1, 0, drop, 1, false);
        step(&mut room, frame + 2);
        assert!(matches!(flags(&room).flags[1], FlagState::Dropped { pos, .. } if pos == drop));
        step(&mut room, frame + 1 + delay);
        assert_eq!(
            flags(&room).flags[1],
            FlagState::Carried {
                carrier: next.entity
            }
        );
        let home = flags(&room).base_positions[0];
        if replace {
            spawn(&mut room, 1, 0, home, 2, false);
        } else {
            room.player_body_mut(next).unwrap().mover = mover(home);
        }
        step(&mut room, frame + 2 + delay);
        let scores = if replace { "revoked" } else { "capture" };
        assert_eq!(json!(flags(&room).scores), case["expected"][scores]);
        assert_eq!(room.take_match_winner(), (!replace).then_some(0));
    }
}
