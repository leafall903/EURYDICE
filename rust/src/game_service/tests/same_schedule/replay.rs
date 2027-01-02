//! Deterministic offline input replay across two independent fresh rooms.
//!
//! Provenance: adapted in design from OpenWatch-ref
//! `internal/game/match/recordingreplay_test.go` (`replayRecording`, `feed`,
//! `TestARecordingReplays`, `TestARecordedMissionReplaysToTheTickAtAnySendRate`,
//! `digester.take`) while retaining EURYDICE's `GameClock`, `State` ingress,
//! and `ReceiveWindow` contracts without reusing `World` or adding production
//! sample-specific branches.
use super::*;
use crate::game_link::delivery;
use serde::Deserialize;
use std::collections::{BTreeSet, HashSet};

const PING_REQUEST_ID: u32 = 21610;
const PING_REPLY_ID: u32 = 20306;
const LOADED_REQUEST_ID: u32 = 21602;
const INSTANCE_REPLY_ID: u32 = 20300;
const FIELD_MARKER: u32 = 0x78;
const FIELD_SAMPLES: u32 = 0x80;
const DRAIN_TICKS: u32 = SEND_EVERY * 2;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct ScheduleInput {
    frame: u32,
    seq: u32,
    kind: String,
    marker: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleExpected {
    consumption_count: usize,
    room_ticks: u32,
    accepted_ping_markers: Vec<u64>,
    require_identical_runs: bool,
    forbid_world_reuse: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct RoomScheduleFixture {
    schema_version: u32,
    case_id: String,
    target_build: u32,
    bundle_key: String,
    model: String,
    seed: u64,
    initial_tick: u32,
    send_every: u32,
    quanta_us: u32,
    input_digest: String,
    evidence: String,
    client_acceptance: String,
    inputs: Vec<ScheduleInput>,
    expected: ScheduleExpected,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReplayOutcome {
    room_id: MatchId,
    socket_addr: SocketAddr,
    consumption_count: usize,
    ticks_run: u32,
    accepted_ping_markers: Vec<u64>,
    retransmitted_reliable_count: usize,
    end_token: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScheduleError {
    EmptyInputs,
    DuplicateSequence(u32),
    NonMonotonicFrame { previous: u32, current: u32 },
    DigestMismatch,
}

fn fnv1a_feed(state: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *state ^= u64::from(byte);
        *state = state.wrapping_mul(FNV_PRIME);
    }
}

fn canonical_input_digest(fixture: &RoomScheduleFixture, inputs: &[ScheduleInput]) -> String {
    let mut hash = FNV_OFFSET;
    let header = format!(
        "b={};k={};m={};s={};t={};e={};q={}\n",
        fixture.target_build,
        fixture.bundle_key,
        fixture.model,
        fixture.seed,
        fixture.initial_tick,
        fixture.send_every,
        fixture.quanta_us
    );
    fnv1a_feed(&mut hash, header.as_bytes());
    for entry in inputs {
        let line = format!(
            "{}:{}:{}:{}\n",
            entry.frame, entry.seq, entry.kind, entry.marker
        );
        fnv1a_feed(&mut hash, line.as_bytes());
    }
    format!("{hash:016x}")
}

fn compute_end_token(
    fixture: &RoomScheduleFixture,
    consumption_count: usize,
    ticks_run: u32,
    accepted_ping_markers: &[u64],
    transcript: &[(u32, u64)],
) -> String {
    let mut hash = FNV_OFFSET;
    let summary = format!(
        "k={};m={};s={};c={consumption_count};t={ticks_run}\n",
        fixture.bundle_key, fixture.model, fixture.seed
    );
    fnv1a_feed(&mut hash, summary.as_bytes());
    for marker in accepted_ping_markers {
        fnv1a_feed(&mut hash, format!("p:{marker}\n").as_bytes());
    }
    for (offset, marker) in transcript {
        fnv1a_feed(&mut hash, format!("r:{offset}:{marker}\n").as_bytes());
    }
    format!("{hash:016x}")
}

fn validate_schedule(
    fixture: &RoomScheduleFixture,
    inputs: &[ScheduleInput],
) -> Result<(), ScheduleError> {
    if inputs.is_empty() {
        return Err(ScheduleError::EmptyInputs);
    }
    let mut seen_seq = HashSet::new();
    let mut previous_frame = fixture.initial_tick;
    for entry in inputs {
        if entry.frame < previous_frame {
            return Err(ScheduleError::NonMonotonicFrame {
                previous: previous_frame,
                current: entry.frame,
            });
        }
        previous_frame = entry.frame;
        if !seen_seq.insert(entry.seq) {
            return Err(ScheduleError::DuplicateSequence(entry.seq));
        }
    }
    if canonical_input_digest(fixture, inputs) != fixture.input_digest {
        return Err(ScheduleError::DigestMismatch);
    }
    Ok(())
}

fn load_fixture() -> RoomScheduleFixture {
    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/room-schedule-v1.json"
    ));
    let parsed: RoomScheduleFixture =
        serde_json::from_str(raw).expect("valid room-schedule-v1.json fixture");
    assert_eq!(parsed.schema_version, 1);
    assert_eq!(parsed.case_id, "room-schedule.deterministic-replay.v1");
    assert_eq!(parsed.target_build, 104319);
    assert_eq!(parsed.initial_tick, FIRST_TICK);
    assert_eq!(parsed.send_every, SEND_EVERY);
    assert_eq!(parsed.quanta_us, RETAIL_QUANTA);
    assert_ne!(parsed.seed, 0, "replay seed must be fixed and non-zero");
    assert_eq!(parsed.evidence, "synthetic-deterministic-replay");
    assert_eq!(parsed.client_acceptance, "pending");
    assert!(parsed.expected.require_identical_runs);
    assert!(parsed.expected.forbid_world_reuse);
    parsed
}

fn encode_ping(schemas: &Schemas, marker: u64) -> crate::game_messages::EncodedMessage {
    encode(
        schemas,
        PING_REQUEST_ID,
        &Fields::from([
            (FIELD_MARKER, Value::Unsigned(marker)),
            (FIELD_SAMPLES, Value::Array(vec![Value::Unsigned(25)])),
        ]),
    )
    .expect("encode ping message")
}

fn encode_loaded(schemas: &Schemas) -> crate::game_messages::EncodedMessage {
    encode(schemas, LOADED_REQUEST_ID, &Fields::new()).expect("encode loaded message")
}

fn send_channel_packet(
    client: &mut Client,
    reliable: &[(u32, crate::game_messages::EncodedMessage)],
    unreliable: &[crate::game_messages::EncodedMessage],
) -> Packet {
    let mut payload = BitWriter::new();
    write_channel(&mut payload, reliable, unreliable).expect("encode channel payload");
    let packet = Packet {
        conn: client.connection,
        kind: KIND_FRAME,
        seq: client.next,
        ack: client.window.expected,
        ack_bits: client.window.bits,
        flags: ACK,
        payload: payload.into_bytes(),
    };
    client.next = client.next.wrapping_add(1);
    client
        .socket
        .send(&client.cipher.seal(&packet).expect("seal client packet"))
        .expect("send client packet");
    packet
}

fn replay_in_fresh_room(
    room_id: MatchId,
    fixture: &RoomScheduleFixture,
    inputs: &[ScheduleInput],
    stop_after_ticks: Option<u32>,
) -> ReplayOutcome {
    // Construct a completely independent room, clock, socket, and cipher per run.
    let schemas = Arc::new(super::super::harness::fixture());
    let mut state = State::new(Arc::clone(&schemas), PatrolScript::load().unwrap());
    let ticket = state
        .open_match(
            room_id,
            GameMap::practice_range(),
            player(),
            None,
            Duration::ZERO,
        )
        .unwrap()
        .remove(0);
    let server = UdpSocket::bind(local()).unwrap();
    let socket_addr = server.local_addr().unwrap();
    let mut client = Client::new(socket_addr, &ticket);

    // Handshake at t = 0 and receive the initial instance message (20300).
    let mut now = Duration::ZERO;
    client.send(SYN, Vec::new());
    startup::receive_request(&mut state, &server, now);
    let hello = client.receive();
    assert_eq!((hello.kind, hello.flags), (KIND_CONTROL, SYN | ACK));
    assert!(client.window.accept(hello.seq));
    client.send(ACK, Vec::new());
    startup::receive_request(&mut state, &server, now);

    let mut ready = false;
    for step in 1..=SEND_EVERY * 2 {
        now = Duration::from_micros(u64::from(step) * u64::from(fixture.quanta_us));
        let prev = state.clock.frame();
        state.tick(&server, now, 0).unwrap();
        if state.clock.frame() / fixture.send_every > prev / fixture.send_every {
            let packet = client.receive();
            assert!(client.window.accept(packet.seq));
            if messages(&schemas, &packet)
                .iter()
                .any(|item| item.message.id == INSTANCE_REPLY_ID)
            {
                client.send(ACK, Vec::new());
                startup::receive_request(&mut state, &server, now);
                ready = true;
                break;
            }
        }
    }
    assert!(ready, "fresh room did not emit initial instance message");

    let mut cursor = 0usize;
    let mut consumption_count = 0usize;
    let mut seen_reliable = BTreeSet::new();
    let mut retransmitted_reliable_count = 0usize;
    let mut accepted_ping_markers = Vec::new();
    let mut transcript = Vec::new();
    let mut ticks_run = 0u32;

    let max_frame = inputs
        .iter()
        .map(|entry| entry.frame)
        .max()
        .unwrap_or(fixture.initial_tick);
    let total_ticks = max_frame.saturating_sub(fixture.initial_tick) + 1;
    let base_now = now;

    for offset in 0..total_ticks {
        if stop_after_ticks.is_some_and(|limit| offset >= limit) {
            break;
        }
        let target_frame = fixture.initial_tick + offset;
        let step_now =
            base_now + Duration::from_micros(u64::from(offset + 1) * u64::from(fixture.quanta_us));
        let mut hold_ack = false;

        while cursor < inputs.len() && inputs[cursor].frame == target_frame {
            let entry = &inputs[cursor];
            cursor += 1;
            consumption_count += 1;
            match entry.kind.as_str() {
                "reliable_loaded" => {
                    send_channel_packet(&mut client, &[(0, encode_loaded(&schemas))], &[]);
                    startup::receive_request(&mut state, &server, step_now);
                }
                "ping" | "resend_ping" => {
                    let ping = encode_ping(&schemas, entry.marker);
                    send_channel_packet(&mut client, &[], &[ping]);
                    startup::receive_request(&mut state, &server, step_now);
                }
                "late_ack" => {
                    hold_ack = false;
                    client.send(ACK, Vec::new());
                    startup::receive_request(&mut state, &server, step_now);
                }
                other => panic!("unsupported schedule input kind: {other}"),
            }
            if offset == 2 && entry.kind == "resend_ping" {
                // Withhold ACK on this send cycle so the subsequent late_ack exercises delayed ack handling.
                hold_ack = true;
            }
        }

        let prev = state.clock.frame();
        state.tick(&server, step_now, 0).unwrap();
        ticks_run += 1;
        if state.clock.frame() / fixture.send_every > prev / fixture.send_every {
            let packet = client.receive();
            assert!(client.window.accept(packet.seq));
            for item in messages(&schemas, &packet) {
                if !seen_reliable.insert(item.sequence) {
                    retransmitted_reliable_count += 1;
                    continue;
                }
                if item.message.id == PING_REPLY_ID {
                    if let Some(Value::Unsigned(marker)) = item.message.fields.get(&FIELD_MARKER) {
                        accepted_ping_markers.push(*marker);
                        transcript.push((offset, *marker));
                    }
                }
            }
            if !hold_ack {
                client.send(ACK, Vec::new());
                startup::receive_request(&mut state, &server, step_now);
            }
        }
    }

    // Drain any in-flight reliable replies when not simulating an early return.
    if stop_after_ticks.is_none() {
        for drain in 1..=DRAIN_TICKS {
            let drain_now = base_now
                + Duration::from_micros(
                    u64::from(total_ticks + drain) * u64::from(fixture.quanta_us),
                );
            let prev = state.clock.frame();
            state.tick(&server, drain_now, 0).unwrap();
            if state.clock.frame() / fixture.send_every > prev / fixture.send_every {
                let packet = client.receive();
                assert!(client.window.accept(packet.seq));
                for item in messages(&schemas, &packet) {
                    if !seen_reliable.insert(item.sequence) {
                        retransmitted_reliable_count += 1;
                        continue;
                    }
                    if item.message.id == PING_REPLY_ID {
                        if let Some(Value::Unsigned(marker)) =
                            item.message.fields.get(&FIELD_MARKER)
                        {
                            accepted_ping_markers.push(*marker);
                            transcript.push((total_ticks + drain - 1, *marker));
                        }
                    }
                }
                client.send(ACK, Vec::new());
                startup::receive_request(&mut state, &server, drain_now);
            }
        }
    }

    let end_token = compute_end_token(
        fixture,
        consumption_count,
        ticks_run,
        &accepted_ping_markers,
        &transcript,
    );

    ReplayOutcome {
        room_id,
        socket_addr,
        consumption_count,
        ticks_run,
        accepted_ping_markers,
        retransmitted_reliable_count,
        end_token,
    }
}

#[test]
fn deterministic_input_replay_matches_across_two_independent_rooms() {
    let fixture = load_fixture();
    assert_eq!(validate_schedule(&fixture, &fixture.inputs), Ok(()));

    let run_a = replay_in_fresh_room([5, 11], &fixture, &fixture.inputs, None);
    let run_b = replay_in_fresh_room([5, 12], &fixture, &fixture.inputs, None);

    assert_ne!(run_a.room_id, run_b.room_id);
    assert_ne!(run_a.socket_addr, run_b.socket_addr);
    assert_eq!(run_a.consumption_count, fixture.expected.consumption_count);
    assert_eq!(run_a.ticks_run, fixture.expected.room_ticks);
    assert_eq!(
        run_a.accepted_ping_markers,
        fixture.expected.accepted_ping_markers
    );
    assert_eq!(run_a.consumption_count, run_b.consumption_count);
    assert_eq!(run_a.ticks_run, run_b.ticks_run);
    assert_eq!(run_a.accepted_ping_markers, run_b.accepted_ping_markers);
    assert_eq!(
        run_a.retransmitted_reliable_count,
        run_b.retransmitted_reliable_count
    );
    assert_eq!(run_a.end_token, run_b.end_token);
}

#[test]
fn replay_detects_swapped_same_frame_inputs_missing_tail_and_early_return() {
    let fixture = load_fixture();
    let baseline = replay_in_fresh_room([5, 21], &fixture, &fixture.inputs, None);

    // 1. Swapped same-frame inputs (frame 1001: seq 2/marker 202 <-> seq 3/marker 203).
    let mut swapped = fixture.inputs.clone();
    assert_eq!(swapped[2].frame, swapped[3].frame);
    swapped.swap(2, 3);
    assert_eq!(
        validate_schedule(&fixture, &swapped),
        Err(ScheduleError::DigestMismatch)
    );
    let swapped_run = replay_in_fresh_room([5, 22], &fixture, &swapped, None);
    assert_ne!(
        swapped_run.accepted_ping_markers,
        baseline.accepted_ping_markers
    );
    assert_ne!(swapped_run.end_token, baseline.end_token);

    // 2. Missing tail (last scheduled input dropped).
    let truncated = &fixture.inputs[..fixture.inputs.len() - 1];
    assert_eq!(
        validate_schedule(&fixture, truncated),
        Err(ScheduleError::DigestMismatch)
    );
    let truncated_run = replay_in_fresh_room([5, 23], &fixture, truncated, None);
    assert!(truncated_run.consumption_count < baseline.consumption_count);
    assert_ne!(truncated_run.end_token, baseline.end_token);

    // 3. Early return (loop terminates before completing all scheduled ticks).
    let early_run = replay_in_fresh_room([5, 24], &fixture, &fixture.inputs, Some(3));
    assert!(early_run.ticks_run < baseline.ticks_run);
    assert!(early_run.consumption_count < baseline.consumption_count);
    assert_ne!(early_run.end_token, baseline.end_token);
}

#[test]
fn replay_detects_duplicate_sequences_and_handles_wraparound_and_late_acks() {
    let fixture = load_fixture();

    // 1. Duplicate sequence number rejected by schedule validator.
    let mut duplicated = fixture.inputs.clone();
    duplicated[3].seq = duplicated[2].seq;
    assert_eq!(
        validate_schedule(&fixture, &duplicated),
        Err(ScheduleError::DuplicateSequence(2))
    );

    // 2. Non-monotonic frame rejected by schedule validator.
    let mut reordered = fixture.inputs.clone();
    reordered[4].frame = reordered[1].frame;
    assert_eq!(
        validate_schedule(&fixture, &reordered),
        Err(ScheduleError::NonMonotonicFrame {
            previous: reordered[3].frame,
            current: reordered[4].frame,
        })
    );

    // 3. ReceiveWindow wraparound and duplicate suppression across u32::MAX -> 0 -> 1.
    let mut window = ReceiveWindow {
        expected: u32::MAX - 1,
        bits: 0,
    };
    assert!(window.accept(u32::MAX - 1));
    assert!(window.accept(u32::MAX));
    assert!(window.accept(0));
    assert!(window.accept(1));
    assert!(
        !window.accept(u32::MAX),
        "wrapped duplicate must be rejected"
    );
    assert!(!window.accept(0), "duplicate at zero must be rejected");
    assert!(!window.accept(1), "latest duplicate must be rejected");
    assert_eq!(delivery(u32::MAX, window.expected, window.bits), Some(true));
    assert_eq!(delivery(0, window.expected, window.bits), Some(true));
    assert_eq!(
        delivery(2, window.expected, window.bits),
        None,
        "unreached future sequence must report None (late ACK / pending)"
    );

    // 4. Wire-level duplicate datagram is ignored by State::receive without duplicating ping replies.
    let schemas = Arc::new(super::super::harness::fixture());
    let mut state = State::new(Arc::clone(&schemas), PatrolScript::load().unwrap());
    let ticket = state
        .open_match(
            [5, 31],
            GameMap::practice_range(),
            player(),
            None,
            Duration::ZERO,
        )
        .unwrap()
        .remove(0);
    let server = UdpSocket::bind(local()).unwrap();
    let mut client = Client::new(server.local_addr().unwrap(), &ticket);
    let mut now = Duration::ZERO;
    client.send(SYN, Vec::new());
    startup::receive_request(&mut state, &server, now);
    let hello = client.receive();
    assert!(client.window.accept(hello.seq));
    client.send(ACK, Vec::new());
    startup::receive_request(&mut state, &server, now);

    let first_ping = send_channel_packet(&mut client, &[], &[encode_ping(&schemas, 777)]);
    startup::receive_request(&mut state, &server, now);
    // Resend exact same sealed datagram (duplicate sequence number).
    client
        .socket
        .send(&client.cipher.seal(&first_ping).expect("reseal duplicate"))
        .expect("send duplicate datagram");
    startup::receive_request(&mut state, &server, now);

    let mut received_777 = 0usize;
    let mut seen_reliable = BTreeSet::new();
    for step in 1..=SEND_EVERY * 2 {
        now = Duration::from_micros(u64::from(step) * u64::from(fixture.quanta_us));
        let prev = state.clock.frame();
        state.tick(&server, now, 0).unwrap();
        if state.clock.frame() / fixture.send_every > prev / fixture.send_every {
            let packet = client.receive();
            assert!(client.window.accept(packet.seq));
            for item in messages(&schemas, &packet) {
                if seen_reliable.insert(item.sequence)
                    && item.message.id == PING_REPLY_ID
                    && item.message.fields.get(&FIELD_MARKER) == Some(&Value::Unsigned(777))
                {
                    received_777 += 1;
                }
            }
            client.send(ACK, Vec::new());
            startup::receive_request(&mut state, &server, now);
        }
    }
    assert_eq!(
        received_777, 1,
        "duplicate wire sequence must produce exactly one ping reply"
    );
}
