//! Lobby stream framing. Each payload starts with a protocol index and message offset.

use std::fmt;
use std::io::{self, Write};

use crate::jam_cipher::Jam;

pub const CONTROL_WIRE: u8 = 0;
pub const ANNOUNCE: u8 = 0;
pub const PING: u8 = 3;
pub const CONNECTED: [u8; 2] = [CONTROL_WIRE, 2];
pub const PONG: [u8; 2] = [CONTROL_WIRE, PING];
const LENGTH_BYTES: usize = 3;
const MAX_PAYLOAD_LEN: usize = 0xff_ffff;

/// Write a complete encrypted frame to a lobby stream.
pub fn send_frame(writer: &mut impl Write, cipher: &mut Jam, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_PAYLOAD_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "JAM frame exceeds u24 length",
        ));
    }

    let mut frame = Vec::with_capacity(LENGTH_BYTES + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    frame.extend_from_slice(payload);
    cipher.crypt_in_place(&mut frame);
    writer.write_all(&frame)
}

/// Read the announced protocol CRCs in wire order, starting at wire index one.
pub fn parse_announcement(frame: &[u8]) -> io::Result<Vec<u32>> {
    let truncated = || io::Error::new(io::ErrorKind::UnexpectedEof, "truncated JAM announcement");
    let count = frame.get(2..6).ok_or_else(truncated)?;
    let count = u32::from_le_bytes([count[0], count[1], count[2], count[3]]) as usize;
    let groups = &frame[6..];
    if count > groups.len() / 4 {
        return Err(truncated());
    }
    Ok(groups
        .chunks_exact(4)
        .take(count)
        .map(|group| u32::from_le_bytes([group[0], group[1], group[2], group[3]]))
        .collect())
}

/// Both lengths exclude the three-byte frame header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameTooLong {
    pub declared: usize,
    pub limit: usize,
}

impl fmt::Display for FrameTooLong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "JAM payload of {} bytes exceeds the {} byte limit",
            self.declared, self.limit
        )
    }
}

impl std::error::Error for FrameTooLong {}

/// Decrypt and split the lobby byte stream across arbitrary receive boundaries.
/// Prefix and terminal-error semantics follow the OpenWatch Team's
/// internal/jamframe/jamframe.go (OpenWatch Snapshot License 1.0).
pub struct FrameReader {
    cipher: Jam,
    header: [u8; LENGTH_BYTES],
    header_used: usize,
    payload: Vec<u8>,
    limit: usize,
    error: Option<FrameTooLong>,
}

impl FrameReader {
    pub fn new(cipher: Jam) -> Self {
        Self::with_limit(cipher, MAX_PAYLOAD_LEN)
    }

    /// Accept at most `limit` payload bytes per frame, inclusive. Zero permits
    /// only empty frames. Use `new` to accept the entire u24 range.
    pub fn with_limit(cipher: Jam, limit: usize) -> Self {
        Self {
            cipher,
            header: [0; LENGTH_BYTES],
            header_used: 0,
            payload: Vec::new(),
            limit,
            error: None,
        }
    }

    /// A rejected length terminates this stream. Deliver frames returned by
    /// the last feed before surfacing this error to the connection owner.
    pub fn error(&self) -> Option<FrameTooLong> {
        self.error
    }

    /// A frame has started, including a partial length header, but hasn't
    /// been returned by feed yet.
    pub fn has_partial_frame(&self) -> bool {
        self.header_used != 0
    }

    pub fn feed(&mut self, mut data: &[u8]) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        while !data.is_empty() && self.error.is_none() {
            if self.header_used < LENGTH_BYTES {
                let take = data.len().min(LENGTH_BYTES - self.header_used);
                self.header[self.header_used..self.header_used + take]
                    .copy_from_slice(&data[..take]);
                self.header_used += take;
                data = &data[take..];
                if self.header_used < LENGTH_BYTES {
                    break;
                }
                self.cipher.crypt_in_place(&mut self.header);
            }
            let [a, b, c] = self.header;
            let declared = u32::from_be_bytes([0, a, b, c]) as usize;
            if declared > self.limit {
                // A new header always starts with an empty payload. Never
                // copy the rejected frame or any following bytes.
                self.header_used = 0;
                self.error = Some(FrameTooLong {
                    declared,
                    limit: self.limit,
                });
                break;
            }

            let start = self.payload.len();
            let take = data.len().min(declared - start);
            // Grow with received bytes, not the announced size. Cap geometric
            // growth at the declared length even for a short final fragment.
            if start + take > self.payload.capacity() {
                let capacity = (start + take)
                    .max(self.payload.capacity() * 2)
                    .min(declared);
                self.payload.reserve_exact(capacity - start);
            }
            self.payload.extend_from_slice(&data[..take]);
            self.cipher.crypt_in_place(&mut self.payload[start..]);
            data = &data[take..];
            if self.payload.len() == declared {
                frames.push(std::mem::take(&mut self.payload));
                self.header_used = 0;
            }
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/jam-framing-v1.json"
        ))
        .unwrap()
    }

    #[test]
    fn shared_framing_contract_survives_every_fragmentation() {
        let contract = fixture();
        assert_eq!(contract["schema_version"], 1);
        assert_eq!(contract["case_id"], "jam-framing.synthetic-stream.v1");
        assert_eq!(contract["target_build"], 104319);
        assert_eq!(contract["evidence"], "synthetic-reference");
        let key: [u8; 32] = hex_bytes(&contract["input"]["key_hex"]).try_into().unwrap();
        let payloads: Vec<_> = contract["input"]["payloads_hex"]
            .as_array()
            .unwrap()
            .iter()
            .map(hex_bytes)
            .collect();
        let expected = hex_bytes(&contract["expected"]["wire_hex"]);
        let expected_payloads: Vec<_> = contract["expected"]["payloads_hex"]
            .as_array()
            .unwrap()
            .iter()
            .map(hex_bytes)
            .collect();
        assert_eq!(key, [0; 32]);
        assert_eq!(expected.len(), 64);
        assert_eq!(payloads, expected_payloads);
        // Accumulate the payload-only u24 lengths independently of send_frame.
        let mut boundary = 0;
        let ends: Vec<_> = payloads
            .iter()
            .map(|p| {
                boundary += 3 + p.len();
                boundary
            })
            .collect();
        assert_eq!(ends, [13, 16, 30, 51, 56, 64]);
        let mut wire = Vec::new();
        let mut cipher = Jam::new(&key);
        for payload in &payloads {
            send_frame(&mut wire, &mut cipher, payload).unwrap();
        }
        assert_eq!(wire, expected);

        for split in 0..=wire.len() {
            let mut reader = FrameReader::new(Jam::new(&key));
            let mut frames = reader.feed(&expected[..split]);
            let complete = ends.partition_point(|&end| end <= split);
            assert_eq!(frames, expected_payloads[..complete], "prefix {split}");
            assert_eq!(
                reader.has_partial_frame(),
                split != 0 && !ends.contains(&split)
            );
            frames.extend(reader.feed(&expected[split..]));
            assert_eq!(frames, expected_payloads, "stream split at {split}");
        }
        let mut reader = FrameReader::new(Jam::new(&key));
        let frames: Vec<_> = wire
            .chunks(1)
            .flat_map(|chunk| reader.feed(chunk))
            .collect();
        assert_eq!(frames, expected_payloads);
    }

    #[test]
    fn bounded_framing_commits_only_the_complete_prefix_at_every_split() {
        let contract = fixture();
        let key: [u8; 32] = hex_bytes(&contract["input"]["key_hex"]).try_into().unwrap();
        let wire = hex_bytes(&contract["expected"]["wire_hex"]);
        let bounds = &contract["bounded_reader"];
        let exact = bounds["exact_payload_limit"].as_u64().unwrap() as usize;
        let limit = bounds["smaller_payload_limit"].as_u64().unwrap() as usize;
        let stop = bounds["rejected_after_bytes"].as_u64().unwrap() as usize;
        let payloads = |value: &serde_json::Value| {
            value
                .as_array()
                .unwrap()
                .iter()
                .map(hex_bytes)
                .collect::<Vec<_>>()
        };
        let all = payloads(&contract["expected"]["payloads_hex"]);
        let prefix = payloads(&bounds["delivered_payloads_hex"]);
        assert_eq!(prefix.len(), 3);
        assert_eq!(prefix, all[..3]);
        assert!(prefix[1].is_empty());
        assert_eq!(all[prefix.len()].len(), exact);
        assert_eq!(exact, limit + 1);
        let prefix_bytes: usize = prefix.iter().map(|frame| 3 + frame.len()).sum();
        assert_eq!(stop, prefix_bytes + 3);
        let error = FrameTooLong {
            declared: exact,
            limit,
        };
        for split in 0..=wire.len() {
            let mut reader = FrameReader::with_limit(Jam::new(&key), limit);
            let mut frames = reader.feed(&wire[..split]);
            assert_eq!(reader.error(), (split >= stop).then_some(error));
            if split == stop - 1 {
                assert!(reader.has_partial_frame());
            }
            frames.extend(reader.feed(&wire[split..]));
            assert_eq!(frames, prefix, "split {split}");
            assert!(!reader.has_partial_frame());
            assert!(reader.feed(&wire).is_empty());
            assert_eq!(reader.error(), Some(error));
            assert_eq!(reader.payload.capacity(), 0);
        }
        let mut short = FrameReader::with_limit(Jam::new(&key), limit);
        let mut delivered = Vec::new();
        for (i, byte) in wire.chunks_exact(1).enumerate() {
            delivered.extend(short.feed(byte));
            assert_eq!(short.error(), (i + 1 >= stop).then_some(error));
            if i + 1 >= prefix_bytes {
                assert_eq!(delivered, prefix);
            }
        }
        for stride in [1, wire.len()] {
            let mut reader = FrameReader::with_limit(Jam::new(&key), exact);
            let actual: Vec<_> = wire
                .chunks(stride)
                .flat_map(|chunk| reader.feed(chunk))
                .collect();
            assert_ne!(
                actual, prefix,
                "a truncated prefix must fail the full-stream comparison"
            );
            assert_eq!(actual, all);
            assert_eq!(reader.error(), None);
            assert!(!reader.has_partial_frame());
        }
    }

    #[test]
    fn empty_frame_at_zero_limit_does_not_authorize_any_payload() {
        let mut wire = Vec::new();
        let mut tx = Jam::new(&[4; 32]);
        send_frame(&mut wire, &mut tx, &[]).unwrap();
        send_frame(&mut wire, &mut tx, &[1]).unwrap();
        let mut reader = FrameReader::with_limit(Jam::new(&[4; 32]), 0);
        assert_eq!(reader.feed(&wire), [Vec::<u8>::new()]);
        assert_eq!(
            reader.error(),
            Some(FrameTooLong {
                declared: 1,
                limit: 0
            })
        );
        assert!(!reader.has_partial_frame());
    }

    fn hex_bytes(value: &serde_json::Value) -> Vec<u8> {
        let text = value.as_str().unwrap();
        assert!(text.is_ascii() && text.len() % 2 == 0);
        (0..text.len())
            .step_by(2)
            .map(|offset| u8::from_str_radix(&text[offset..offset + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn announcement_rejects_incomplete_count_and_groups() {
        let bytes = [0, 0, 2, 0, 0, 0, 0xef, 0xcd, 0xab, 0x89, 4, 3, 2, 1, 0xff];
        assert_eq!(
            parse_announcement(&bytes).unwrap(),
            [0x89ab_cdef, 0x0102_0304]
        );
        for length in 0..14 {
            assert_eq!(
                parse_announcement(&bytes[..length]).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
        }
        let overflow = [0, 0, 0xff, 0xff, 0xff, 0xff];
        assert!(parse_announcement(&overflow).is_err());
    }
}
