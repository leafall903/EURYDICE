use super::*;
use crate::game_service::tests::{MATCH, fixture, local, player};
use serde_json::Value;

fn request_room(router: &mut UdpRouter, id: MatchId, count: usize) -> Vec<Handoff> {
    let (reply, result) = mpsc::sync_channel(1);
    let request = Request::Open(Box::new(OpenRequest {
        id,
        map: GameMap::practice_range(),
        players: (0..count).flat_map(|_| player()).collect(),
        world: None,
        reply,
    }));
    router.handle_request(request, Duration::ZERO).unwrap();
    let tickets = result.try_recv().unwrap().unwrap();
    assert!(matches!(
        result.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    tickets
}

fn thread_id(router: &UdpRouter, id: MatchId) -> std::thread::ThreadId {
    let (reply, result) = mpsc::sync_channel(1);
    router.residents[&id]
        .tx
        .send(RoomCommand::QueryThreadId { reply })
        .unwrap();
    result.recv_timeout(Duration::from_secs(2)).unwrap()
}

fn test_router() -> UdpRouter {
    UdpRouter::new(
        Arc::new(fixture()),
        PatrolScript::load().unwrap(),
        Arc::new(StdUdpSocket::bind(local()).unwrap()),
        Instant::now(),
        false,
        false,
    )
}

#[test]
fn unwinding_resident_releases_its_seats_before_exit_and_can_reopen() {
    let case: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/room-thread-reaping-v1.json"
    )))
    .unwrap();
    let mut router = test_router();
    let survivor = [5, 9];
    let conn = request_room(&mut router, MATCH, 1)[0].conn;
    let worker = thread_id(&router, MATCH);
    let other = request_room(&mut router, survivor, 1)[0].conn;
    let other_worker = thread_id(&router, survivor);
    router.residents[&MATCH]
        .tx
        .send(RoomCommand::UnwindWorker)
        .unwrap();
    let event = router
        .exited_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    assert_eq!(event, (MATCH, worker));
    {
        let routes = router.tables.routes.read().unwrap();
        let links = router.tables.links.lock().unwrap();
        assert!(!routes.contains_key(&conn));
        assert!(!links.handoff_pending(conn, Duration::ZERO));
        assert_eq!(routes[&other], survivor);
        assert!(links.handoff_pending(other, Duration::ZERO));
        let faults = router.tables.recent_faults.lock().unwrap();
        assert_eq!(faults.len(), 1);
        assert_eq!(faults[0].id, MATCH);
        assert_eq!(faults[0].stage, RoomStage::Resident);
        assert_eq!(case["expected"]["worker_failure"], faults[0].reason);
    }
    router.tables.exited_tx.send(event).unwrap();
    router.reap_exited_rooms();
    assert!(!router.residents.contains_key(&MATCH));
    router.next_connection = conn;
    assert_eq!(request_room(&mut router, MATCH, 1)[0].conn, conn);
    let replacement = thread_id(&router, MATCH);
    assert_ne!(replacement, worker);
    router.tables.exited_tx.send(event).unwrap();
    router.reap_exited_rooms();
    assert_eq!(thread_id(&router, MATCH), replacement);
    assert_eq!(thread_id(&router, survivor), other_worker);
    router.shutdown();
}

#[test]
fn abandoned_admission_reply_reaps_only_the_unclaimed_roster() {
    let case: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/room-start-rollback-v1.json"
    )))
    .unwrap();
    let mut router = test_router();
    let survivor = [5, 9];
    router.next_connection =
        serde_json::from_value(case["input"]["survivor_connection"].clone()).unwrap();
    let other = request_room(&mut router, survivor, 1)[0].conn;
    let worker = thread_id(&router, survivor);
    let count: usize = serde_json::from_value(case["input"]["roster_size"].clone()).unwrap();
    let connections: Vec<u32> =
        serde_json::from_value(case["expected"]["retry_connections"].clone()).unwrap();
    router.next_connection = connections[0];
    let (reply, result) = mpsc::sync_channel(1);
    drop(result);
    router
        .handle_request(
            Request::Open(Box::new(OpenRequest {
                id: MATCH,
                map: GameMap::practice_range(),
                players: (0..count).flat_map(|_| player()).collect(),
                world: None,
                reply,
            })),
            Duration::ZERO,
        )
        .unwrap();
    assert_eq!(case["expected"]["remaining_rooms"], router.residents.len());
    assert!(!router.residents.contains_key(&MATCH));
    {
        let routes = router.tables.routes.read().unwrap();
        let links = router.tables.links.lock().unwrap();
        assert_eq!(case["expected"]["remaining_routes"], routes.len());
        assert_eq!(routes[&other], survivor);
        assert!(links.handoff_pending(other, Duration::ZERO));
        assert_eq!(
            case["expected"]["abandoned_seats"],
            connections
                .iter()
                .filter(|&&id| links.handoff_pending(id, Duration::ZERO))
                .count()
        );
    }
    router.next_connection = connections[0];
    let reopened = request_room(&mut router, MATCH, count);
    assert_eq!(
        reopened.iter().map(|t| t.conn).collect::<Vec<_>>(),
        connections
    );
    assert_ne!(thread_id(&router, MATCH), worker);
    assert_eq!(thread_id(&router, survivor), worker);
    router.shutdown();
}

#[test]
fn failed_resident_start_releases_only_new_seats_and_retry_reuses_the_cursor() {
    let case: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/room-start-rollback-v1.json"
    )))
    .unwrap();
    assert_eq!(case["target_build"], 104319);
    assert_eq!(case["schema_version"], 1);
    assert_eq!(case["case_id"], "room-start-rollback.synthetic-policy.v1");
    let input = &case["input"];
    let expected = &case["expected"];
    let retry: Vec<u32> = serde_json::from_value(expected["retry_connections"].clone()).unwrap();
    let start: u32 = serde_json::from_value(input["start_connection"].clone()).unwrap();
    assert_eq!(start, MAX_CONNECTION_ID);
    let count: usize = serde_json::from_value(input["roster_size"].clone()).unwrap();
    let roster = || (0..count).flat_map(|_| player()).collect();
    let now = Duration::ZERO;
    let mut router = test_router();
    router.next_connection = serde_json::from_value(input["survivor_connection"].clone()).unwrap();
    let survivor = [5, 9];
    let existing = request_room(&mut router, survivor, 1)[0].conn;
    let resident = thread_id(&router, survivor);
    router.next_connection = start;

    let failure = input["spawn_error"].as_str().unwrap();
    let error = router
        .open_match(
            MATCH,
            GameMap::practice_range(),
            roster(),
            None,
            now,
            |id, room, tables| {
                assert_eq!(id, MATCH);
                assert_eq!(room.members.keys().copied().collect::<Vec<_>>(), retry);
                let routes = tables.routes.read().unwrap();
                let links = tables.links.lock().unwrap();
                for connection in &retry {
                    assert_eq!(routes[connection], MATCH);
                    assert!(links.handoff_pending(*connection, now));
                }
                Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    failure.to_owned(),
                ))
            },
        )
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(error.to_string(), failure);
    assert_eq!(router.next_connection, start);
    assert_eq!(expected["remaining_rooms"], router.residents.len());
    assert!(!router.residents.contains_key(&MATCH));
    {
        let routes = router.tables.routes.read().unwrap();
        let links = router.tables.links.lock().unwrap();
        assert_eq!(expected["remaining_routes"], routes.len());
        assert_eq!(routes[&existing], survivor);
        assert!(links.handoff_pending(existing, now));
        for connection in &retry {
            assert!(!routes.contains_key(connection));
            assert!(!links.handoff_pending(*connection, now));
        }
    }

    let collision = Handoff::new(
        serde_json::from_value(input["collision"].clone()).unwrap(),
        [9, 9],
    )
    .unwrap();
    assert!(router.tables.links.lock().unwrap().reserve_handoff(
        &collision,
        u64::from(collision.conn),
        now
    ));
    let error = router
        .open_match(
            MATCH,
            GameMap::practice_range(),
            roster(),
            None,
            now,
            |_, _, _| panic!("reservation conflict reached the factory"),
        )
        .err()
        .unwrap();
    assert!(error.get_ref().unwrap().is::<WorkerError>());
    assert_eq!(router.next_connection, start);
    assert_eq!(expected["remaining_rooms"], router.residents.len());
    assert_eq!(
        expected["remaining_routes"],
        router.tables.routes.read().unwrap().len()
    );
    {
        let mut links = router.tables.links.lock().unwrap();
        assert!(!links.handoff_pending(start, now));
        assert!(links.handoff_pending(collision.conn, now));
        assert!(links.revoke(collision.conn));
    }

    let tickets = request_room(&mut router, MATCH, count);
    assert_eq!(tickets.iter().map(|t| t.conn).collect::<Vec<_>>(), retry);
    assert_eq!(router.next_connection, collision.conn + 1);
    assert_eq!(expected["published_rooms"], router.residents.len());
    assert_eq!(
        expected["published_routes"],
        router.tables.routes.read().unwrap().len()
    );
    for ticket in tickets {
        assert_eq!(ticket.match_id, MATCH);
        assert_eq!(router.tables.routes.read().unwrap()[&ticket.conn], MATCH);
        assert!(
            router
                .tables
                .links
                .lock()
                .unwrap()
                .handoff_pending(ticket.conn, now)
        );
    }
    assert_eq!(thread_id(&router, survivor), resident);
    assert_ne!(thread_id(&router, MATCH), resident);
    router.shutdown();
    assert!(router.tables.routes.read().unwrap().is_empty());
}
