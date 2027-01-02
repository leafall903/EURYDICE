use super::*;
use crate::game_messages::ReliableMessage;
use serde_json::Value as Json;

fn voice_frame(peer: &mut Peer, sequence: &mut u32, schemas: &Schemas) -> Vec<ReliableMessage> {
    *sequence += 1;
    let mut voices = Vec::new();
    peer.world
        .send_frame(
            FIRST_TICK + 2,
            Vec::new(),
            false,
            None,
            &mut peer.egress,
            |payload| {
                let mut reader = BitReader::new(&payload);
                reader.var_a().unwrap();
                let channel = read_channel(&mut reader, schemas).unwrap();
                voices.extend(
                    channel
                        .reliable
                        .into_iter()
                        .filter(|entry| entry.message.id == 27500),
                );
                Ok::<_, io::Error>(*sequence)
            },
        )
        .unwrap();
    voices
}

fn assert_cue(voices: &[ReliableMessage], expected: &Json, cue: &Json) {
    let [voice] = voices else {
        panic!("expected one mode announcement, got {voices:?}");
    };
    let fields = &voice.message.fields;
    for (field, wire) in [
        (0x78, u64::from(GAME_MODE_ENTITY)),
        (0x7c, expected["unpossessed_listener"].as_u64().unwrap()),
    ] {
        assert_eq!(
            fields[&field],
            Value::Struct(Fields::from([(0, Value::Unsigned(wire))]))
        );
    }
    for (field, value) in [(0x88, &cue[0]), (0x90, &cue[1])] {
        assert_eq!(
            fields[&field],
            Value::Unsigned(orpheus_core::parse_guid(value.as_str().unwrap()).unwrap())
        );
    }
}

fn advance(room: &mut Room, slot: usize, now: Duration, schemas: &Schemas) {
    let team = room.players[slot].info.team;
    let peer = room_peer_mut(room, slot);
    assert!(peer.world.world_started());
    assert!(peer.world.active_body_id().is_none());
    peer.advance_payload_voice(schemas, team, now).unwrap();
}

#[test]
#[ignore = "tier:t3a-runtime: requires prepared 104319 objective room and reliable voice schemas"]
fn prepared_assembly_announcements_follow_admission_across_ack_loss_and_team_changes() {
    let contract: Json = serde_json::from_str(include_str!(
        "../../../../../fixtures/behavior/assembly-announcement-seat-v1.json"
    ))
    .unwrap();
    let input = &contract["input"];
    let expected = &contract["expected"];
    let runtime = std::path::PathBuf::from(std::env::var_os("ORPHEUS_RUNTIME_DIR").unwrap());
    let catalog = MapCatalog::load(runtime.join("data/game_maps_174.json")).unwrap();
    let assets = SceneAssets::load(&runtime).unwrap();
    let schemas = Schemas::load(runtime.join("data/game_schemas_174.json")).unwrap();
    let guid = |id: &Json| orpheus_core::parse_guid(id.as_str().unwrap()).unwrap();
    let sizes: [u8; 2] = serde_json::from_value(input["team_sizes"].clone()).unwrap();
    let map = catalog
        .game_map(
            guid(&input["map"]),
            guid(&input["mode"]),
            "Escort",
            false,
            &sizes,
        )
        .unwrap();
    let scene = assets.prepare_custom(map, 0, START_MANUALLY).unwrap();
    let mut room = Room {
        map: scene.map().clone(),
        players: Vec::new(),
        members: IndexMap::new(),
        world: Some(RoomWorld {
            scene: Box::new(scene),
            cards: vec![PlayerCard::default(); 4],
            patrol: PatrolScript::load().unwrap(),
            patrol_generation: 0,
        }),
        custom_host: Default::default(),
        debug_control: room::RoomDebugControl::new(FIRST_TICK, Duration::ZERO),
        injection: None,
    };
    let mut sequences = [0; 4];
    reserve_admission(&mut room, 0, 0, 0);
    reserve_admission(&mut room, 1, 1, 0);
    start_viewer(&mut room, 0, &mut sequences[0]);
    start_viewer(&mut room, 1, &mut sequences[1]);
    room.advance_custom_mode(Duration::ZERO).unwrap();
    assert!(
        room.world
            .as_mut()
            .unwrap()
            .scene
            .request_custom_mode_start()
    );
    let now = Duration::from_millis(input["assembly_ms"].as_u64().unwrap());
    let due = now + Duration::from_millis(input["follow_up_ms"].as_u64().unwrap());
    let frame = FIRST_TICK + 2;
    room.advance_custom_mode(now).unwrap();
    room.finish_simulation(frame, now).unwrap();
    assert_eq!(
        room.world.as_ref().unwrap().scene.selected_phase(),
        Some(MatchPhase::Assemble)
    );
    for slot in 0..2 {
        queue_presentation(&mut room, slot, frame, now);
        assert!(room_peer(&room, slot).world.ready().iter().any(|record| {
            let update: &EntityUpdate = record.borrow();
            update.entity == GAME_MODE_ENTITY && update.chunk.is_some()
        }));
        advance(&mut room, slot, now, &schemas);
        assert!(!room_peer(&room, slot).egress.has_queued_reliable());
    }

    // Both mode frames are still pending. Changing slots within a team keeps
    // the announcement, while moving to a spectator seat cancels it.
    assert_eq!(
        room.move_custom_seat(0, SPECTATOR_TEAM, Some(0), 1, &schemas)
            .unwrap(),
        Some(0)
    );
    assert_eq!(
        room.move_custom_seat(1, 1, Some(1), 1, &schemas).unwrap(),
        Some(1)
    );
    for (slot, seq) in sequences.iter_mut().enumerate().take(2) {
        let peer = room_peer_mut(&mut room, slot);
        acknowledge_world_frame(peer, seq);
        drain(peer, seq);
        advance(&mut room, slot, now, &schemas);
    }
    let moved = room_peer_mut(&mut room, 0);
    let voices = voice_frame(moved, &mut sequences[0], &schemas);
    assert_eq!(expected["after_crossing"], voices.len());
    resolve_packet(moved, sequences[0], true, now);

    let stable = room_peer_mut(&mut room, 1);
    let first = voice_frame(stable, &mut sequences[1], &schemas);
    assert_cue(&first, expected, &expected["preparation"][1]);
    resolve_packet(stable, sequences[1], false, now);
    stable.advance_payload_voice(&schemas, 1, now).unwrap();
    let retry = voice_frame(stable, &mut sequences[1], &schemas);
    assert_eq!(retry, first);
    resolve_packet(stable, sequences[1], true, now);
    advance(&mut room, 1, now, &schemas);

    // A new viewer receives the current assembly, independent of the old
    // occupant. A round trip between voice polls must not revive its follow-up.
    reserve_admission(&mut room, 2, 0, 0);
    start_viewer_without_controller(&mut room, 2, &mut sequences[2]);
    wait_for_controller(&mut room, 2, &mut sequences[2], frame, now);
    drain(room_peer_mut(&mut room, 2), &mut sequences[2]);
    advance(&mut room, 2, now, &schemas);
    let late = room_peer_mut(&mut room, 2);
    let first = voice_frame(late, &mut sequences[2], &schemas);
    assert_cue(&first, expected, &expected["preparation"][0]);
    resolve_packet(late, sequences[2], true, now);
    advance(&mut room, 2, now, &schemas);
    for team in [1, 0] {
        assert_eq!(
            room.move_custom_seat(2, team, Some(0), 1, &schemas)
                .unwrap(),
            Some(0)
        );
    }
    for (slot, seq) in sequences.iter_mut().enumerate().take(3) {
        let peer = room_peer_mut(&mut room, slot);
        acknowledge_world_frame(peer, seq);
        drain(peer, seq);
        advance(&mut room, slot, due - Duration::from_millis(1), &schemas);
        let peer = room_peer_mut(&mut room, slot);
        assert!(voice_frame(peer, seq, &schemas).is_empty());
        resolve_packet(peer, *seq, true, due);
        advance(&mut room, slot, due, &schemas);
        let peer = room_peer_mut(&mut room, slot);
        let follow = voice_frame(peer, seq, &schemas);
        if slot == 1 {
            assert_cue(&follow, expected, &expected["select"]);
        } else {
            assert_eq!(expected["after_crossing"], follow.len());
        }
        resolve_packet(peer, *seq, true, due);
    }

    room.retire_member(0, due.as_secs_f64()).unwrap();
    assert!(!room.member_loaded(0));
    reserve_admission(&mut room, 3, SPECTATOR_TEAM, 0);
    start_viewer_without_controller(&mut room, 3, &mut sequences[3]);
    wait_for_controller(&mut room, 3, &mut sequences[3], frame, due);
    drain(room_peer_mut(&mut room, 3), &mut sequences[3]);
    advance(&mut room, 3, due, &schemas);
    let voices = voice_frame(room_peer_mut(&mut room, 3), &mut sequences[3], &schemas);
    assert_eq!(expected["late_spectator"], voices.len());
}
