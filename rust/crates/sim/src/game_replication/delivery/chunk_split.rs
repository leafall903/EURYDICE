//! Oversized StateScript delta chunk splitting and independent part-arrival
//! tracking adapted from OpenWatch `internal/game/statescript/parts.go`
//! (`ChunkHead`, `ReadChunkHead`, `SplitChunk`, `partsArrival`) and
//! `internal/game/world/frame.go` (`ChunkRoom`; LicenseRef-OpenWatch-Snapshot-1.0).
//!
//! Wire format matches `orpheus_statescript::script_wire::chunk`:
//! - `first`: `w_u32`
//! - `span`: `w_var`
//! - `is_part`: `bit` (`false` for whole chunk, `true` for part)
//!   - when `is_part == true`: `part` (`w_u16`), `last` (`bit`)
//! - `size`: `w_var` (payload length in bits)
//! - `payload`: `size` bits

use std::{error::Error, fmt, sync::OnceLock};

use crate::bits::{BitError, BitReader, BitWriter};
use crate::world::{EntityUpdate, frame};

const ENTITY_INDEX_MASK: u32 = 0x1fff_ffff;
const MAX_PART_COUNT: usize = 1 << 16;

/// Errors raised when inspecting, splitting, or reassembling StateScript chunks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChunkSplitError {
    Bit(BitError),
    PayloadTruncated { declared: usize, remaining: usize },
    CannotResplitPart,
    NoRoomForPart { room: usize },
    TooManyParts { bits: usize, parts: usize },
    EmptyParts,
    MismatchedRange,
    MissingPart { index: usize },
    DuplicatePart { index: usize },
    MissingLastFlag,
}

impl fmt::Display for ChunkSplitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Bit(error) => error.fmt(f),
            Self::PayloadTruncated {
                declared,
                remaining,
            } => write!(
                f,
                "chunk payload declares {declared} bits, only {remaining} remain"
            ),
            Self::CannotResplitPart => f.write_str("a chunk part cannot be split again"),
            Self::NoRoomForPart { room } => {
                write!(f, "no room for a chunk part payload in {room} bits")
            }
            Self::TooManyParts { bits, parts } => {
                write!(
                    f,
                    "chunk of {bits} bits requires {parts} parts (max {MAX_PART_COUNT})"
                )
            }
            Self::EmptyParts => f.write_str("cannot reassemble an empty part list"),
            Self::MismatchedRange => f.write_str("chunk parts do not share the same (first, span)"),
            Self::MissingPart { index } => write!(f, "missing chunk part {index}"),
            Self::DuplicatePart { index } => write!(f, "duplicate chunk part {index}"),
            Self::MissingLastFlag => f.write_str("chunk part sequence lacks a terminal last flag"),
        }
    }
}

impl Error for ChunkSplitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Bit(error) => Some(error),
            _ => None,
        }
    }
}

impl From<BitError> for ChunkSplitError {
    fn from(value: BitError) -> Self {
        Self::Bit(value)
    }
}

/// Decoded header of a whole StateScript chunk or one part of a split chunk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChunkHead {
    pub first: u32,
    pub span: u32,
    /// `None` for a whole chunk; `Some(index)` for a part.
    pub part: Option<u16>,
    pub last: bool,
    /// Payload width in bits.
    pub size: usize,
}

/// Read a chunk header, leaving `reader` positioned at the start of the payload.
pub fn read_chunk_head(reader: &mut BitReader<'_>) -> Result<ChunkHead, ChunkSplitError> {
    let first = reader.w_u32()?;
    let span = reader.w_var()?;
    let (part, last) = if reader.bit()? {
        (Some(reader.w_u16()?), reader.bit()?)
    } else {
        (None, false)
    };
    let size = reader.w_var()? as usize;
    let remaining = reader.left();
    if size > remaining {
        return Err(ChunkSplitError::PayloadTruncated {
            declared: size,
            remaining,
        });
    }
    Ok(ChunkHead {
        first,
        span,
        part,
        last,
        size,
    })
}

/// Copy `count` bits from `src` into `dst`.
pub fn copy_bits(
    dst: &mut BitWriter,
    src: &mut BitReader<'_>,
    mut count: usize,
) -> Result<(), ChunkSplitError> {
    while count > 0 {
        let take = count.min(32);
        let value = src.bits(take)?;
        dst.bits(value, take)?;
        count -= take;
    }
    Ok(())
}

fn encode_chunk_with_head(
    payload: &BitWriter,
    first: u32,
    span: u32,
    part: Option<(u16, bool)>,
) -> BitWriter {
    let mut out = BitWriter::new();
    out.w_u32(first);
    out.w_var(span);
    match part {
        Some((index, last)) => {
            out.bit(true);
            out.w_u16(index);
            out.bit(last);
        }
        None => out.bit(false),
    }
    out.w_var(payload.bit_len() as u32);
    out.append(payload);
    out
}

/// Measure worst-case frame overhead bits for each `var_b` entity-index width bucket.
fn chunk_frame_overhead() -> &'static [usize; 3] {
    static OVERHEAD: OnceLock<[usize; 3]> = OnceLock::new();
    OVERHEAD.get_or_init(|| {
        let empty = BitWriter::new();
        let mut overhead = [0usize; 3];
        for (slot, entity) in [0u32, 1 << 8, 1 << 16].into_iter().enumerate() {
            let update = EntityUpdate {
                entity,
                chunk: Some(empty.clone()),
                ..EntityUpdate::default()
            };
            // Measure with widest var_a tick and ack; add 7 bits for worst-case byte padding.
            let bytes = frame(u32::MAX, u32::MAX, &[], &[], &[&update])
                .map(|packet| packet.len())
                .unwrap_or(0);
            overhead[slot] = bytes.saturating_mul(8).saturating_add(7);
        }
        overhead
    })
}

/// Maximum number of bits a single StateScript chunk may occupy while fitting
/// alone inside a `max_bytes` datagram for `entity` under worst-case headers.
pub fn chunk_room(entity: u32, max_bytes: usize) -> usize {
    let overhead = chunk_frame_overhead();
    let index = entity & ENTITY_INDEX_MASK;
    let bucket = if index < (1 << 8) {
        0
    } else if index < (1 << 16) {
        1
    } else {
        2
    };
    max_bytes.saturating_mul(8).saturating_sub(overhead[bucket])
}

/// Split an oversized whole chunk into parts of at most `room` bits each.
///
/// A chunk that already fits within `room` bits is returned unchanged.
pub fn split_chunk(chunk: &BitWriter, room: usize) -> Result<Vec<BitWriter>, ChunkSplitError> {
    if chunk.bit_len() <= room {
        return Ok(vec![chunk.clone()]);
    }
    let mut reader = BitReader::with_range(chunk.as_bytes(), 0, chunk.bit_len())?;
    let head = read_chunk_head(&mut reader)?;
    if head.part.is_some() {
        return Err(ChunkSplitError::CannotResplitPart);
    }

    let empty = BitWriter::new();
    let mut size_field = BitWriter::new();
    size_field.w_var(u32::try_from(room).unwrap_or(u32::MAX));
    let mut zero_size = BitWriter::new();
    zero_size.w_var(0);
    let max_part_head =
        encode_chunk_with_head(&empty, head.first, head.span, Some((u16::MAX, true)));
    let header_bits = max_part_head
        .bit_len()
        .saturating_sub(zero_size.bit_len())
        .saturating_add(size_field.bit_len());
    let Some(each) = room.checked_sub(header_bits).filter(|&bits| bits > 0) else {
        return Err(ChunkSplitError::NoRoomForPart { room });
    };

    let count = head.size.div_ceil(each);
    if count > MAX_PART_COUNT {
        return Err(ChunkSplitError::TooManyParts {
            bits: chunk.bit_len(),
            parts: count,
        });
    }

    let mut out = Vec::with_capacity(count);
    let mut remaining = head.size;
    for index in 0..count {
        let take = each.min(remaining);
        let mut payload = BitWriter::new();
        copy_bits(&mut payload, &mut reader, take)?;
        remaining -= take;
        out.push(encode_chunk_with_head(
            &payload,
            head.first,
            head.span,
            Some((index as u16, index + 1 == count)),
        ));
    }
    Ok(out)
}

/// Reassemble a complete set of parts (in any order) back into the original whole chunk.
pub fn reassemble_parts(parts: &[BitWriter]) -> Result<BitWriter, ChunkSplitError> {
    if parts.is_empty() {
        return Err(ChunkSplitError::EmptyParts);
    }
    if parts.len() == 1 {
        let mut reader = BitReader::with_range(parts[0].as_bytes(), 0, parts[0].bit_len())?;
        let head = read_chunk_head(&mut reader)?;
        if head.part.is_none() {
            return Ok(parts[0].clone());
        }
    }

    let mut decoded: Vec<(ChunkHead, BitWriter)> = Vec::with_capacity(parts.len());
    let mut expected_range: Option<(u32, u32)> = None;
    let mut last_index: Option<usize> = None;

    for raw in parts {
        let mut reader = BitReader::with_range(raw.as_bytes(), 0, raw.bit_len())?;
        let head = read_chunk_head(&mut reader)?;
        let Some(index) = head.part.map(usize::from) else {
            return Err(ChunkSplitError::MismatchedRange);
        };
        match expected_range {
            None => expected_range = Some((head.first, head.span)),
            Some(range) if range != (head.first, head.span) => {
                return Err(ChunkSplitError::MismatchedRange);
            }
            Some(_) => {}
        }
        if head.last {
            last_index = Some(index);
        }
        let mut payload = BitWriter::new();
        copy_bits(&mut payload, &mut reader, head.size)?;
        decoded.push((head, payload));
    }

    let Some(last) = last_index else {
        return Err(ChunkSplitError::MissingLastFlag);
    };
    let (first, span) = expected_range.unwrap_or((0, 0));
    decoded.sort_by_key(|(head, _)| head.part.unwrap_or(0));

    let mut joined = BitWriter::new();
    for expected in 0..=last {
        let Some((head, payload)) = decoded.get(expected) else {
            return Err(ChunkSplitError::MissingPart { index: expected });
        };
        let actual = usize::from(head.part.unwrap_or(0));
        if actual < expected {
            return Err(ChunkSplitError::DuplicatePart { index: actual });
        }
        if actual > expected {
            return Err(ChunkSplitError::MissingPart { index: expected });
        }
        joined.append(payload);
    }
    if decoded.len() > last + 1 {
        let extra = usize::from(decoded[last + 1].0.part.unwrap_or(0));
        return Err(ChunkSplitError::DuplicatePart { index: extra });
    }
    Ok(encode_chunk_with_head(&joined, first, span, None))
}

/// Independent arrival and retry tracker for the parts of one split chunk
/// (matches OpenWatch `partsArrival`).
#[derive(Clone, Debug)]
pub struct PartsArrival {
    last_frame: u32,
    came: Vec<bool>,
    newest_sent_tick: Option<u32>,
    told: bool,
    dropped: bool,
}

impl PartsArrival {
    pub fn new(last_frame: u32, part_count: usize) -> Self {
        Self {
            last_frame,
            came: vec![false; part_count],
            newest_sent_tick: None,
            told: false,
            dropped: false,
        }
    }

    pub fn last_frame(&self) -> u32 {
        self.last_frame
    }

    pub fn newest_sent_tick(&self) -> Option<u32> {
        self.newest_sent_tick
    }

    /// Record that a part went out in packet frame `tick`, keeping the newest tick.
    pub fn record_sent_in(&mut self, tick: u32) -> u32 {
        let newest = self.newest_sent_tick.map_or(tick, |prev| prev.max(tick));
        self.newest_sent_tick = Some(newest);
        newest
    }

    /// Mark `part` as acknowledged. Returns `true` exactly once when the final
    /// missing part arrives so the owning stream hears of the chunk once.
    pub fn mark_arrived(&mut self, part: usize) -> bool {
        if let Some(slot) = self.came.get_mut(part) {
            *slot = true;
        }
        if !self.told && self.is_complete() {
            self.told = true;
            return true;
        }
        false
    }

    pub fn is_complete(&self) -> bool {
        self.came.iter().all(|&came| came)
    }

    /// Indices of parts that have not yet been acknowledged.
    pub fn missing_parts(&self) -> Vec<usize> {
        self.came
            .iter()
            .enumerate()
            .filter_map(|(index, &came)| (!came).then_some(index))
            .collect()
    }

    /// Mark the whole chunk dropped when any part cannot be sent.
    /// Returns `true` on the first drop notification.
    pub fn mark_dropped(&mut self) -> bool {
        if self.dropped {
            return false;
        }
        self.dropped = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script_wire::chunk;
    use crate::world::MAX_PAYLOAD;

    fn make_chunk(first: u32, span: u32, payload_bits: usize) -> BitWriter {
        let mut payload = BitWriter::new();
        for i in 0..payload_bits {
            payload.bit((i * 7 + 3) % 5 < 2);
        }
        chunk(&payload, first, span).expect("valid test chunk")
    }

    #[test]
    fn chunk_that_fits_is_not_split() {
        let whole = make_chunk(12, 3, 128);
        let room = chunk_room(0xa000_0100, MAX_PAYLOAD);
        assert!(whole.bit_len() <= room);
        let parts = split_chunk(&whole, room).expect("split should succeed");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0], whole);
    }

    #[test]
    fn oversized_chunk_splits_and_reassembles_after_partial_loss_and_reorder() {
        let whole = make_chunk(45, 7, 4096);
        let room = 600;
        let parts = split_chunk(&whole, room).expect("split should succeed");
        assert!(parts.len() > 1);
        for part in &parts {
            assert!(
                part.bit_len() <= room,
                "part of {} bits exceeded room {room}",
                part.bit_len()
            );
        }

        // Simulate partial packet loss: drop middle part, acknowledge the rest out of order.
        let mut tracker = PartsArrival::new(52, parts.len());
        let lost = parts.len() / 2;
        tracker.record_sent_in(10);
        tracker.record_sent_in(12);
        assert_eq!(tracker.newest_sent_tick(), Some(12));

        let mut received: Vec<BitWriter> = Vec::new();
        for (idx, part) in parts.iter().enumerate().rev() {
            if idx == lost {
                continue;
            }
            assert!(
                !tracker.mark_arrived(idx),
                "chunk must not complete while part {lost} is missing"
            );
            received.push(part.clone());
        }
        assert_eq!(tracker.missing_parts(), vec![lost]);
        assert!(matches!(
            reassemble_parts(&received),
            Err(ChunkSplitError::MissingPart { index }) if index == lost
        ));

        // Retransmit only the missing part.
        assert!(tracker.mark_arrived(lost));
        // Duplicate ACK must not fire completion twice.
        assert!(!tracker.mark_arrived(lost));
        received.push(parts[lost].clone());

        let joined = reassemble_parts(&received).expect("complete parts must reassemble");
        assert_eq!(joined, whole);
    }

    #[test]
    fn part_cannot_be_resplit_and_tiny_room_errors() {
        let whole = make_chunk(1, 0, 512);
        let parts = split_chunk(&whole, 200).expect("initial split");
        assert!(parts.len() > 1);
        assert_eq!(
            split_chunk(&parts[0], 100),
            Err(ChunkSplitError::CannotResplitPart)
        );
        assert!(matches!(
            split_chunk(&whole, 8),
            Err(ChunkSplitError::NoRoomForPart { room: 8 })
        ));
    }

    #[test]
    fn chunk_room_guarantees_single_frame_fit() {
        for entity in [0x01u32, 0x1000, 0x0010_0000] {
            let room = chunk_room(entity, MAX_PAYLOAD);
            assert!(room > 0);
            let mut payload = BitWriter::new();
            let header_slack = 96;
            for _ in 0..room.saturating_sub(header_slack) {
                payload.bit(true);
            }
            let c = chunk(&payload, 10, 1).expect("chunk");
            assert!(c.bit_len() <= room);
            let update = EntityUpdate {
                entity,
                chunk: Some(c),
                ..EntityUpdate::default()
            };
            let encoded = frame(u32::MAX, u32::MAX, &[], &[], &[&update]).expect("frame");
            assert!(
                encoded.len() <= MAX_PAYLOAD,
                "entity {entity:#x} frame {} exceeded MAX_PAYLOAD {MAX_PAYLOAD}",
                encoded.len()
            );
        }
    }
}
