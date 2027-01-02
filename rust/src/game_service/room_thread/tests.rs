//! Interleave real router and resident operations without racing a wall clock.

use super::*;
use crate::{
    game_connection::{LEAVE_GRACE, SILENCE_TIME},
    game_content::GameMap,
    game_link::{FIN, KIND_CONTROL, MAX_DATAGRAM, SYN},
    game_service::{
        SeatLifecycleKind, State,
        router::UdpRouter,
        tests::{Client, MATCH, fixture, local, messages, player},
    },
    match_handoff::Handoff,
    patrol_script::PatrolScript,
};
use serde_json::Value;

#[cfg(feature = "inspector")]
mod workshop;

fn contract() -> Value {
    let case: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/room-link-retirement-v1.json"
    )))
    .unwrap();
    assert_eq!(case["target_build"], 104319);
    assert_eq!(case["schema_version"], 1);
    assert_eq!(case["case_id"], "room-link-retirement.synthetic-policy.v1");
    case
}

fn router(socket: Arc<StdUdpSocket>) -> UdpRouter {
    UdpRouter::new(
        Arc::new(fixture()),
        PatrolScript::load().unwrap(),
        socket,
        Instant::now(),
        false,
        false,
    )
}

struct Session {
    actor: ResidentRoom,
    router: UdpRouter,
    commands: mpsc::Receiver<RoomCommand>,
    clients: Vec<Client>,
}

impl Session {
    fn new(count: usize) -> Self {
        let socket = Arc::new(StdUdpSocket::bind(local()).unwrap());
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut router = router(Arc::clone(&socket));
        let (tx, commands) = mpsc::channel();
        let tables = router.attach_test_room(MATCH, ResidentRoomHandle { tx, handle: None });
        // Use the fixture roster builder only for setup. All networking, commands,
        // frame selection and retirement below use the production router and actor.
        let mut state = State::new(Arc::clone(&tables.schemas), PatrolScript::load().unwrap());
        let tickets = state
            .open_match(
                MATCH,
                GameMap::practice_range(),
                (0..count).flat_map(|_| player()).collect(),
                None,
                Duration::ZERO,
            )
            .unwrap();
        *tables.routes.write().unwrap() = state.routes;
        *tables.links.lock().unwrap() = state.links;
        let room = state.rooms.remove(&MATCH).unwrap();
        let clients = tickets
            .iter()
            .map(|ticket| Client::new(socket.local_addr().unwrap(), ticket))
            .collect();
        let mut session = Self {
            actor: ResidentRoom::new(MATCH, room, tables),
            router,
            commands,
            clients,
        };
        for index in 0..count {
            session.route(index, SYN, Duration::ZERO);
            session.consume();
            let reply = session.clients[index].receive();
            assert_eq!((reply.kind, reply.flags), (KIND_CONTROL, SYN | ACK));
            assert!(session.clients[index].window.accept(reply.seq));
            session.route(index, ACK, Duration::ZERO);
            session.consume();
        }
        assert_eq!(session.actor.order.len(), count);
        session
    }

    fn route(&mut self, index: usize, flags: u8, now: Duration) {
        self.clients[index].send(flags, Vec::new());
        let mut bytes = [0; MAX_DATAGRAM];
        let (count, source) = self.actor.tables.tx_socket.recv_from(&mut bytes).unwrap();
        self.router
            .receive_datagram(&bytes[..count], source, now)
            .unwrap();
    }

    fn consume(&mut self) {
        self.actor.handle_command(self.commands.try_recv().unwrap());
    }
}

#[test]
fn terminal_link_before_queued_retirement_keeps_the_other_peer_live() {
    let case = contract();
    let input = &case["input"];
    let expected = &case["expected"];
    assert_eq!(input["leave_grace_ms"], LEAVE_GRACE.as_millis() as u64);
    assert_eq!(input["silence_ms"], SILENCE_TIME.as_millis() as u64);
    let events = input["terminal_events"].as_array().unwrap();
    assert_eq!(
        input["terminal_events"],
        serde_json::json!(["fin", "leave_grace", "silence"])
    );
    for event in events {
        let mut session = Session::new(input["peers"].as_u64().unwrap() as usize);
        let leaving = session.clients[0].connection;
        let survivor = session.clients[1].connection;
        let tables = session.actor.tables.clone();
        let (tx, rx) = mpsc::channel();
        *tables.seat_lifecycle_sink.lock().unwrap() = Some(Arc::new(move |event| {
            tx.send((event.connection, event.kind)).unwrap();
        }));
        let now = match event.as_str().unwrap() {
            "fin" => {
                session
                    .actor
                    .send_home(leaving, Duration::ZERO, "lobby released seat");
                let now = Duration::from_millis(80);
                session.route(0, FIN | ACK, now);
                let reply = session.clients[0].receive();
                assert_eq!((reply.kind, reply.flags), (KIND_CONTROL, FIN | ACK));
                now
            }
            "leave_grace" => {
                session
                    .actor
                    .send_home(leaving, Duration::ZERO, "lobby released seat");
                session
                    .router
                    .sweep_expired(LEAVE_GRACE - Duration::from_millis(1))
                    .unwrap();
                assert!(session.commands.try_recv().is_err());
                LEAVE_GRACE
            }
            "silence" => {
                session.route(1, ACK, SILENCE_TIME);
                session.consume();
                session.router.sweep_expired(SILENCE_TIME).unwrap();
                assert!(session.commands.try_recv().is_err());
                SILENCE_TIME + Duration::from_millis(1)
            }
            other => panic!("unexpected event {other}"),
        };
        session.router.sweep_expired(now).unwrap();
        session.route(0, ACK, now);
        let ticket = Handoff::new(leaving, MATCH).unwrap();
        {
            let mut links = tables.links.lock().unwrap();
            assert!(links.retirement_pending(leaving));
            assert!(links.sender(leaving).is_none());
            assert!(!links.reserve_handoff(&ticket, u64::from(leaving), now));
        }
        // Force a send before the resident has drained the terminal command.
        session.actor.tick(now, 1);
        assert!(session.actor.alive);
        assert!(session.actor.order.contains_key(&leaving));
        assert!(rx.try_recv().is_err());
        let packet = session.clients[1].receive();
        assert_eq!(
            expected["survivor_first_message"],
            messages(&tables.schemas, &packet)[0].message.id
        );
        session.consume();
        assert!(session.commands.try_recv().is_err());
        let lifecycle: Vec<_> = rx.try_iter().collect();
        assert_eq!(expected["disconnects"], lifecycle.len());
        assert_eq!(lifecycle, [(leaving, SeatLifecycleKind::Disconnected)]);
        assert_eq!(expected["survivor_count"], session.actor.order.len());
        assert!(session.actor.order.contains_key(&survivor));
        assert!(session.actor.alive);
        assert!(!tables.routes.read().unwrap().contains_key(&leaving));
        assert_eq!(
            expected["faults"],
            tables.recent_faults.lock().unwrap().len()
        );
        let mut links = tables.links.lock().unwrap();
        assert!(!links.retirement_pending(leaving));
        assert!(links.sender(survivor).is_some());
        assert!(links.reserve_handoff(&ticket, u64::from(leaving), now));
    }
}

#[test]
fn stale_member_cleanup_cannot_revoke_a_reassigned_connection() {
    let case = contract();
    let input = &case["input"];
    let expected = &case["expected"];
    let replacement: MatchId = serde_json::from_value(input["replacement_room"].clone()).unwrap();
    assert_ne!(replacement, MATCH);
    assert_eq!(
        input["stale_cleanup"],
        serde_json::json!(["duplicate_expiry", "room_fault"])
    );
    let now = Duration::from_millis(32);
    for action in input["stale_cleanup"].as_array().unwrap() {
        let mut session = Session::new(input["peers"].as_u64().unwrap() as usize);
        let tables = session.actor.tables.clone();
        let first = session.clients[0].connection;
        let reused = session.clients[1].connection;
        // Inject a stale room member while both shared tables already belong
        // to the next handoff. Old packets cannot authenticate on that seat.
        let ticket = Handoff::new(reused, replacement).unwrap();
        {
            let mut routes = tables.routes.write().unwrap();
            let mut links = tables.links.lock().unwrap();
            assert!(links.revoke(reused));
            assert!(links.reserve_handoff(&ticket, u64::from(reused), now));
            assert_eq!(routes.insert(reused, replacement), Some(MATCH));
        }
        session.route(1, SYN | FIN | ACK, now);
        assert!(session.commands.try_recv().is_err());
        match action.as_str().unwrap() {
            "duplicate_expiry" => {
                let (tx, rx) = mpsc::channel();
                *tables.seat_lifecycle_sink.lock().unwrap() = Some(Arc::new(move |event| {
                    tx.send((event.connection, event.kind)).unwrap();
                }));
                for _ in 0..2 {
                    session.actor.handle_command(RoomCommand::Expire {
                        connection: reused,
                        reason: Timeout::Silence,
                    });
                }
                assert_eq!(
                    rx.try_iter().collect::<Vec<_>>(),
                    [(reused, SeatLifecycleKind::Disconnected)]
                );
                assert!(session.actor.alive);
                assert!(tables.links.lock().unwrap().sender(first).is_some());
                assert!(tables.recent_faults.lock().unwrap().is_empty());
            }
            "room_fault" => {
                assert!(tables.links.lock().unwrap().revoke(first));
                session.actor.tick(now, 1);
                assert!(!session.actor.alive);
                assert!(!tables.routes.read().unwrap().contains_key(&first));
                let faults = tables.recent_faults.lock().unwrap();
                assert_eq!(faults.len(), 1);
                assert_eq!(faults[0].connection, Some(first));
                assert_eq!(expected["missing_link_fault"], faults[0].reason);
            }
            other => panic!("unexpected cleanup {other}"),
        }
        assert_eq!(tables.routes.read().unwrap()[&reused], replacement);
        assert_eq!(
            expected["replacement_pending"],
            tables.links.lock().unwrap().handoff_pending(reused, now)
        );
    }
}

#[test]
fn unannounced_link_loss_still_retires_the_faulty_room() {
    let case = contract();
    let mut session = Session::new(case["input"]["peers"].as_u64().unwrap() as usize);
    let missing = session.clients[0].connection;
    let tables = session.actor.tables.clone();
    assert!(tables.links.lock().unwrap().revoke(missing));
    session.actor.tick(Duration::from_millis(32), 1);
    assert!(!session.actor.alive);
    assert!(tables.routes.read().unwrap().is_empty());
    assert!(session.actor.order.is_empty());
    let faults = tables.recent_faults.lock().unwrap();
    assert_eq!(faults.len(), 1);
    assert_eq!(faults[0].stage, RoomStage::Send);
    assert_eq!(faults[0].connection, Some(missing));
    assert_eq!(case["expected"]["missing_link_fault"], faults[0].reason);
}

#[test]
fn leaving_peer_link_removed_without_pending_flag_retires_only_that_peer() {
    let case = contract();
    let mut session = Session::new(case["input"]["peers"].as_u64().unwrap() as usize);
    let leaving = session.clients[0].connection;
    let survivor = session.clients[1].connection;
    let tables = session.actor.tables.clone();
    let (tx, rx) = mpsc::channel();
    *tables.seat_lifecycle_sink.lock().unwrap() = Some(Arc::new(move |event| {
        tx.send((event.connection, event.kind)).unwrap();
    }));

    session
        .actor
        .send_home(leaving, Duration::ZERO, "lobby released seat");
    assert!(session.actor.leaving.contains(&leaving));
    {
        let mut links = tables.links.lock().unwrap();
        assert!(links.revoke(leaving));
        assert!(!links.retirement_pending(leaving));
        assert!(links.sender(leaving).is_none());
    }

    session.actor.tick(Duration::from_millis(80), 1);
    assert!(session.actor.alive);
    assert!(!session.actor.order.contains_key(&leaving));
    assert!(!session.actor.leaving.contains(&leaving));
    assert!(session.actor.order.contains_key(&survivor));
    assert!(!tables.routes.read().unwrap().contains_key(&leaving));
    assert!(tables.routes.read().unwrap().contains_key(&survivor));
    assert!(tables.recent_faults.lock().unwrap().is_empty());
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        [(leaving, SeatLifecycleKind::Disconnected)]
    );
    let packet = session.clients[1].receive();
    assert_eq!(
        case["expected"]["survivor_first_message"],
        messages(&tables.schemas, &packet)[0].message.id
    );
    assert!(tables.links.lock().unwrap().sender(survivor).is_some());
}

#[test]
fn state_runtime_skips_retiring_peer_and_faults_on_missing_active_link() {
    use crate::game_service::{UdpSocket, tests::receive_request};

    let socket = UdpSocket::bind(local()).unwrap();
    let server_addr = socket.local_addr().unwrap();
    let mut state = State::new(Arc::new(fixture()), PatrolScript::load().unwrap());
    let tickets = state
        .open_match(
            MATCH,
            GameMap::practice_range(),
            (0..2).flat_map(|_| player()).collect(),
            None,
            Duration::ZERO,
        )
        .unwrap();
    let mut clients: Vec<_> = tickets
        .iter()
        .map(|ticket| Client::new(server_addr, ticket))
        .collect();
    for client in &mut clients {
        client.send(SYN, Vec::new());
        receive_request(&mut state, &socket, Duration::ZERO);
        let reply = client.receive();
        assert!(client.window.accept(reply.seq));
        client.send(ACK, Vec::new());
        receive_request(&mut state, &socket, Duration::ZERO);
    }
    let retiring = clients[0].connection;
    let active = clients[1].connection;

    state
        .send_home(retiring, Duration::ZERO, "lobby released seat")
        .unwrap();
    let expired = state.links.expire_for_rooms(LEAVE_GRACE);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].connection, retiring);
    assert!(state.links.retirement_pending(retiring));
    assert!(state.links.sender(retiring).is_none());

    state.tick(&socket, LEAVE_GRACE, 1).unwrap();
    assert!(state.rooms.contains_key(&MATCH));
    assert!(state.order.contains_key(&active));
    let _packet = clients[1].receive();

    assert!(state.links.revoke(active));
    assert!(!state.links.retirement_pending(active));
    let error = state
        .tick(&socket, LEAVE_GRACE + Duration::from_millis(16), 2)
        .unwrap_err();
    assert!(matches!(
        error,
        super::super::WorkerError::Routing("scheduled peer has no active link")
    ));
}

#[test]
fn reported_exit_joins_without_shutdown_and_active_handles_stop_once() {
    let case: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/room-thread-reaping-v1.json"
    )))
    .unwrap();
    assert_eq!(case["schema_version"], 1);
    assert_eq!(case["target_build"], 104319);
    assert_eq!(case["case_id"], "room-thread-reaping.synthetic-policy.v1");
    let repeat = case["input"]["repeat"].as_u64().unwrap();
    assert!(repeat >= 2);
    for action in [
        "reported_exit",
        "reported_exit_panicked",
        "reported_exit_during_shutdown",
        "stale_exit_after_reuse",
        "explicit_shutdown",
        "implicit_drop",
    ] {
        let active_worker = matches!(
            action,
            "stale_exit_after_reuse" | "explicit_shutdown" | "implicit_drop"
        );
        let (tx, rx) = mpsc::channel();
        let (recorded_tx, recorded_rx) = mpsc::channel();
        let (finished, completion) = mpsc::channel();
        let (worker_rx, keep_rx) = if active_worker {
            (Some(rx), None)
        } else {
            (None, Some(rx))
        };
        let worker = thread::spawn(move || {
            finished.send(thread::current().id()).unwrap();
            if let Some(rx) = worker_rx {
                while let Ok(cmd) = rx.recv() {
                    let stop = matches!(cmd, RoomCommand::Shutdown);
                    recorded_tx.send(cmd).unwrap();
                    if stop {
                        break;
                    }
                }
            }
            if action == "reported_exit_panicked" {
                // Exercise JoinHandle::join's error path without invoking the process panic hook.
                std::panic::resume_unwind(Box::new("synthetic teardown panic"));
            }
        });
        let expected_worker = worker.thread().id();
        let mut handle = ResidentRoomHandle {
            tx,
            handle: Some(worker),
        };
        match action {
            "reported_exit" | "reported_exit_during_shutdown" | "reported_exit_panicked" => {
                let mut router = router(Arc::new(StdUdpSocket::bind(local()).unwrap()));
                let tables = router.attach_test_room(MATCH, handle);
                for _ in 0..repeat {
                    tables.exited_tx.send((MATCH, expected_worker)).unwrap();
                    if action == "reported_exit_during_shutdown" {
                        router.shutdown();
                    } else {
                        router.reap_exited_rooms();
                    }
                }
                assert!(matches!(
                    keep_rx.as_ref().unwrap().try_recv(),
                    Err(mpsc::TryRecvError::Disconnected)
                ));
            }
            "stale_exit_after_reuse" => {
                let mut router = router(Arc::new(StdUdpSocket::bind(local()).unwrap()));
                let tables = router.attach_test_room(MATCH, handle);
                let previous_worker = thread::current().id();
                assert_ne!(previous_worker, expected_worker);
                for _ in 0..repeat {
                    tables.exited_tx.send((MATCH, previous_worker)).unwrap();
                    router.reap_exited_rooms();
                    assert!(matches!(
                        recorded_rx.try_recv(),
                        Err(mpsc::TryRecvError::Empty)
                    ));
                }
                router.shutdown();
            }
            "explicit_shutdown" => {
                for _ in 0..repeat {
                    handle.shutdown_and_join();
                }
                assert!(handle.handle.is_none());
                drop(handle);
            }
            "implicit_drop" => drop(handle),
            _ => unreachable!(),
        }
        assert_eq!(completion.try_recv(), Ok(expected_worker), "{action}");
        let commands = if let Some(rx) = keep_rx {
            rx.try_iter().collect::<Vec<_>>()
        } else {
            recorded_rx.try_iter().collect::<Vec<_>>()
        };
        assert!(
            commands
                .iter()
                .all(|cmd| matches!(cmd, RoomCommand::Shutdown))
        );
        assert_eq!(case["expected"][action], commands.len(), "{action}");
    }
}

#[test]
fn self_exited_room_teardown_skips_shutdown_and_observes_panic() {
    let wait_finished = |handle: &ResidentRoomHandle| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !handle.handle.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline, "worker did not exit in time");
            thread::yield_now();
        }
    };

    // Clean self-exit: receiver is dropped before shutdown_and_join runs.
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        drop(rx);
    });
    let mut clean_handle = ResidentRoomHandle {
        tx,
        handle: Some(worker),
    };
    wait_finished(&clean_handle);
    assert!(clean_handle.join_exited_check());
    assert!(clean_handle.handle.is_none());
    clean_handle.shutdown_and_join();

    // Clean self-exit via shutdown_and_join directly (skips sending Shutdown).
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        drop(rx);
    });
    let mut clean_shutdown = ResidentRoomHandle {
        tx,
        handle: Some(worker),
    };
    wait_finished(&clean_shutdown);
    clean_shutdown.shutdown_and_join();
    assert!(clean_shutdown.handle.is_none());

    // Panicking self-exit: join_exited_check still observes the unwind.
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        drop(rx);
        std::panic::resume_unwind(Box::new("synthetic self-exit panic"));
    });
    let mut panicked_handle = ResidentRoomHandle {
        tx,
        handle: Some(worker),
    };
    wait_finished(&panicked_handle);
    assert!(!panicked_handle.join_exited_check());
    assert!(panicked_handle.handle.is_none());
    panicked_handle.shutdown_and_join();
}
