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
            reader: FrameReader::new(channel.rx),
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
        while poll(self)? {
            while let Some(frame) = self.pending.pop_front() {
                // Every frame counts, including controls and discarded groups.
                let old = self.before_handoff != 0;
                self.before_handoff = self.before_handoff.saturating_sub(1);
                if let Some(event) = self.handle_frame(frame)? {
                    self.event_before_handoff = old;
                    return Ok(Some(event));
                }
            }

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
        Ok(None)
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
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;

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
        use std::io::Write;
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
