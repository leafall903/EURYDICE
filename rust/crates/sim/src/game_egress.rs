//! Outgoing game message queues and the delivery of successfully sent frames.

use std::{borrow::Borrow, collections::VecDeque, error::Error, fmt, mem};

use crate::game_link::delivery;
use crate::game_messages::EncodedMessage;
use crate::world::{
    EntityUpdate, FrameCandidates, SelectedFrame, WorldError, select_frame_with_fractures,
};

type Reliable = (u32, EncodedMessage);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrdinalExhausted;

impl fmt::Display for OrdinalExhausted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("game reliable message ordinals exhausted")
    }
}

impl Error for OrdinalExhausted {}

#[derive(Debug)]
pub enum SendError<E> {
    Select(WorldError),
    Transport(E),
}

impl<E: fmt::Display> fmt::Display for SendError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Select(error) => write!(f, "game frame rejected: {error}"),
            Self::Transport(error) => write!(f, "game frame send failed: {error}"),
        }
    }
}

impl<E: Error + 'static> Error for SendError<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Select(error) => Some(error),
            Self::Transport(error) => Some(error),
        }
    }
}

pub struct FrameRecords<'a, Queued = EntityUpdate> {
    pub tick: u32,
    /// The match supplies the records eligible to send in dependency order.
    pub queued: &'a [Queued],
    pub movements: &'a [EntityUpdate],
    pub owner_correction: bool,
    pub priority_movements: usize,
    pub reliable_only: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordSource {
    Queued(usize),
    Movement(usize),
}

#[derive(Debug, Eq, PartialEq)]
pub struct SentFrame {
    pub sequence: u32,
    /// Records actually sent, including best-effort movement, in wire order.
    pub records: Vec<RecordSource>,
}

#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(any(test, feature = "test-support"), derive(Clone))]
pub struct PacketDelivery<T> {
    pub sequence: u32,
    pub arrived: bool,
    pub records: Vec<T>,
}

#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(any(test, feature = "test-support"), derive(Clone))]
pub struct DeliveryReport<T> {
    pub requeued_reliable: usize,
    /// Sequence and arrival of the latest tracked owner movement.
    pub owner_correction: Option<(u32, bool)>,
    /// Resolved tracked datagrams in send order. The match checks record
    /// lifetimes before applying delivery or requeueing a lost record.
    pub packets: Vec<PacketDelivery<T>>,
}

struct InFlight<T> {
    sequence: u32,
    reliable: Vec<Reliable>,
    records: Vec<T>,
    fractures: Vec<(u8, u8)>,
}

pub struct GameEgress<T> {
    next_reliable: u64,
    reliable: VecDeque<Reliable>,
    unreliable: VecDeque<EncodedMessage>,
    in_flight: VecDeque<InFlight<T>>,
    owner_correction: Option<u32>,
    fracture_mask: [u8; 256],
    acknowledged_fracture_mask: [u8; 256],
}

impl<T> Default for GameEgress<T> {
    fn default() -> Self {
        Self {
            next_reliable: 0,
            reliable: VecDeque::new(),
            unreliable: VecDeque::new(),
            in_flight: VecDeque::new(),
            owner_correction: None,
            fracture_mask: [u8::MAX; 256],
            acknowledged_fracture_mask: [u8::MAX; 256],
        }
    }
}

impl<T> GameEgress<T> {
    pub fn set_map_fracture_mask(&mut self, mask: [u8; 256]) {
        self.fracture_mask = mask;
    }

    pub fn queue_reliable(&mut self, message: EncodedMessage) -> Result<u32, OrdinalExhausted> {
        let ordinal = u32::try_from(self.next_reliable).map_err(|_| OrdinalExhausted)?;
        self.reliable.push_back((ordinal, message));
        self.next_reliable += 1;
        Ok(ordinal)
    }

    pub fn queue_unreliable(&mut self, message: EncodedMessage) {
        self.unreliable.push_back(message);
    }

    pub fn oldest_pending_reliable(&self) -> u64 {
        self.reliable
            .front()
            .into_iter()
            .chain(
                self.in_flight
                    .iter()
                    .filter_map(|packet| packet.reliable.first()),
            )
            .map(|(ordinal, _)| u64::from(*ordinal))
            .min()
            .unwrap_or(self.next_reliable)
    }

    /// Ownership and other prerequisites take effect after the full reliable
    /// prefix, even if the datagram containing the prerequisite arrived first.
    pub fn delivered_through(&self, ordinal: u32) -> bool {
        self.oldest_pending_reliable() > u64::from(ordinal)
    }

    pub fn has_queued_reliable(&self) -> bool {
        !self.reliable.is_empty()
    }

    /// Select and attempt one frame. The transport owns packet sequence
    /// allocation and returns the sequence only after the datagram is sent.
    /// Record associations and queue removal follow that successful send.
    pub fn send_frame<E, Queued: Borrow<EntityUpdate>>(
        &mut self,
        records: FrameRecords<'_, Queued>,
        ack_for_records: impl Fn(&[&EntityUpdate]) -> u32,
        identify: impl FnMut(RecordSource) -> T,
        send: impl FnOnce(Vec<u8>) -> Result<u32, E>,
    ) -> Result<SentFrame, SendError<E>> {
        self.send_frame_with_messages(records, true, ack_for_records, identify, send)
    }

    /// Send an ordinary frame or reserve its payload for world records.
    pub(crate) fn send_frame_with_messages<E, Queued: Borrow<EntityUpdate>>(
        &mut self,
        records: FrameRecords<'_, Queued>,
        include_messages: bool,
        ack_for_records: impl Fn(&[&EntityUpdate]) -> u32,
        mut identify: impl FnMut(RecordSource) -> T,
        send: impl FnOnce(Vec<u8>) -> Result<u32, E>,
    ) -> Result<SentFrame, SendError<E>> {
        // Serialize absolute mask updates so an older value cannot supersede a newer one.
        let mut fractures = Vec::new();
        if !records.reliable_only
            && !self
                .in_flight
                .iter()
                .any(|packet| !packet.fractures.is_empty())
        {
            fractures.extend(
                self.fracture_mask
                    .iter()
                    .zip(&self.acknowledged_fracture_mask)
                    .enumerate()
                    .filter_map(|(index, (&current, &acked))| {
                        (current != acked).then_some((index as u8, current))
                    }),
            );
        }
        let SelectedFrame {
            payload,
            reliable_count,
            unreliable_count,
            entities,
            fracture_count,
        } = select_frame_with_fractures(
            FrameCandidates {
                tick: records.tick,
                reliable: if include_messages {
                    self.reliable.make_contiguous()
                } else {
                    &[]
                },
                unreliable: if include_messages {
                    self.unreliable.make_contiguous()
                } else {
                    &[]
                },
                queued: records.queued,
                movements: records.movements,
                owner_correction: records.owner_correction,
                priority_movements: records.priority_movements,
                reliable_only: records.reliable_only,
            },
            ack_for_records,
            &fractures,
        )
        .map_err(SendError::Select)?;
        let sequence = send(payload).map_err(SendError::Transport)?;
        fractures.truncate(fracture_count);

        let mut sent = Vec::with_capacity(entities.len());
        let mut tracked = Vec::new();
        for (index, entity) in entities.into_iter().enumerate() {
            let source = match index.checked_sub(records.queued.len()) {
                None => {
                    if let Some(pos) = records
                        .movements
                        .iter()
                        .position(|candidate| std::ptr::eq(entity, candidate))
                    {
                        RecordSource::Movement(pos)
                    } else {
                        RecordSource::Queued(index)
                    }
                }
                Some(index) => {
                    let index = records
                        .movements
                        .get(index)
                        .is_some_and(|candidate| std::ptr::eq(entity, candidate))
                        .then_some(index)
                        .or_else(|| {
                            records
                                .movements
                                .iter()
                                .position(|candidate| std::ptr::eq(entity, candidate))
                        })
                        .unwrap_or_else(|| records.movements.len().saturating_sub(1));
                    RecordSource::Movement(index)
                }
            };
            sent.push(source);
            if entity.operation.is_some() || entity.chunk.is_some() || entity.ch2.is_some() {
                tracked.push(identify(source));
            }
        }
        self.unreliable.drain(..unreliable_count);
        if reliable_count != 0 || !tracked.is_empty() || fracture_count != 0 {
            self.in_flight.push_back(InFlight {
                sequence,
                reliable: self.reliable.drain(..reliable_count).collect(),
                records: tracked,
                fractures,
            });
        }
        Ok(SentFrame {
            sequence,
            records: sent,
        })
    }

    /// Track just the latest owner correction. It supersedes earlier poses.
    pub(crate) fn track_owner_correction(&mut self, sequence: u32) {
        self.owner_correction = Some(sequence);
    }

    /// Interpret one authenticated ACK window. Resolved packets leave flight
    /// once, so a duplicate ACK cannot deliver or retry their records again.
    pub fn acknowledge(&mut self, ack: u32, ack_bits: u64) -> DeliveryReport<T> {
        let mut lost = Vec::new();
        let mut packets = Vec::new();
        let acknowledged = &mut self.acknowledged_fracture_mask;
        self.in_flight.retain_mut(|packet| {
            let Some(arrived) = delivery(packet.sequence, ack, ack_bits) else {
                return true;
            };
            if arrived {
                for &(index, intact) in &packet.fractures {
                    acknowledged[usize::from(index)] = intact;
                }
            } else {
                lost.append(&mut packet.reliable);
            }
            packets.push(PacketDelivery {
                sequence: packet.sequence,
                arrived,
                records: mem::take(&mut packet.records),
            });
            false
        });
        let requeued_reliable = lost.len();
        if requeued_reliable != 0 {
            lost.extend(self.reliable.drain(..));
            lost.sort_unstable_by_key(|(ordinal, _)| *ordinal);
            self.reliable = lost.into();
        }
        let owner_correction = self
            .owner_correction
            .and_then(|seq| delivery(seq, ack, ack_bits).map(|arrived| (seq, arrived)));
        if owner_correction.is_some() {
            self.owner_correction = None;
        }
        DeliveryReport {
            requeued_reliable,
            owner_correction,
            packets,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bits::BitReader;
    use crate::game_messages::read_channel;
    use crate::jam_codec::Schemas;
    use crate::world::{MAX_ENTITY_RECORDS, MAX_PAYLOAD, Movement, Operation};

    const MESSAGE: [u8; 2] = [1, 2];

    fn frame_records<'a>(
        queued: &'a [EntityUpdate],
        movements: &'a [EntityUpdate],
    ) -> FrameRecords<'a> {
        FrameRecords {
            tick: 5000,
            queued,
            movements,
            owner_correction: false,
            priority_movements: 0,
            reliable_only: false,
        }
    }

    fn destroy(id: u32) -> EntityUpdate {
        EntityUpdate {
            entity: 0x8000_0000 | id,
            operation: Some(Operation::Destroy),
            ..EntityUpdate::default()
        }
    }

    #[test]
    fn fracture_updates_follow_the_acknowledged_absolute_mask() {
        let schemas =
            Schemas::from_json(r#"{"C77F6403":{"20301":[],"20302":[],"20311":[]}}"#).unwrap();
        let transmit = |egress: &mut GameEgress<()>, sequence| {
            let mut rows = Vec::new();
            egress
                .send_frame(
                    frame_records(&[], &[]),
                    |_| 4999,
                    |_| (),
                    |data| {
                        let mut reader = BitReader::new(&data);
                        assert_eq!(reader.var_a().unwrap(), 5000);
                        read_channel(&mut reader, &schemas).unwrap();
                        assert_eq!(reader.var_a().unwrap(), 4999);
                        assert_eq!(reader.bits(6).unwrap(), 0b10_0000);
                        while reader.bit().unwrap() {
                            rows.push((
                                reader.bits(8).unwrap() as u8,
                                reader.bits(8).unwrap() as u8,
                            ));
                        }
                        assert_eq!(reader.bits(7).unwrap(), 0);
                        Ok::<_, ()>(sequence)
                    },
                )
                .unwrap();
            rows
        };
        let mut mask = [u8::MAX; 256];
        mask[..2].copy_from_slice(&[0x7f, 0x02]);
        let mut peer = GameEgress::default();
        peer.set_map_fracture_mask(mask);
        assert!(
            peer.send_frame(
                frame_records(&[], &[]),
                |_| 4999,
                |_| (),
                |_| Err::<u32, _>(())
            )
            .is_err()
        );
        assert_eq!(transmit(&mut peer, 1), [(0, 0x7f), (1, 0x02)]);
        assert!(transmit(&mut peer, 2).is_empty());
        peer.acknowledge(3, 1); // Packet 2 arrived and packet 1 was lost.
        assert_eq!(transmit(&mut peer, 3), [(0, 0x7f), (1, 0x02)]);
        peer.acknowledge(4, 1);
        mask[1] = 0;
        peer.set_map_fracture_mask(mask);
        assert_eq!(transmit(&mut peer, 4), [(1, 0)]);
        let mut late_join = GameEgress::default();
        late_join.set_map_fracture_mask(mask);
        assert_eq!(transmit(&mut late_join, 1), [(0, 0x7f), (1, 0)]);
    }

    #[test]
    fn transport_failure_retains_message_and_record_candidates() {
        let mut egress = GameEgress::default();
        let reliable = EncodedMessage::from_bytes(MESSAGE.to_vec());
        let original = reliable.as_bytes().as_ptr();
        egress.queue_reliable(reliable).unwrap();
        egress.queue_unreliable(EncodedMessage::from_bytes(MESSAGE.to_vec()));
        let queued = [destroy(1)];
        let mut sequence = 0;
        let mut attempted = None;
        let failed = egress.send_frame(
            frame_records(&queued, &[]),
            |_| 77,
            |_| panic!("a failed send must not associate records"),
            |payload| {
                attempted = Some(payload);
                sequence += 1;
                Err(std::io::ErrorKind::WouldBlock)
            },
        );
        assert!(matches!(
            failed,
            Err(SendError::Transport(std::io::ErrorKind::WouldBlock))
        ));
        assert!(egress.in_flight.is_empty());
        assert_eq!(egress.reliable[0].1.as_bytes().as_ptr(), original);
        assert_eq!(egress.unreliable.len(), 1);

        let sent = egress
            .send_frame(
                frame_records(&queued, &[]),
                |_| 77,
                |source| source,
                |payload| {
                    assert_eq!(Some(payload), attempted);
                    Ok::<_, std::io::ErrorKind>(sequence)
                },
            )
            .unwrap();
        assert_eq!(sent.sequence, 1);
        assert_eq!(sent.records, [RecordSource::Queued(0)]);
        assert!(egress.reliable.is_empty());
        assert!(egress.unreliable.is_empty());
        assert_eq!(
            egress.in_flight[0].reliable[0].1.as_bytes().as_ptr(),
            original
        );
    }

    #[test]
    fn loss_requeues_reliable_bytes_once_and_ownership_waits_for_the_prefix() {
        #[derive(Debug, Eq, PartialEq)]
        struct Token(u32);

        let mut egress = GameEgress::default();
        let first = EncodedMessage::from_bytes(MESSAGE.to_vec());
        let original = first.as_bytes().as_ptr();
        assert_eq!(egress.queue_reliable(first).unwrap(), 0);
        egress.queue_unreliable(EncodedMessage::from_bytes(MESSAGE.to_vec()));
        egress
            .send_frame(
                frame_records(&[destroy(1)], &[]),
                |_| 0,
                |_| Token(1),
                |_| Ok::<_, ()>(10),
            )
            .unwrap();
        let ownership = egress
            .queue_reliable(EncodedMessage::from_bytes(MESSAGE.to_vec()))
            .unwrap();
        assert_eq!(ownership, 1);
        egress
            .send_frame(
                frame_records(&[destroy(2)], &[]),
                |_| 0,
                |_| Token(2),
                |_| Ok::<_, ()>(11),
            )
            .unwrap();
        assert_eq!(
            egress
                .queue_reliable(EncodedMessage::from_bytes(MESSAGE.to_vec()))
                .unwrap(),
            2
        );

        let report = egress.acknowledge(12, 1);
        assert_eq!(report.requeued_reliable, 1);
        assert_eq!(
            report.packets,
            [
                PacketDelivery {
                    sequence: 10,
                    arrived: false,
                    records: vec![Token(1)]
                },
                PacketDelivery {
                    sequence: 11,
                    arrived: true,
                    records: vec![Token(2)]
                },
            ]
        );
        assert_eq!(egress.oldest_pending_reliable(), 0);
        assert!(!egress.delivered_through(ownership));
        assert_eq!(egress.reliable[0].1.as_bytes().as_ptr(), original);
        assert!(egress.unreliable.is_empty());
        assert!(egress.acknowledge(12, 1).packets.is_empty());
        assert_eq!(egress.reliable.len(), 2);

        let schemas = Schemas::from_json(r#"{"A7FBBD0C":{"21602":[]}}"#).unwrap();
        egress
            .send_frame(
                frame_records(&[], &[]),
                |_| 0,
                |_| unreachable!(),
                |payload| {
                    let mut reader = BitReader::new(&payload);
                    assert_eq!(reader.var_a().unwrap(), 5000);
                    let channel = read_channel(&mut reader, &schemas).unwrap();
                    assert!(channel.unreliable.is_empty());
                    assert_eq!(
                        channel
                            .reliable
                            .iter()
                            .map(|message| message.sequence)
                            .collect::<Vec<_>>(),
                        [0, 2]
                    );
                    Ok::<_, ()>(12)
                },
            )
            .unwrap();
        assert!(!egress.delivered_through(ownership));
        assert!(egress.acknowledge(12, 1).packets.is_empty());
        assert_eq!(egress.acknowledge(13, 1).packets[0].sequence, 12);
        assert!(egress.delivered_through(ownership));
        assert_eq!(egress.oldest_pending_reliable(), 3);
    }

    #[test]
    fn reports_acknowledgements_in_send_order_across_packet_rollover() {
        let mut egress = GameEgress::default();
        for sequence in [u32::MAX - 1, u32::MAX, 0] {
            egress
                .send_frame(
                    frame_records(&[destroy(1)], &[]),
                    |_| 0,
                    |_| sequence,
                    |_| Ok::<_, ()>(sequence),
                )
                .unwrap();
        }
        assert!(egress.acknowledge(u32::MAX - 1, 1).packets.is_empty());
        let report = egress.acknowledge(1, 0b101);
        assert_eq!(report.requeued_reliable, 0);
        assert_eq!(
            report.packets,
            [
                PacketDelivery {
                    sequence: u32::MAX - 1,
                    arrived: true,
                    records: vec![u32::MAX - 1]
                },
                PacketDelivery {
                    sequence: u32::MAX,
                    arrived: false,
                    records: vec![u32::MAX]
                },
                PacketDelivery {
                    sequence: 0,
                    arrived: true,
                    records: vec![0]
                },
            ]
        );
        assert!(egress.acknowledge(1, 0b101).packets.is_empty());
    }

    #[test]
    fn an_unsendable_oldest_reliable_never_reaches_transport() {
        let mut egress = GameEgress::<()>::default();
        egress
            .queue_reliable(EncodedMessage::from_bytes(vec![0; MAX_PAYLOAD]))
            .unwrap();
        egress.queue_unreliable(EncodedMessage::from_bytes(MESSAGE.to_vec()));
        let result = egress.send_frame(
            frame_records(&[destroy(1)], &[]),
            |_| 0,
            |_| panic!("invalid frame cannot associate records"),
            |_| -> Result<u32, ()> { panic!("invalid frame cannot reach transport") },
        );
        assert!(matches!(
            result,
            Err(SendError::Select(WorldError::ReliableMessageDoesNotFit))
        ));
        assert_eq!(egress.reliable.len(), 1);
        assert_eq!(egress.unreliable.len(), 1);
        assert!(egress.in_flight.is_empty());
    }

    #[test]
    fn reliable_only_fits_the_message_prefix_and_leaves_other_candidates() {
        let mut egress = GameEgress::<RecordSource>::default();
        for _ in 0..2 {
            egress
                .queue_reliable(EncodedMessage::from_bytes(vec![0; MAX_PAYLOAD * 3 / 4]))
                .unwrap();
        }
        egress.queue_unreliable(EncodedMessage::from_bytes(MESSAGE.to_vec()));
        let queued = [destroy(1)];
        let records = FrameRecords {
            reliable_only: true,
            ..frame_records(&queued, &[])
        };
        let send = |sequence| {
            move |payload: Vec<u8>| {
                assert!(payload.len() <= MAX_PAYLOAD);
                Ok::<_, ()>(sequence)
            }
        };
        let sent = egress
            .send_frame(records, |_| 0, |_| unreachable!(), send(1))
            .unwrap();
        assert!(sent.records.is_empty());
        assert_eq!(egress.reliable.len(), 1);
        assert_eq!(egress.unreliable.len(), 1);
        assert_eq!(egress.in_flight[0].reliable[0].0, 0);
        let sent = egress
            .send_frame(frame_records(&queued, &[]), |_| 0, |source| source, send(2))
            .unwrap();
        assert_eq!(sent.records, [RecordSource::Queued(0)]);
        assert_eq!(egress.in_flight[1].reliable[0].0, 1);
        assert!(egress.unreliable.is_empty());
    }

    #[test]
    fn records_actual_correction_selection_but_only_tracks_acknowledgeable_records() {
        let mut egress = GameEgress::default();
        let mut queued: Vec<_> = (1..MAX_ENTITY_RECORDS as u32)
            .map(|id| EntityUpdate {
                entity: 0x8000_0000 | id,
                ..EntityUpdate::default()
            })
            .collect();
        queued[0] = destroy(1);
        let movements = [
            EntityUpdate {
                entity: 0x8000_0080,
                movement: Some(Movement::default()),
                ..EntityUpdate::default()
            },
            EntityUpdate {
                entity: 0xa000_0100,
                movement: Some(Movement::default()),
                ..EntityUpdate::default()
            },
        ];
        let sent = egress
            .send_frame(
                FrameRecords {
                    owner_correction: true,
                    ..frame_records(&queued, &movements)
                },
                |records| {
                    u32::from(
                        records
                            .last()
                            .is_some_and(|record| record.entity == movements[1].entity),
                    )
                },
                |source| source,
                |payload| {
                    let mut reader = BitReader::new(&payload);
                    assert_eq!(reader.var_a().unwrap(), 5000);
                    assert!(!reader.bit().unwrap());
                    assert_eq!(reader.var_a().unwrap(), 1);
                    Ok::<_, ()>(7)
                },
            )
            .unwrap();
        assert_eq!(sent.records.len(), MAX_ENTITY_RECORDS);
        assert_eq!(
            sent.records[..queued.len()],
            (0..queued.len())
                .map(RecordSource::Queued)
                .collect::<Vec<_>>()
        );
        assert_eq!(sent.records[queued.len()], RecordSource::Movement(1));
        let report = egress.acknowledge(8, 1);
        assert_eq!(report.packets[0].records, [RecordSource::Queued(0)]);
    }

    #[test]
    fn reliable_ordinals_cannot_wrap() {
        let mut egress = GameEgress::<()> {
            next_reliable: u64::from(u32::MAX),
            ..GameEgress::default()
        };
        assert_eq!(
            egress.queue_reliable(EncodedMessage::from_bytes(MESSAGE.to_vec())),
            Ok(u32::MAX)
        );
        assert_eq!(
            egress.queue_reliable(EncodedMessage::from_bytes(MESSAGE.to_vec())),
            Err(OrdinalExhausted)
        );
        assert_eq!(egress.reliable.len(), 1);
    }

    #[test]
    fn synthetic_two_peer_delivery_readback_contract() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/peer-delivery-readback-v1.json"
        ))
        .expect("parse peer-delivery-readback-v1.json");
        let spawn_tick = fixture["spawn_tick"].as_u64().unwrap() as u32;
        let delta_tick = fixture["delta_tick"].as_u64().unwrap() as u32;
        let resend_tick = fixture["resend_tick"].as_u64().unwrap() as u32;
        let old_gen = fixture["old_generation"].as_u64().unwrap();
        let new_gen = fixture["new_generation"].as_u64().unwrap();
        let peer_a_drops: Vec<bool> =
            serde_json::from_value(fixture["peer_a_drop_frames"].clone()).unwrap();
        let peer_b_drops: Vec<bool> =
            serde_json::from_value(fixture["peer_b_drop_frames"].clone()).unwrap();
        let expected = &fixture["expected"];

        let schemas =
            Schemas::from_json(r#"{"C77F6403":{"20301":[],"20302":[],"20311":[]}}"#).unwrap();
        let decode_packet = |bytes: &[u8]| -> (u32, Vec<u32>) {
            let mut reader = BitReader::new(bytes);
            let tick = reader.var_a().unwrap();
            let msgs = read_channel(&mut reader, &schemas)
                .unwrap()
                .reliable
                .into_iter()
                .map(|m| m.message.id)
                .collect();
            (tick, msgs)
        };

        let mut peer_a: GameEgress<u64> = GameEgress::default();
        let mut peer_b: GameEgress<u64> = GameEgress::default();

        let spawn_msg_id = 20300 + old_gen as u32;
        let delta_msg_id = 20310 + old_gen as u32;
        let late_msg_id = 20300 + new_gen as u32;

        // Frame 0: spawn reliable message + spawn entity record on both peers.
        let spawn_msg =
            crate::game_messages::encode(&schemas, spawn_msg_id, &Default::default()).unwrap();
        peer_a.queue_reliable(spawn_msg.clone()).unwrap();
        peer_b.queue_reliable(spawn_msg).unwrap();
        let spawn_queued = [EntityUpdate {
            entity: 0x8000_0001,
            operation: Some(Operation::Destroy),
            ..EntityUpdate::default()
        }];

        let send_step = |peer: &mut GameEgress<u64>,
                         seq: u32,
                         tick: u32,
                         queued: &[EntityUpdate],
                         dropped: bool|
         -> Option<(u32, Vec<u32>)> {
            let mut wire_bytes = Vec::new();
            peer.send_frame(
                FrameRecords {
                    tick,
                    ..frame_records(queued, &[])
                },
                |_| tick - 1,
                |_| old_gen,
                |payload| {
                    wire_bytes = payload;
                    Ok::<_, ()>(seq)
                },
            )
            .unwrap();
            (!dropped).then(|| decode_packet(&wire_bytes))
        };

        let a0 = send_step(&mut peer_a, 1, spawn_tick, &spawn_queued, peer_a_drops[0]).unwrap();
        let b0 = send_step(&mut peer_b, 1, spawn_tick, &spawn_queued, peer_b_drops[0]).unwrap();
        assert_eq!(a0.0, spawn_tick);
        assert_eq!(b0.0, spawn_tick);
        assert_eq!(a0.1, vec![spawn_msg_id]);
        assert_eq!(b0.1, vec![spawn_msg_id]);
        // Ack frame 0 (seq 1) on both peers.
        assert_eq!(peer_a.acknowledge(2, 1).packets.len(), 1);
        assert_eq!(peer_b.acknowledge(2, 1).packets.len(), 1);

        // Frame 1: delta reliable message; peer A drops packet 2, peer B receives packet 2.
        let delta_msg =
            crate::game_messages::encode(&schemas, delta_msg_id, &Default::default()).unwrap();
        peer_a.queue_reliable(delta_msg.clone()).unwrap();
        peer_b.queue_reliable(delta_msg).unwrap();
        let a1 = send_step(&mut peer_a, 2, delta_tick, &[], peer_a_drops[1]);
        let b1 = send_step(&mut peer_b, 2, delta_tick, &[], peer_b_drops[1]);
        assert!(a1.is_none(), "peer A dropped frame 1");
        assert_eq!(b1.as_ref().unwrap().1, vec![delta_msg_id]);
        assert_eq!(
            a0.0 < delta_tick,
            expected["peer_a_spawn_before_delta"].as_bool().unwrap()
        );
        assert_eq!(
            b0.0 < b1.as_ref().unwrap().0,
            expected["peer_b_spawn_before_delta"].as_bool().unwrap()
        );

        // Peer B acks packet 2 (ack=3, bit 0 -> seq 2 arrived);
        // Peer A reports packet 2 lost (ack=4, bit 0 -> seq 3 arrived, seq 2 lost).
        let rep_b = peer_b.acknowledge(3, 1);
        assert_eq!(rep_b.requeued_reliable, 0);
        let rep_a = peer_a.acknowledge(4, 1);
        assert_eq!(rep_a.requeued_reliable, 1);
        assert_eq!(
            rep_a.requeued_reliable > 0 && rep_b.requeued_reliable == 0,
            expected["only_peer_a_requires_resend"].as_bool().unwrap()
        );

        // Frame 2: only peer A resends delta_msg; peer B has nothing to resend.
        let a2 = send_step(&mut peer_a, 3, resend_tick, &[], peer_a_drops[2]).unwrap();
        let b2 = send_step(&mut peer_b, 3, resend_tick, &[], peer_b_drops[2]).unwrap();
        assert_eq!(a2.1, vec![delta_msg_id]);
        assert!(b2.1.is_empty());

        // Ack packet 3, then send a duplicate ACK on peer A -> triggers no new retries or packet reports.
        assert_eq!(peer_a.acknowledge(4, 1).packets.len(), 1);
        let dup_ack = peer_a.acknowledge(4, 1);
        assert_eq!(
            dup_ack.requeued_reliable,
            expected["duplicate_ack_requeued_reliable"]
                .as_u64()
                .unwrap() as usize
        );
        assert_eq!(
            dup_ack.packets.len(),
            expected["duplicate_ack_packet_count"].as_u64().unwrap() as usize
        );

        // Late joiner observes only the current generation, and stale ACKs do not resurrect old_gen.
        let mut peer_late: GameEgress<u64> = GameEgress::default();
        peer_late
            .queue_reliable(
                crate::game_messages::encode(&schemas, late_msg_id, &Default::default()).unwrap(),
            )
            .unwrap();
        let mut late_bytes = Vec::new();
        peer_late
            .send_frame(
                frame_records(&[], &[]),
                |_| resend_tick,
                |_| new_gen,
                |payload| {
                    late_bytes = payload;
                    Ok::<_, ()>(1)
                },
            )
            .unwrap();
        let (_, late_msgs) = decode_packet(&late_bytes);
        assert_eq!(
            u64::from(late_msgs[0] - 20300),
            expected["late_join_sees_only_current_generation"]
                .as_u64()
                .unwrap()
        );
    }
}
