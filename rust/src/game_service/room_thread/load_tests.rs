//! A single loopback router, real admission and delivery, synthetic scenes.
//! Synchronize the stall explicitly so the neighbor must progress before release.

use super::*;
use crate::{
    bits::BitReader,
    game_clock::{FIRST_TICK, TICK_PERIOD},
    game_content::GameMap,
    game_heroes::HeroCatalog,
    game_link::{MAX_DATAGRAM, SYN},
    game_service::{
        State, WorldStart,
        router::UdpRouter,
        tests::{Client, command_batch, fixture, local, player},
    },
    match_scene::PlayerCard,
    patrol_script::PatrolScript,
    scene_assets::PreparedScene,
};
use serde_json::Value;

fn contract() -> Value {
    let case: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/room-backlog-evidence-v1.json"
    )))
    .unwrap();
    assert_eq!(case["case_id"], "room-backlog.synthetic-policy.v1");
    assert_eq!(case["schema_version"], 1);
    assert_eq!(case["target_build"], 104319);
    assert_eq!(case["input"]["peer_budget"], INPUT_PER_PEER);
    case
}

struct LiveRoom {
    actor: ResidentRoom,
    tx: mpsc::Sender<RoomCommand>,
    rx: mpsc::Receiver<RoomCommand>,
    client: Client,
    teammate: Option<Client>,
}

fn route(router: &UdpRouter, socket: &StdUdpSocket, now: Duration) {
    let mut buffer = [0; MAX_DATAGRAM];
    let (length, source) = socket.recv_from(&mut buffer).unwrap();
    router
        .receive_datagram(&buffer[..length], source, now)
        .unwrap();
}

fn pair(case: &Value, timing: bool, teammate: bool) -> (UdpRouter, [LiveRoom; 2]) {
    let socket = Arc::new(StdUdpSocket::bind(local()).unwrap());
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let schemas = Arc::new(fixture());
    let mut router = UdpRouter::new(
        Arc::clone(&schemas),
        PatrolScript::load().unwrap(),
        Arc::clone(&socket),
        Instant::now(),
        timing,
        false,
    );
    let mut state = State::new(schemas, PatrolScript::load().unwrap());
    let rooms: [MatchId; 2] = serde_json::from_value(case["input"]["rooms"].clone()).unwrap();
    assert_ne!(rooms[0], rooms[1]);
    let peers = rooms.map(|id| {
        let scene = PreparedScene::fixture_for_owner_admission(HeroCatalog::default());
        let mut start = WorldStart::new(scene, PlayerCard::default());
        let mut roster = player();
        if teammate && id == rooms[0] {
            roster.extend(player());
            roster[1].name = "Second seat".into();
            start.cards.push(PlayerCard::default());
            start.slots.push(Some(1));
        }
        let tickets = state
            .open_match(
                id,
                GameMap::practice_range(),
                roster,
                Some(start),
                Duration::ZERO,
            )
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let tables = router.attach_test_room(
            id,
            ResidentRoomHandle {
                tx: tx.clone(),
                handle: None,
            },
        );
        LiveRoom {
            actor: ResidentRoom::new(id, state.rooms.remove(&id).unwrap(), tables),
            tx,
            rx,
            client: Client::new(socket.local_addr().unwrap(), &tickets[0]),
            teammate: tickets
                .get(1)
                .map(|ticket| Client::new(socket.local_addr().unwrap(), ticket)),
        }
    });
    *peers[0].actor.tables.links.lock().unwrap() = state.links;
    *peers[0].actor.tables.routes.write().unwrap() = state.routes;
    let peers = peers.map(|mut peer| {
        for client in std::iter::once(&mut peer.client).chain(peer.teammate.as_mut()) {
            for flag in [SYN, ACK] {
                client.send(flag, Vec::new());
                route(&router, &socket, Duration::ZERO);
                peer.actor.handle_command(peer.rx.try_recv().unwrap());
                if flag == SYN {
                    let reply = client.receive();
                    assert_eq!(reply.flags, SYN | ACK);
                    assert!(client.window.accept(reply.seq));
                }
            }
            // Admit the synthetic world without waiting for a retail map load.
            peer.actor
                .room
                .with_peer(client.connection, |room, member, slot| {
                    member.world.start(
                        &room.world.as_ref().unwrap().scene,
                        &room.appearance(slot).unwrap(),
                        FIRST_TICK,
                    )?;
                    Ok(())
                })
                .unwrap();
        }
        peer
    });
    (router, peers)
}

fn receive_frames(client: &mut Client, count: u64) {
    let mut previous = FIRST_TICK;
    for _ in 0..count {
        let packet = client.receive();
        assert_eq!(packet.kind, KIND_FRAME);
        assert!(client.window.accept(packet.seq));
        let tick = BitReader::new(&packet.payload).var_a().unwrap();
        assert!(tick > previous);
        previous = tick;
    }
}

#[test]
fn blocked_simulation_drains_queued_burst_while_sibling_sends_and_exits() {
    let case = contract();
    let input = &case["input"];
    let expected = &case["expected"];
    let burst = serde_json::from_value(input["commands"].clone()).unwrap();
    let frames = input["neighbor_frames"].as_u64().unwrap();
    assert!(frames >= 4);
    let (router, [mut slow, mut fast]) = pair(&case, true, false);
    let tables = slow.actor.tables.clone();
    let (blocked, entered) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    slow.actor.simulation_gate = Some(Box::new(move || {
        blocked.send(()).unwrap();
        gate.recv_timeout(Duration::from_secs(5)).unwrap();
    }));
    let stalled = thread::spawn(move || {
        slow.actor.run(slow.rx);
        slow.actor.timing.unwrap()
    });
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    slow.client
        .send(ACK, command_batch(FIRST_TICK + 1, burst, 0, 0, false));
    route(&router, &tables.tx_socket, tables.start.elapsed());
    let neighbor = thread::spawn(move || {
        fast.actor.run(fast.rx);
        fast.actor.timing.unwrap()
    });
    receive_frames(&mut fast.client, frames);
    fast.tx.send(RoomCommand::Shutdown).unwrap();
    let idle = neighbor.join().unwrap();
    assert_eq!(expected["neighbor_input_steps"], idle.input_steps);
    assert_eq!(idle.input_us.samples, 0);
    assert_eq!(idle.queue_wait_us.samples, 2);
    assert!(idle.peer_frame_us.samples >= frames);
    assert!(idle.simulation_us.samples >= frames);
    assert!(
        !tables
            .routes
            .read()
            .unwrap()
            .contains_key(&fast.client.connection)
    );
    assert!(
        tables
            .routes
            .read()
            .unwrap()
            .contains_key(&slow.client.connection)
    );
    release.send(()).unwrap();
    receive_frames(&mut slow.client, frames);
    slow.tx.send(RoomCommand::Shutdown).unwrap();
    let busy = stalled.join().unwrap();
    assert_eq!(busy.queue_wait_us.samples, 3);
    assert_eq!(busy.receive_us.samples, 3);
    assert_eq!(busy.input_steps, u64::from(burst));
    assert_eq!(expected["turns"], busy.input_us.samples);
    assert_eq!(expected["backlogged_turns"], busy.turns_with_backlog);
    assert_eq!(expected["recoveries"], busy.recovery_us.samples);
    assert_eq!(expected["peak_pending_items"], busy.peak_pending_items);
    assert!(busy.missed_ticks > 0);
    assert!(busy.peer_frame_us.samples >= frames);
    assert!(tables.routes.read().unwrap().is_empty());
    assert_eq!(
        expected["faults"],
        tables.recent_faults.lock().unwrap().len()
    );
    let observed = serde_json::to_value(&busy).unwrap();
    assert!(
        observed["simulation_us"]["max_us"].as_u64().unwrap() >= TICK_PERIOD.as_micros() as u64
    );
    assert!(
        observed["queue_wait_us"]["max_us"].as_u64().unwrap() >= TICK_PERIOD.as_micros() as u64
    );
}

#[test]
fn recovery_ends_at_the_first_empty_queue_when_pending_work_disappears() {
    let case = contract();
    let expected = &case["expected"];
    let burst = serde_json::from_value(case["input"]["commands"].clone()).unwrap();
    for (teammate_pending, clear_world) in [(false, false), (true, false), (false, true)] {
        let (router, [mut live, _other]) = pair(&case, true, true);
        let teammate = live.teammate.as_mut().unwrap();
        let actor = &mut live.actor;
        let dispatch = |client: &mut Client, actor: &mut ResidentRoom, count| {
            client.send(ACK, command_batch(FIRST_TICK + 1, count, 0, 0, false));
            route(
                &router,
                &actor.tables.tx_socket,
                actor.tables.start.elapsed(),
            );
            actor.handle_command(live.rx.try_recv().unwrap());
        };
        dispatch(&mut live.client, actor, burst);
        if teammate_pending {
            dispatch(teammate, actor, burst);
        }
        assert!(actor.advance_input(Duration::ZERO));
        assert_eq!(actor.timing.as_ref().unwrap().recovery_us.samples, 0);

        let connection = live.client.connection;
        let immediate = if clear_world {
            actor
                .room
                .with_peer(connection, |_, peer, _| {
                    peer.clear_world();
                    Ok(())
                })
                .unwrap();
            assert!(!actor.advance_input(actor.tables.start.elapsed()));
            "recoveries_after_world_clear_and_empty_turn"
        } else {
            actor.retire_member(connection);
            assert!(actor.alive && actor.room.members.contains_key(&teammate.connection));
            if teammate_pending {
                "recoveries_while_teammate_pending"
            } else {
                "recoveries_after_last_pending_member_leaves"
            }
        };
        let timing = actor.timing.as_ref().unwrap();
        assert_eq!(expected[immediate], timing.recovery_us.samples);
        assert_eq!(timing.input_us.samples, 1);
        assert_eq!(timing.turns_with_backlog, 1);

        // A later input on the remaining peer must not extend an episode
        // already closed during retirement, even without an intervening turn.
        let before = timing.recovery_us.counts;
        let later = actor.tables.start.elapsed() + Duration::from_secs(10);
        if !teammate_pending {
            dispatch(teammate, actor, 1);
        }
        assert!(!actor.advance_input(later));
        assert!(!actor.advance_input(later + TICK_PERIOD));
        let timing = actor.timing.as_ref().unwrap();
        assert_eq!(expected["recoveries"], timing.recovery_us.samples);
        assert_eq!(timing.input_us.samples, 2);
        if !teammate_pending {
            assert_eq!(timing.recovery_us.counts, before);
        }
    }
}

#[test]
fn opt_in_samples_preserve_frame_bytes_and_stall_policy() {
    let case = contract();
    let repeat = case["input"]["repeat"].as_u64().unwrap();
    let stalls: Vec<u64> = serde_json::from_value(case["input"]["stalls_ms"].clone()).unwrap();
    let mut reference = Vec::new();
    for enabled in [false, true] {
        let (_router, [mut live, _other]) = pair(&case, enabled, false);
        let mut due = Duration::ZERO;
        let mut frames = Vec::new();
        let mut elapsed = Duration::ZERO;
        for _ in 0..repeat {
            for &late in &stalls {
                let lateness = Duration::from_millis(late);
                let now = due + lateness;
                let (next, missed) = next_tick_after(due, now).unwrap();
                due = next;
                let start = Instant::now();
                live.actor.scheduled_tick(now, lateness, missed);
                elapsed += start.elapsed();
                assert!(live.actor.alive);
                frames.push(live.client.receive().payload);
            }
        }
        println!(
            "room_timing enabled={enabled} samples={} elapsed_us={}",
            frames.len(),
            elapsed.as_micros()
        );
        let (reply, result) = mpsc::sync_channel(1);
        live.actor.handle_command(RoomCommand::DebugSnapshot {
            control_enabled: false,
            reply,
        });
        let (snapshot, _, _) = result.try_recv().unwrap().unwrap();
        if enabled {
            assert_eq!(frames, reference);
            let timing = snapshot.timing.unwrap();
            assert_eq!(
                timing.missed_ticks,
                repeat * case["expected"]["missed_ticks"].as_u64().unwrap()
            );
            assert_eq!(timing.peer_frame_us.samples, frames.len() as u64);
            assert_eq!(timing.simulation_us.samples, frames.len() as u64);
            assert_eq!(timing.schedule_lateness_us.samples, frames.len() as u64);
            assert_eq!(timing.input_us.samples, 0);
            assert_eq!(
                live.actor.last_pressure_report,
                Some(TICK_PERIOD + Duration::from_millis(stalls[1]))
            );
        } else {
            assert!(snapshot.timing.is_none());
            assert!(live.actor.last_pressure_report.is_none());
            reference = frames;
        }
    }
}
