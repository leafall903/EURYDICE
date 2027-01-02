//! Bind room identity at the boundary shared by live and headless dispatch.
use super::{CareerRecorder, MatchId, Room};
use crate::game_progression::{CareerMatchRecord, CareerParticipant};

impl Room {
    pub(in crate::game_service) fn deliver_career_records(
        &mut self,
        match_id: MatchId,
        instance: u64,
        recorder: &CareerRecorder,
    ) {
        let Some(world) = &mut self.world else { return };
        let records = world.scene.simulation_mut().take_completed_career_records();
        for (owner, record) in records {
            // A departing member is already gone, but the immutable roster and
            // its card remain until the retirement callback has run.
            let Some(slot) = self.players.iter().position(|p| p.entity == owner) else {
                orpheus_core::log_warn!("career", "report owner missing from roster");
                continue;
            };
            let Some(card) = world.cards.get(slot) else {
                orpheus_core::log_warn!("career", "report owner missing roster card");
                continue;
            };
            let participant = CareerParticipant {
                match_id,
                instance,
                account: (card.account != [0; 2]).then_some(card.account),
                owner,
            };
            deliver(recorder, &self.players[slot].info.name, participant, record);
        }
    }
}

fn deliver(
    recorder: &CareerRecorder,
    name: &str,
    participant: CareerParticipant,
    mut record: CareerMatchRecord,
) {
    if record.participant.is_some_and(|prior| prior != participant) {
        orpheus_core::log_warn!("career", "refused to rebind an existing report");
        return;
    }
    record.participant = Some(participant);
    recorder(name, &record);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        contact_world::ContactWorld,
        game_combat::{PlayerBodyState, RoomSimulation},
        game_replication::BodyId,
        game_service::{
            MatchPlayer, Player, RoomMember, RoomWorld, player_entity,
            room::{InjectedFault, RoomDebugControl, RoomStage, guard_room},
        },
        game_stats::StatsCatalog,
        match_scene::PlayerCard,
        mover::Mover,
        mover_settings::MoverSettings,
        patrol_script::PatrolScript,
        scene_assets::PreparedScene,
    };
    use serde::Deserialize;
    use std::{
        sync::{Arc, mpsc},
        time::Duration,
    };

    #[derive(Deserialize)]
    struct Contract {
        schema_version: u32,
        case_id: String,
        target_build: u32,
        input: Input,
        expected: Expected,
    }

    #[derive(Deserialize)]
    struct Input {
        match_id: MatchId,
        instances: [u64; 2],
        account: [u64; 2],
        admit_frame: u32,
        leave_seconds: f64,
        rejoin_frame: u32,
        empty_leave_seconds: f64,
        return_frame: u32,
        finish_seconds: f64,
        damage: [f64; 2],
    }

    type Observation = (u64, bool, f64, u64, u64);

    #[derive(Deserialize)]
    struct Expected {
        leave: Observation,
        finish: Observation,
        board_shots: u64,
        board_damage: f64,
        reports: usize,
        finish_bonus: u64,
    }

    fn contract() -> Contract {
        let case: Contract = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/behavior/career-event-key-v1.json"
        )))
        .unwrap();
        assert_eq!(case.schema_version, 1);
        assert_eq!(case.case_id, "career-event-key");
        assert_eq!(case.target_build, 104319);
        case
    }

    fn reports() -> (CareerRecorder, mpsc::Receiver<CareerMatchRecord>) {
        let (tx, rx) = mpsc::channel();
        (
            Arc::new(move |_, record| {
                assert!(record.event_key().is_some());
                tx.send(record.clone()).unwrap();
            }),
            rx,
        )
    }

    fn roster(accounts: &[[u64; 2]]) -> Room {
        let mut scene = PreparedScene::fixture_for_bots(vec![]);
        let catalog = StatsCatalog::from_json(
            r#"{"player":{"default":[],"modes":{}},"heroes":{},"stats":{}}"#,
        )
        .unwrap();
        scene
            .simulation_mut()
            .set_stats_catalog(Arc::new(catalog), 0);
        Room {
            map: scene.map().clone(),
            players: (0..accounts.len())
                .map(|slot| Player {
                    info: MatchPlayer {
                        name: "same label".into(),
                        team: 0,
                        tournament: false,
                        ranked: false,
                    },
                    entity: player_entity(slot),
                    gone: false,
                    room_slot: None,
                })
                .collect(),
            members: (0..accounts.len())
                .map(|slot| (slot as u32 + 1, RoomMember { slot, peer: None }))
                .collect(),
            world: Some(RoomWorld {
                cards: accounts
                    .iter()
                    .map(|&account| PlayerCard {
                        account,
                        ..PlayerCard::default()
                    })
                    .collect(),
                scene: Box::new(scene),
                patrol: PatrolScript::load().unwrap(),
                patrol_generation: 0,
            }),
            custom_host: Default::default(),
            debug_control: RoomDebugControl::new(0, Duration::ZERO),
            injection: None,
        }
    }

    fn sim(room: &mut Room) -> &mut RoomSimulation {
        room.world.as_mut().unwrap().scene.simulation_mut()
    }

    fn spawn(room: &mut Room, slot: u8, generation: u64, frame: u32) -> u32 {
        let owner = player_entity(usize::from(slot));
        let mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).unwrap()),
            [f64::from(slot), 0.0, 0.0],
            0,
            8,
        )
        .unwrap();
        sim(room)
            .spawn_player_body(PlayerBodyState::new(
                BodyId {
                    entity: owner + 1,
                    generation,
                },
                owner,
                slot,
                0,
                1,
                mover,
                None,
                frame,
                None,
            ))
            .unwrap();
        owner
    }

    fn observe(record: &CareerMatchRecord) -> Observation {
        let key = record.event_key().unwrap();
        (
            key.interval,
            key.completed,
            record.duration_secs,
            record.hero_damage,
            record.shots_fired,
        )
    }

    #[test]
    fn retry_keeps_the_original_key_and_rejects_rebinding() {
        let input = contract().input;
        let (sink, rx) = reports();
        let mut room = roster(&[input.account]);
        let owner = spawn(&mut room, 0, 1, input.admit_frame);
        room.retire_member(1, input.leave_seconds).unwrap();
        room.deliver_career_records(input.match_id, input.instances[0], &sink);
        let report = rx.try_recv().unwrap();
        let key = report.event_key().unwrap();
        let expected = CareerParticipant {
            match_id: input.match_id,
            instance: input.instances[0],
            account: Some(input.account),
            owner,
        };
        assert_eq!(key.participant, expected);
        deliver(&sink, "renamed", expected, report.clone());
        assert_eq!(rx.try_recv().unwrap().event_key(), Some(key));
        deliver(
            &sink,
            "renamed",
            CareerParticipant {
                instance: input.instances[1],
                ..expected
            },
            report,
        );
        room.deliver_career_records(input.match_id, input.instances[0], &sink);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn identical_results_in_reopened_rooms_and_adjacent_seats_stay_distinct() {
        let input = contract().input;
        let (sink, rx) = reports();
        let pair = input.instances.map(|instance| {
            let mut room = roster(&[input.account, [0; 2]]);
            for slot in 0..2 {
                spawn(&mut room, slot, 1, input.admit_frame);
            }
            sim(&mut room).record_completed_career_matches(0, "test", input.finish_seconds);
            room.deliver_career_records(input.match_id, instance, &sink);
            let mut records: Vec<_> = rx.try_iter().collect();
            records.sort_by_key(|r| r.event_key().unwrap().participant.owner);
            assert_eq!(records.len(), 2);
            let a = records[0].event_key().unwrap().participant;
            let b = records[1].event_key().unwrap().participant;
            assert_eq!(a.account, Some(input.account));
            assert_eq!(b.account, None);
            assert_ne!(a.owner, b.owner);
            records.remove(0)
        });
        assert_eq!(observe(&pair[0]), observe(&pair[1]));
        assert_ne!(pair[0].event_key(), pair[1].event_key());
    }

    #[test]
    fn departure_and_reentry_only_report_the_current_interval() {
        let Contract {
            input, expected, ..
        } = contract();
        let mut room = roster(&[input.account]);
        let (sink, rx) = reports();
        let id = input.match_id;
        let instance = input.instances[0];
        let owner = spawn(&mut room, 0, 1, input.admit_frame);
        let board = sim(&mut room).scoreboard_mut();
        board.record_damage(owner, 99, input.damage[0], true, 3.0);
        board.record_shot_fired(owner, 3.0);
        board.record_hero_stat(owner, 9, 2.0, 3.0);

        // Model re-entry at body registration. The transport does not currently
        // readmit retired roster slots into the same resident.
        let sim_world = sim(&mut room);
        sim_world.flush_leaving_player_career(owner, "test", input.leave_seconds);
        assert!(sim_world.retire_player_owner(owner).is_some());
        room.deliver_career_records(id, instance, &sink);

        spawn(&mut room, 0, 2, input.rejoin_frame);
        let sim_world = sim(&mut room);
        sim_world.flush_leaving_player_career(owner, "test", input.empty_leave_seconds);
        assert!(sim_world.retire_player_owner(owner).is_some());
        room.deliver_career_records(id, instance, &sink);

        spawn(&mut room, 0, 3, input.return_frame);
        let board = sim(&mut room).scoreboard_mut();
        board.record_damage(owner, 99, input.damage[1], false, 11.0);
        board.record_shot_fired(owner, 11.0);
        board.record_hero_stat(owner, 9, 3.0, 11.0);
        let player = board.player(owner).unwrap();
        assert_eq!(player.all_damage, expected.board_damage);
        assert_eq!(u64::from(player.shots_fired), expected.board_shots);
        let sim_world = sim(&mut room);
        sim_world.record_completed_career_matches(0, "test", input.finish_seconds);
        sim_world.record_completed_career_matches(0, "test", input.finish_seconds);
        sim_world.flush_leaving_player_career(owner, "test", input.finish_seconds + 1.0);
        room.deliver_career_records(id, instance, &sink);
        let records: Vec<_> = rx.try_iter().collect();
        assert_eq!(records.len(), expected.reports);
        let [leave, finish] = records.as_slice() else {
            panic!("expected a partial and final record")
        };
        let verify = |wanted: Observation| {
            let actual = observe(finish);
            if actual == wanted {
                Ok(())
            } else {
                Err(actual)
            }
        };
        let mut mutated = expected.finish;
        mutated.0 += 1;
        assert_eq!(verify(mutated), Err(expected.finish));
        assert_eq!(observe(leave), expected.leave);
        assert_eq!(verify(expected.finish), Ok(()));
        assert_eq!(leave.participant, finish.participant);
        assert_eq!(leave.xp.total_xp, 0);
        assert_eq!(finish.xp.match_finish_xp, expected.finish_bonus);
        assert!(finish.won);
        let hero = &finish.per_hero[&1];
        assert_eq!(hero.time_played_secs, expected.finish.2);
        assert_eq!(hero.hero_damage, input.damage[1]);
        assert_eq!(hero.shots_fired, expected.finish.4);
        assert_eq!(hero.critical_hits, 0);
        assert_eq!(hero.custom_stats[&9], 3.0);
    }

    #[test]
    fn failed_retirement_does_not_publish_or_close_the_interval() {
        let input = contract().input;
        let (sink, rx) = reports();
        let mut room = roster(&[input.account]);
        spawn(&mut room, 0, 1, input.admit_frame);
        room.injection = Some((RoomStage::Retire, InjectedFault::Error));
        let result = guard_room(&mut room, RoomStage::Retire, |room| {
            room.retire_member(1, input.leave_seconds)
        });
        assert!(result.is_err());
        room.deliver_career_records(input.match_id, input.instances[0], &sink);
        assert!(rx.try_recv().is_err());
        assert!(!room.players[0].gone);
        assert!(room.members.contains_key(&1));
    }
}
