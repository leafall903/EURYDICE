//! The JAM message channel at the start of a 1.74 world-frame payload.

use std::{error::Error, fmt};

use crate::bits::{BitError, BitReader, BitWriter};
use crate::jam_codec::{CodecError, Fields, Schemas};

pub const MAX_PER_KIND: usize = 15;

// Wire index order. Each pair is the protocol CRC and first message ID.
pub const PROTOCOLS: [(u32, u32); 11] = [
    (0xc77f_6403, 20300), // ClientInInstance
    (0xa7fb_bd0c, 21600), // ClientOutInstance
    (0x8f89_e0df, 25000), // ClientInCombat
    (0x82a2_f991, 27500), // ClientInVoice
    (0x9f0a_9f88, 25800), // ClientInStats
    (0xa938_5a52, 30700), // ClientOutCheats
    (0x398e_145e, 42900),
    (0x741e_c7b2, 42800),
    (0x716a_d5d9, 22300), // ClientOutPvP
    (0x145c_e2da, 25700), // ClientOutStats
    (0xcf04_3764, 42700), // ClientOutSpectate
];

#[derive(Debug)]
pub enum ChannelError {
    Bit(BitError),
    Codec(CodecError),
    TooManyMessages,
    UnknownMessage(u32),
    UnknownProtocol(u8),
    TruncatedSequence,
    TruncatedMessageHeader,
}

impl fmt::Display for ChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bit(error) => error.fmt(f),
            Self::Codec(error) => error.fmt(f),
            Self::TooManyMessages => write!(f, "at most {MAX_PER_KIND} messages of each kind"),
            Self::UnknownMessage(id) => write!(f, "message {id} is not on the game link"),
            Self::UnknownProtocol(index) => write!(f, "unknown game protocol index {index}"),
            Self::TruncatedSequence => f.write_str("reliable sequence past end of game channel"),
            Self::TruncatedMessageHeader => f.write_str("message header past end of game channel"),
        }
    }
}

impl Error for ChannelError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Bit(error) => Some(error),
            Self::Codec(error) => Some(error),
            _ => None,
        }
    }
}

impl From<BitError> for ChannelError {
    fn from(error: BitError) -> Self {
        Self::Bit(error)
    }
}

impl From<CodecError> for ChannelError {
    fn from(error: CodecError) -> Self {
        Self::Codec(error)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub id: u32,
    pub fields: Fields,
}

#[derive(Debug, PartialEq)]
pub struct ReliableMessage {
    pub sequence: u32,
    pub message: Message,
}

#[derive(Debug, Default, PartialEq)]
pub struct Channel {
    pub reliable: Vec<ReliableMessage>,
    pub unreliable: Vec<Message>,
}

/// An encoded game-link message carrying its exact wire bit length.
///
/// Scalar fields and subsequent message headers align to a byte boundary,
/// while the channel ends immediately after the final message's last bit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedMessage {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl EncodedMessage {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let bit_len = bytes.len() * 8;
        Self { bytes, bit_len }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn bit_len(&self) -> usize {
        self.bit_len
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Resolve the wire index, CRC and offset. The highest eligible base wins
/// where protocol ID ranges overlap.
pub fn locate(id: u32) -> Result<(u8, u32, u8), ChannelError> {
    let (index, &(crc, first)) = PROTOCOLS
        .iter()
        .enumerate()
        .filter(|(_, protocol)| (protocol.1..protocol.1 + 256).contains(&id))
        .max_by_key(|(_, protocol)| protocol.1)
        .ok_or(ChannelError::UnknownMessage(id))?;
    Ok((index as u8, crc, (id - first) as u8))
}

/// Encode a game message without the channel envelope or reliable sequence.
pub fn encode(schemas: &Schemas, id: u32, fields: &Fields) -> Result<EncodedMessage, ChannelError> {
    let (index, crc, offset) = locate(id)?;
    let (body, body_bits) = schemas.encode_bits(crc, id, fields)?;
    let mut bytes = Vec::with_capacity(2 + body.len());
    bytes.extend([index, offset]);
    bytes.extend(body);
    Ok(EncodedMessage {
        bytes,
        bit_len: 16 + body_bits,
    })
}

/// Write pre-encoded messages in caller order. Reliable sequences are assigned
/// by the caller, and loss recovery belongs to the session.
pub fn write_channel(
    bits: &mut BitWriter,
    reliable: &[(u32, EncodedMessage)],
    unreliable: &[EncodedMessage],
) -> Result<(), ChannelError> {
    if reliable.is_empty() && unreliable.is_empty() {
        bits.bit(false);
        return Ok(());
    }
    if reliable.len() > MAX_PER_KIND || unreliable.len() > MAX_PER_KIND {
        return Err(ChannelError::TooManyMessages);
    }
    bits.bit(true);
    bits.bits(reliable.len() as u64, 4)?;
    bits.bits(unreliable.len() as u64, 4)?;
    bits.align();
    let total = reliable.len() + unreliable.len();
    let mut written = 0;
    for (sequence, message) in reliable {
        written += 1;
        bits.raw(&sequence.to_le_bytes());
        if written == total {
            bits.raw_bits(message.as_bytes(), message.bit_len())?;
        } else {
            bits.raw(message.as_bytes());
        }
    }
    for message in unreliable {
        written += 1;
        if written == total {
            bits.raw_bits(message.as_bytes(), message.bit_len())?;
        } else {
            bits.raw(message.as_bytes());
        }
    }
    Ok(())
}

/// Decode the channel and leave the reader at the next field in the frame.
/// A set presence bit with both counts zero ends immediately after the counts.
pub fn read_channel(
    reader: &mut BitReader<'_>,
    schemas: &Schemas,
) -> Result<Channel, ChannelError> {
    if !reader.bit()? {
        return Ok(Channel::default());
    }
    let reliable_count = reader.bits(4)? as usize;
    let unreliable_count = reader.bits(4)? as usize;
    if reliable_count == 0 && unreliable_count == 0 {
        return Ok(Channel::default());
    }

    reader.align();
    let data = reader
        .aligned_bytes_up_to_limit()
        .ok_or(ChannelError::TruncatedMessageHeader)?;
    let mut channel = Channel {
        reliable: Vec::with_capacity(reliable_count),
        unreliable: Vec::with_capacity(unreliable_count),
    };
    let mut position = 0;
    let mut end_bit = 0;
    for _ in 0..reliable_count {
        let sequence = data
            .get(position..position + 4)
            .ok_or(ChannelError::TruncatedSequence)?;
        let sequence = u32::from_le_bytes([sequence[0], sequence[1], sequence[2], sequence[3]]);
        let (message, end) = read_message_bit_end(schemas, data, position + 4)?;
        channel.reliable.push(ReliableMessage { sequence, message });
        end_bit = end;
        position = end.div_ceil(8);
    }
    for _ in 0..unreliable_count {
        let (message, end) = read_message_bit_end(schemas, data, position)?;
        channel.unreliable.push(message);
        end_bit = end;
        position = end.div_ceil(8);
    }
    reader.advance(end_bit)?;
    Ok(channel)
}

fn read_message_bit_end(
    schemas: &Schemas,
    data: &[u8],
    position: usize,
) -> Result<(Message, usize), ChannelError> {
    let header = data
        .get(position..position + 2)
        .ok_or(ChannelError::TruncatedMessageHeader)?;
    let index = header[0];
    let &(crc, first) = PROTOCOLS
        .get(usize::from(index))
        .ok_or(ChannelError::UnknownProtocol(index))?;
    let id = first + u32::from(header[1]);
    let (fields, end) = schemas.read_bit_end(crc, id, data, position + 2)?;
    Ok((Message { id, fields }, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jam_codec::Value;

    fn fixture_schemas() -> Schemas {
        // Small field layouts from the 1.74 schema used by the golden channel.
        Schemas::from_json(
            r#"{
                "C77F6403": {
                    "20320": [
                        {"type":12,"off":120,"size":40,"count":0,"array":false},
                        {"type":0,"off":160,"size":1,"count":0,"array":false}
                    ],
                    "20322": [{"type":9,"off":120,"size":8,"count":0,"array":false}]
                },
                "A7FBBD0C": {"21602":[]}
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn preserves_mixed_channel_and_next_field() {
        // Python ow174.game.messages encoded this from the same values.
        let golden = [
            0x25, 0x00, 0x98, 0xba, 0xdc, 0xfe, 0x00, 0x14, b'O', b'R', b'P', b'H', b'E', b'U',
            b'S', 0x00, 0x01, 0x99, 0xba, 0xdc, 0xfe, 0x01, 0x02, 0x00, 0x16, 0xf9, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0x2b,
        ];
        let schemas = fixture_schemas();
        let title = Fields::from([
            (0x78, Value::String("ORPHEUS".into())),
            (0xa0, Value::Bool(true)),
        ]);
        let empty = Fields::new();
        let value = Fields::from([(0x78, Value::Signed(-7))]);
        let mut bits = BitWriter::new();
        write_channel(
            &mut bits,
            &[
                (0xfedc_ba98, encode(&schemas, 20320, &title).unwrap()),
                (0xfedc_ba99, encode(&schemas, 21602, &empty).unwrap()),
            ],
            &[encode(&schemas, 20322, &value).unwrap()],
        )
        .unwrap();
        bits.bits(0x2b, 6).unwrap();
        assert_eq!(bits.as_bytes(), golden);

        let mut reader = BitReader::with_range(&golden, 0, 270).unwrap();
        assert_eq!(
            read_channel(&mut reader, &schemas).unwrap(),
            Channel {
                reliable: vec![
                    ReliableMessage {
                        sequence: 0xfedc_ba98,
                        message: Message {
                            id: 20320,
                            fields: title
                        },
                    },
                    ReliableMessage {
                        sequence: 0xfedc_ba99,
                        message: Message {
                            id: 21602,
                            fields: empty
                        },
                    },
                ],
                unreliable: vec![Message {
                    id: 20322,
                    fields: value
                }],
            }
        );
        assert_eq!(reader.position(), 264);
        assert_eq!(reader.bits(6).unwrap(), 0x2b);
        assert_eq!(reader.left(), 0);
    }

    #[test]
    fn empty_forms_do_not_align_the_next_field() {
        let schemas = fixture_schemas();
        let mut bits = BitWriter::new();
        write_channel(&mut bits, &[], &[]).unwrap();
        bits.bits(0x16, 5).unwrap();
        assert_eq!(bits.as_bytes(), &[0x2c]);

        for (bytes, end) in [(&[0x2c][..], 1), (&[0x01, 0x2c][..], 9)] {
            let mut reader = BitReader::with_range(bytes, 0, end + 5).unwrap();
            assert_eq!(
                read_channel(&mut reader, &schemas).unwrap(),
                Channel::default()
            );
            assert_eq!(reader.position(), end);
            assert_eq!(reader.bits(5).unwrap(), 0x16);
        }
    }

    #[test]
    fn message_mapping_prefers_the_highest_eligible_base() {
        assert_eq!(locate(25800).unwrap(), (4, 0x9f0a_9f88, 0));
        assert_eq!(locate(42900).unwrap(), (6, 0x398e_145e, 0));
        assert_eq!(locate(42955).unwrap(), (6, 0x398e_145e, 55));
        assert_eq!(locate(20555).unwrap(), (0, 0xc77f_6403, 255));
        assert!(matches!(
            locate(20556),
            Err(ChannelError::UnknownMessage(20556))
        ));
    }

    #[test]
    fn preserves_bool_ending_channel_bit_boundaries() {
        let schemas = fixture_schemas();
        let title = Fields::from([(0x78, Value::String("A".into())), (0xa0, Value::Bool(true))]);
        let encoded = encode(&schemas, 20320, &title).unwrap();
        assert_eq!(encoded.as_bytes(), &[0, 20, b'A', 0, 1]);
        // 2-byte header + 2-byte C string "A\0" + 1 trailing Bool bit = 33 bits.
        assert_eq!(encoded.bit_len(), 33);

        // Final reliable message ends mid-byte: following bits resume immediately.
        let mut bits = BitWriter::new();
        write_channel(&mut bits, &[(7, encoded.clone())], &[]).unwrap();
        assert_eq!(bits.bit_len(), 16 + 32 + 33);
        bits.bits(0x2b, 6).unwrap();
        assert_eq!(bits.bit_len(), 87);

        let mut reader = BitReader::with_range(bits.as_bytes(), 0, bits.bit_len()).unwrap();
        let channel = read_channel(&mut reader, &schemas).unwrap();
        assert_eq!(channel.reliable.len(), 1);
        assert_eq!(channel.reliable[0].message.fields, title);
        assert_eq!(reader.position(), 81);
        assert_eq!(reader.bits(6).unwrap(), 0x2b);
        assert_eq!(reader.left(), 0);

        // Final unreliable message ends mid-byte as well.
        let mut bits = BitWriter::new();
        write_channel(&mut bits, &[], std::slice::from_ref(&encoded)).unwrap();
        assert_eq!(bits.bit_len(), 16 + 33);
        bits.bits(0x19, 5).unwrap();
        let mut reader = BitReader::with_range(bits.as_bytes(), 0, bits.bit_len()).unwrap();
        let channel = read_channel(&mut reader, &schemas).unwrap();
        assert_eq!(channel.unreliable.len(), 1);
        assert_eq!(channel.unreliable[0].fields, title);
        assert_eq!(reader.position(), 49);
        assert_eq!(reader.bits(5).unwrap(), 0x19);
        assert_eq!(reader.left(), 0);

        // Two consecutive Bool-ending messages: the first aligns to the next byte
        // for the second message's header, and the second resumes at its final bit.
        let second = Fields::from([
            (0x78, Value::String("B".into())),
            (0xa0, Value::Bool(false)),
        ]);
        let encoded_second = encode(&schemas, 20320, &second).unwrap();
        let mut bits = BitWriter::new();
        write_channel(
            &mut bits,
            &[(1, encoded)],
            std::slice::from_ref(&encoded_second),
        )
        .unwrap();
        assert_eq!(bits.bit_len(), 16 + 32 + 40 + 33);
        bits.bits(0x3a, 6).unwrap();
        let mut reader = BitReader::with_range(bits.as_bytes(), 0, bits.bit_len()).unwrap();
        let channel = read_channel(&mut reader, &schemas).unwrap();
        assert_eq!(channel.reliable[0].message.fields, title);
        assert_eq!(channel.unreliable[0].fields, second);
        assert_eq!(reader.position(), 121);
        assert_eq!(reader.bits(6).unwrap(), 0x3a);
        assert_eq!(reader.left(), 0);
    }

    #[test]
    fn bool_channel_tail_peeks_preserve_commands_and_bounded_alignment() {
        use crate::commands::{InputError, read_commands};
        let case = tail_case();
        let schemas = fixture_schemas();
        let input = &case.input;
        let expected = &case.expected;
        let mut tail = input.command_record(input.command_bits);
        tail.bits(input.two_bit_marker, 2).unwrap();
        let mut packet = BitWriter::new();
        packet
            .raw_bits(&input.mixed_channel, input.mixed_bits)
            .unwrap();
        packet.append(&tail);
        let limit = packet.bit_len();
        packet.bit(true); // Outside the bounded view, in its final storage byte.
        packet.bits(input.next_byte, 8).unwrap();
        let view = |end| BitReader::with_range(packet.as_bytes(), 0, end).unwrap();
        let mut reader = view(limit);
        let channel = read_channel(&mut reader, &schemas).unwrap();
        assert_eq!(channel.reliable[0].message.fields[&0xa0], Value::Bool(true));
        assert_eq!(channel.unreliable[0].fields[&0xa0], Value::Bool(false));
        assert_eq!(reader.position(), input.mixed_bits);
        let peek = reader.rest();
        assert_eq!(peek, tail.as_bytes());
        assert_eq!(reader.rest(), peek);
        assert_eq!(reader.position(), input.mixed_bits);
        let mut consuming = reader;
        assert_eq!(consuming.raw_bits(tail.bit_len()).unwrap(), peek);
        assert_eq!(consuming.position(), limit);
        let commands = read_commands(&mut reader).unwrap();
        assert_eq!(
            commands.iter().map(|cmd| cmd.frame).collect::<Vec<_>>(),
            expected.frames
        );
        assert_eq!(reader.position(), expected.command_end);
        assert_eq!(reader.rest(), [input.two_bit_marker as u8]);
        assert_eq!(
            reader.advance(3),
            Err(BitError::EndOfStream {
                requested: 3,
                remaining: 2
            })
        );
        assert_eq!(reader.position(), expected.command_end);
        reader.align();
        assert_eq!(reader.position(), limit);
        assert!(reader.bit().is_err());

        let mut full = view(packet.bit_len());
        full.advance(expected.command_end).unwrap();
        assert_eq!(full.bits(2).unwrap(), input.two_bit_marker);
        full.align();
        assert_eq!(full.position(), expected.aligned_position);
        assert_eq!(full.bits(8).unwrap(), input.next_byte);
        assert_eq!(full.left(), 0);

        // The same backing bytes cannot complete a field outside the view.
        let mut short = view(input.mixed_bits - 1);
        assert!(matches!(
            read_channel(&mut short, &schemas),
            Err(ChannelError::Codec(_))
        ));
        let mut short = view(expected.command_end - 1);
        read_channel(&mut short, &schemas).unwrap();
        assert_eq!(
            read_commands(&mut short),
            Err(InputError::RecordLength {
                declared: input.command_bits as u32,
                remaining: input.command_bits - 1,
            })
        );
        assert_eq!(short.position(), input.mixed_bits + 33);
    }

    #[derive(serde::Deserialize)]
    struct TailCase {
        input: TailInput,
        expected: TailExpected,
    }

    #[derive(serde::Deserialize)]
    struct TailInput {
        mixed_channel: Vec<u8>,
        mixed_bits: usize,
        wheel_channel: Vec<u8>,
        command_body: Vec<u8>,
        command_bits: usize,
        two_bit_marker: u64,
        next_byte: u64,
    }

    impl TailInput {
        fn command_record(&self, declared: usize) -> BitWriter {
            let mut record = BitWriter::new();
            record.bit(true);
            record.bits(declared as u64, 32).unwrap();
            record
                .raw_bits(&self.command_body, self.command_bits)
                .unwrap();
            record
        }
    }

    #[derive(serde::Deserialize)]
    struct TailExpected {
        frames: [u32; 2],
        command_end: usize,
        aligned_position: usize,
        wheel_action: String,
        wheel_target: u32,
    }

    fn tail_case() -> TailCase {
        serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/message-command-tail-v1.json"
        ))
        .unwrap()
    }

    #[test]
    fn ingress_keeps_the_wheel_target_and_only_consumes_a_complete_command_window() {
        use crate::commands::InputError;
        use crate::game_ingress::{GameIngress, IngressError};
        use crate::game_parameters::ClientWheelAction;
        let TailCase { input, expected } = tail_case();
        let schemas = Schemas::from_json(
            r#"{"A7FBBD0C":{"21608":[
                {"type":8,"off":120,"size":8,"count":0,"array":false},
                {"type":0,"off":128,"size":1,"count":0,"array":false},
                {"type":14,"off":132,"size":4,"count":0,"array":false,
                 "fields":[{"type":6,"off":0,"size":4,"count":0,"array":false}]}
            ]}}"#,
        )
        .unwrap();
        for declared in [input.command_bits, input.command_bits - 1] {
            let mut packet = BitWriter::new();
            packet.raw(&input.wheel_channel);
            packet.append(&input.command_record(declared));
            let mut seen = Vec::new();
            let result =
                GameIngress::new().receive(&schemas, packet.as_bytes(), |message, frame| {
                    seen.push((ClientWheelAction::read(&message).unwrap(), frame));
                });
            let [(wheel, frame)] = seen.as_slice() else {
                panic!("expected exactly one wheel selection")
            };
            assert_eq!(format!("{:#018x}", wheel.asset()), expected.wheel_action);
            assert!(wheel.confirmed());
            assert_eq!(wheel.target(), Some(expected.wheel_target));
            if declared == input.command_bits {
                assert_eq!(*frame, Some(expected.frames[1]));
                assert_eq!(
                    result
                        .unwrap()
                        .iter()
                        .map(|cmd| cmd.frame)
                        .collect::<Vec<_>>(),
                    expected.frames
                );
            } else {
                assert_eq!(*frame, None);
                assert!(matches!(
                    result,
                    Err(IngressError::Commands(InputError::Truncated))
                ));
            }
        }
    }

    #[test]
    fn rejects_excess_counts_and_malformed_messages() {
        let mut writer = BitWriter::new();
        let overflow = vec![EncodedMessage::from_bytes(Vec::new()); MAX_PER_KIND + 1];
        assert!(matches!(
            write_channel(&mut writer, &[], &overflow),
            Err(ChannelError::TooManyMessages)
        ));
        assert_eq!(writer.bit_len(), 0);

        let schemas = fixture_schemas();
        let mut sequence = BitReader::new(&[0x03, 0, 0, 0]);
        assert!(matches!(
            read_channel(&mut sequence, &schemas),
            Err(ChannelError::TruncatedSequence)
        ));
        let mut header = BitReader::new(&[0x21, 0, 0]);
        assert!(matches!(
            read_channel(&mut header, &schemas),
            Err(ChannelError::TruncatedMessageHeader)
        ));
        let mut index = BitReader::new(&[0x21, 0, 11, 0]);
        assert!(matches!(
            read_channel(&mut index, &schemas),
            Err(ChannelError::UnknownProtocol(11))
        ));
        let mut body = BitReader::new(&[0x21, 0, 0, 20, b'x']);
        assert!(matches!(
            read_channel(&mut body, &schemas),
            Err(ChannelError::Codec(_))
        ));
    }
}
