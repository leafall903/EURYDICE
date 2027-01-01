//! Encrypted lobby connection and its negotiated group indexes.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use orpheus_core::service_tcp::PeerStream;
use orpheus_wire::jam_cipher::Jam;
use orpheus_wire::jam_codec::{Fields, Schemas};
use orpheus_wire::jam_framing::{self, FrameReader};
use orpheus_wire::jam_handshake::Channel;

const KEEPALIVE: Duration = Duration::from_secs(10);
// Inbound payload budget, excluding the u24 header. The OpenWatch Team's
// internal/lobby/server.go documents a 65,229-byte Workshop paste and larger
// exports. Keep its 1 MiB bulk allowance even across several TCP reads.
// This is a service budget, not a limit on outbound lobby state.
const MAX_INBOUND_PAYLOAD: usize = 1024 * 1024;

/// Protocol CRC, message ID and its decoded fields.
pub type LobbyMessage = (u32, u32, Fields);

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Announced,
    Message { crc: u32, offset: u8, body: Vec<u8> },
}

pub struct LobbyTransport {
    stream: PeerStream,
    reader: FrameReader,
    tx: Jam,
    pending: VecDeque<Vec<u8>>,
    before_handoff: usize,
    event_before_handoff: bool,
    groups: Vec<u32>,
    wire_of: HashMap<u32, u8>,
    last_keepalive: Instant,
    pub sequence: u32,
}

impl LobbyTransport {
    pub fn new(stream: TcpStream, channel: Channel) -> io::Result<Self> {
        Ok(Self::from_peer(
            PeerStream::new(stream, Arc::default())?,
            channel,
        ))
    }

    pub fn from_peer(stream: PeerStream, channel: Channel) -> Self {
        Self {
            stream,
            reader: FrameReader::with_limit(channel.rx, MAX_INBOUND_PAYLOAD),
            tx: channel.tx,
            pending: VecDeque::new(),
            before_handoff: 0,
            event_before_handoff: false,
            groups: Vec::new(),
            wire_of: HashMap::new(),
            last_keepalive: Instant::now(),
            sequence: channel.seq,
        }
    }

    pub fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.stream.set_deadline(deadline);
    }

    pub fn groups(&self) -> &[u32] {
        &self.groups
    }

    pub fn wire_for(&self, crc: u32) -> Option<u8> {
        self.wire_of.get(&crc).copied()
    }

    /// The poll callback can deliver a new custom seat before receiving
    /// queued input. Only frames already read by this transport have a
    /// known ordering relative to that handoff.
    pub fn mark_custom_handoff(&mut self) {
        self.before_handoff = self.pending.len() + usize::from(self.reader.has_partial_frame());
    }

    pub fn event_predates_custom_handoff(&self) -> bool {
        self.event_before_handoff
    }

    pub fn send(&mut self, payload: &[u8]) -> io::Result<()> {
        jam_framing::send_frame(&mut self.stream, &mut self.tx, payload)
    }

    pub fn send_message(
        &mut self,
        schemas: &Schemas,
        (crc, id, fields): &LobbyMessage,
    ) -> io::Result<bool> {
        let Some(wire) = self.wire_for(*crc) else {
            return Ok(false);
        };
        let mut frame = schemas.header(*crc, wire, *id).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("lobby {crc:08X}/{id}: {error}"),
            )
        })?;
        frame.extend(schemas.encode(*crc, *id, fields).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("lobby {crc:08X}/{id}: {error}"),
            )
        })?);
        self.send(&frame)?;
        Ok(true)
    }

    /// Handle control traffic in frame order and return the next lobby event.
    pub fn receive(&mut self) -> io::Result<Option<Event>> {
        self.receive_until(|_| Ok(true))
    }

    pub fn receive_until(
        &mut self,
        mut poll: impl FnMut(&mut Self) -> io::Result<bool>,
    ) -> io::Result<Option<Event>> {
        let mut data = [0; 65_536];
        loop {
            if self.pending.is_empty() {
                self.check_framing()?;
            }
            if !poll(self)? {
                return Ok(None);
            }
            while let Some(frame) = self.pending.pop_front() {
                // Every frame counts, including controls and discarded groups.
                let old = self.before_handoff != 0;
                self.before_handoff = self.before_handoff.saturating_sub(1);
                if let Some(event) = self.handle_frame(frame)? {
                    self.event_before_handoff = old;
                    return Ok(Some(event));
                }
            }

            // The final buffered frames might all be controls. Propagate a
            // terminal header error through the session before another read.
            self.check_framing()?;
            match self.stream.read(&mut data) {
                Ok(0) => return Ok(None),
                Ok(count) => self.pending.extend(self.reader.feed(&data[..count])),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if self.stream.deadline_expired() {
                        return Err(error);
                    }
                    if self.last_keepalive.elapsed() > KEEPALIVE {
                        self.send(&jam_framing::PONG)?;
                        self.last_keepalive = Instant::now();
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn check_framing(&self) -> io::Result<()> {
        match self.reader.error() {
            Some(error) => Err(io::Error::new(io::ErrorKind::InvalidData, error)),
            None => Ok(()),
        }
    }

    fn handle_frame(&mut self, frame: Vec<u8>) -> io::Result<Option<Event>> {
        let [wire, offset, ..] = frame.as_slice() else {
            return Ok(None);
        };
        if *wire != jam_framing::CONTROL_WIRE {
            let Some(&crc) = self.groups.get(usize::from(*wire) - 1) else {
                return Ok(None);
            };
            return Ok(Some(Event::Message {
                crc,
                offset: *offset,
                body: frame[2..].to_vec(),
            }));
        }

        match *offset {
            jam_framing::ANNOUNCE => {
                let groups = jam_framing::parse_announcement(&frame)?;
                // Zero is reserved for controls. A later duplicate CRC wins outbound mapping.
                self.wire_of = groups
                    .iter()
                    .take(usize::from(u8::MAX))
                    .enumerate()
                    .map(|(index, &crc)| (crc, (index + 1) as u8))
                    .collect();
                self.groups = groups;
                self.send(&jam_framing::CONNECTED)?;
                Ok(Some(Event::Announced))
            }
            jam_framing::PING => {
                self.last_keepalive = Instant::now();
                self.send(&jam_framing::PONG)?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;

    fn budget() -> serde_json::Value {
        let contract: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/jam-framing-v1.json"
        ))
        .unwrap();
        let bounds = &contract["bounded_reader"];
        assert_eq!(bounds["lobby_payload_limit"], MAX_INBOUND_PAYLOAD);
        bounds.clone()
    }

    fn peers() -> (TcpStream, LobbyTransport) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let (stream, _) = listener.accept().unwrap();
        let channel = Channel {
            rx: Jam::new(&[1; 32]),
            tx: Jam::new(&[2; 32]),
            seq: 42,
        };
        let mut transport = LobbyTransport::new(stream, channel).unwrap();
        transport.set_deadline(Some(Instant::now() + Duration::from_secs(10)));
        (client, transport)
    }

    #[test]
    fn oversized_header_ends_only_its_peer_after_the_valid_prefix() {
        let declared = budget()["lobby_payload_limit"].as_u64().unwrap() as usize + 1;
        let mut wire = Vec::new();
        let mut tx = Jam::new(&[1; 32]);
        // The same three complete payloads as the framing example, plus a
        // final control that produces no event before the bad header.
        let group = *b"RAIN";
        let mut announce = vec![jam_framing::CONTROL_WIRE, jam_framing::ANNOUNCE];
        announce.extend_from_slice(&1u32.to_le_bytes());
        announce.extend_from_slice(&group);
        for frame in [
            announce.as_slice(),
            &[],
            b"\x01\x2bbirch#021",
            &jam_framing::CONNECTED,
        ] {
            jam_framing::send_frame(&mut wire, &mut tx, frame).unwrap();
        }
        let valid = wire.len();
        let mut header = (declared as u32).to_be_bytes();
        tx.crypt_in_place(&mut header[1..]);
        wire.extend_from_slice(&header[1..]);
        let expected = Some(Event::Message {
            crc: u32::from_le_bytes(group),
            offset: 0x2b,
            body: b"birch#021".to_vec(),
        });
        for buffered in [true, false] {
            let (mut client, mut peer) = peers();
            if buffered {
                // Force controls, data and the oversized header into one read.
                peer.pending.extend(peer.reader.feed(&wire));
                peer.mark_custom_handoff();
            } else {
                // Keep the connection open. No payload or EOF is required.
                client.write_all(&wire).unwrap();
            }
            assert_eq!(peer.receive().unwrap(), Some(Event::Announced));
            assert_eq!(peer.receive().unwrap(), expected);
            assert_eq!(peer.event_predates_custom_handoff(), buffered);
            let error = peer.receive().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                error
                    .get_ref()
                    .unwrap()
                    .downcast_ref::<jam_framing::FrameTooLong>(),
                Some(&jam_framing::FrameTooLong {
                    declared,
                    limit: MAX_INBOUND_PAYLOAD
                })
            );
            assert_eq!(peer.before_handoff, 0);
            assert!(peer.pending.is_empty());
            assert!(!peer.reader.has_partial_frame());
            assert_eq!(
                peer.receive_until(|_| panic!("polled terminated peer"))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );

            let (mut next, mut independent) = peers();
            next.write_all(&wire[..valid]).unwrap();
            assert_eq!(independent.receive().unwrap(), Some(Event::Announced));
            assert_eq!(independent.receive().unwrap(), expected);
        }
    }

    #[test]
    #[ignore = "tier:t3a-runtime: requires the separately prepared 104319 lobby schemas"]
    fn prepared_custom_settings_payloads_fit_lobby_frame_budget() {
        use crate::lobby_custom_room::{GAME_REQUEST, LAST_SETTINGS_PART, is_edit};
        use orpheus_wire::jam_codec::Value;

        let root = std::path::PathBuf::from(std::env::var_os("ORPHEUS_RUNTIME_DIR").unwrap());
        let schemas = Schemas::load(root.join("data/schemas_174.json")).unwrap();
        let lengths: Vec<usize> =
            serde_json::from_value(budget()["settings_sample_lengths"].clone()).unwrap();
        assert_eq!(lengths.last(), Some(&MAX_INBOUND_PAYLOAD));
        assert!(lengths.windows(2).all(|pair| pair[0] < pair[1]));
        for wire_len in [65_535, 65_536, 65_537] {
            assert!(lengths.contains(&(wire_len - 3)));
        }
        let base = schemas.base(GAME_REQUEST).unwrap();
        let offset = u8::try_from(LAST_SETTINGS_PART - base).unwrap();
        let mut fields = schemas.empty(GAME_REQUEST, LAST_SETTINGS_PART).unwrap();
        let overhead = 2 + schemas
            .encode(GAME_REQUEST, LAST_SETTINGS_PART, &fields)
            .unwrap()
            .len();
        let mut tx = Jam::new(&[1; 32]);
        let mut wire = Vec::new();
        for &length in &lengths {
            // Only synthetic text is used. Count the client wire and offset
            // in the payload, and the u24 envelope separately.
            assert!((overhead..=MAX_INBOUND_PAYLOAD).contains(&length));
            fields.insert(0x168, Value::String("q".repeat(length - overhead)));
            let mut frame = vec![1, offset];
            frame.extend(
                schemas
                    .encode(GAME_REQUEST, LAST_SETTINGS_PART, &fields)
                    .unwrap(),
            );
            assert_eq!(frame.len(), length);
            jam_framing::send_frame(&mut wire, &mut tx, &frame).unwrap();
        }

        let (mut client, mut peer) = peers();
        peer.groups.push(GAME_REQUEST);
        let sender = thread::spawn(move || client.write_all(&wire));
        for length in lengths {
            let Some(Event::Message { crc, offset, body }) = peer.receive().unwrap() else {
                panic!("missing settings frame of {length} bytes")
            };
            let id = base + u32::from(offset);
            assert_eq!(
                (crc, id, body.len() + 2),
                (GAME_REQUEST, LAST_SETTINGS_PART, length)
            );
            let decoded = schemas.decode(crc, id, &body, true).unwrap();
            assert_eq!(
                decoded.get(&0x168),
                Some(&Value::String("q".repeat(length - overhead)))
            );
            assert!(is_edit(&(crc, id, decoded)));
        }
        sender.join().unwrap().unwrap();
        assert_eq!(peer.receive().unwrap(), None);
    }

    #[test]
    fn custom_handoff_marks_buffered_frames_and_only_the_partial_frame_already_started() {
        let case: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/custom-start-seat-v1.json"
        ))
        .unwrap();
        let input = &case["buffered_start"];
        let action: u8 = serde_json::from_value(input["action"].clone()).unwrap();
        let message = [1, 18, action];
        let mut cipher = Jam::new(&[1; 32]);
        let mut wire = Vec::new();
        // A control and an unknown wire must consume their positions too.
        for payload in [
            message.as_slice(),
            &jam_framing::CONNECTED,
            &[2, 18, action],
        ] {
            jam_framing::send_frame(&mut wire, &mut cipher, payload).unwrap();
        }
        let start = wire.len();
        jam_framing::send_frame(&mut wire, &mut cipher, &message).unwrap();
        let end = wire.len();
        jam_framing::send_frame(&mut wire, &mut cipher, &message).unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        for split in start..=end {
            let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (stream, _) = listener.accept().unwrap();
            drop(client);
            let mut transport = LobbyTransport::new(
                stream,
                Channel {
                    rx: Jam::new(&[1; 32]),
                    tx: Jam::new(&[2; 32]),
                    seq: 42,
                },
            )
            .unwrap();
            transport
                .groups
                .push(crate::lobby_custom_room::GAME_REQUEST);
            // Seed the two reads directly to avoid relying on TCP segmentation.
            transport
                .pending
                .extend(transport.reader.feed(&wire[..split]));
            let expected = Some(Event::Message {
                crc: crate::lobby_custom_room::GAME_REQUEST,
                offset: 18,
                body: vec![action],
            });
            assert_eq!(
                transport
                    .receive_until(|t| {
                        t.mark_custom_handoff();
                        Ok(true)
                    })
                    .unwrap(),
                expected
            );
            let mut flags = vec![transport.event_predates_custom_handoff()];
            transport
                .pending
                .extend(transport.reader.feed(&wire[split..]));
            for _ in 0..2 {
                assert_eq!(transport.receive().unwrap(), expected);
                flags.push(transport.event_predates_custom_handoff());
            }
            let label = if split == start {
                "started_after_handoff"
            } else {
                "started_before_handoff"
            };
            assert_eq!(serde_json::json!(flags), input[label], "split {split}");
        }
    }

    #[test]
    fn negotiates_groups_before_dispatching_and_handles_reannouncement() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let channel = Channel {
                rx: Jam::new(&[1; 32]),
                tx: Jam::new(&[2; 32]),
                seq: 42,
            };
            let mut transport = LobbyTransport::new(stream, channel).unwrap();

            assert_eq!(transport.receive().unwrap(), Some(Event::Announced));
            assert_eq!(transport.groups(), [1, 2, 1]);
            assert_eq!(transport.wire_for(1), Some(3));
            assert_eq!(
                transport.receive().unwrap(),
                Some(Event::Message {
                    crc: 2,
                    offset: 7,
                    body: b"abc".to_vec(),
                })
            );
            assert_eq!(transport.receive().unwrap(), Some(Event::Announced));
            assert_eq!(transport.groups(), [4]);
            assert_eq!(transport.wire_for(2), None);
            assert_eq!(transport.wire_for(4), Some(1));
            assert_eq!(transport.receive().unwrap(), None);
        });

        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut tx = Jam::new(&[1; 32]);
        let mut outgoing = Vec::new();
        for frame in [
            b"\x02\x06ignored".as_slice(),
            b"\x00\x00\x03\x00\x00\x00\x01\x00\x00\x00\x02\x00\x00\x00\x01\x00\x00\x00",
            &jam_framing::PONG,
            b"\x02\x07abc",
            b"\x00\x00\x01\x00\x00\x00\x04\x00\x00\x00",
        ] {
            jam_framing::send_frame(&mut outgoing, &mut tx, frame).unwrap();
        }
        client.write_all(&outgoing).unwrap();
        let mut replies = [0; 15];
        client.read_exact(&mut replies).unwrap();
        let mut reader = FrameReader::new(Jam::new(&[2; 32]));
        assert_eq!(
            reader.feed(&replies),
            [
                jam_framing::CONNECTED,
                jam_framing::PONG,
                jam_framing::CONNECTED,
            ]
        );

        drop(client);
        server.join().unwrap();
    }
}
