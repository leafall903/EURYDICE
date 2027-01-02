//! Killcam wire reel (`prp`) encoder with `ClearFirst` snapshot framing,
//! same-tick `keptCut` multi-kill caching, and bot-killer-to-victim view fallback.
//!
//! # Provenance & Design Trade-offs
//!
//! Wire header layout (`0xa9` bytes, `prp` magic, version 9, reel-header section
//! `0x28`, 20-byte frame headers, snapshot bit 31), `CLEAR_LEAD = 2`,
//! `clear_first`, `KeptCutCache`, and bot-killer-to-victim view fallback are
//! adapted from OpenWatch (`LicenseRef-OpenWatch-Snapshot-1.0`):
//! - `internal/game/reel/file.go` (`ClearLead`, `ClearFirst`, `fileHead`, `write`)
//! - `internal/game/match/reels.go` (`cutViews`, `keptCut`, `killCamReel`)
//!
//! Retained unchanged from EURYDICE (`super`):
//! - 30 Hz `HighlightRecorder` ring buffer (`MAX_REPLAY_FRAMES = 360`)
//! - `KillcamClip` / `PotgClip` windowing and POTG scoring
//! - `HighlightPlayback` cursor

use std::collections::HashSet;
use std::io::Write;
use std::sync::Arc;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use thiserror::Error;

use super::ReplayFrame;

/// Retail replay container magic (`"prp"`).
pub const FILE_MAGIC: [u8; 3] = *b"prp";
/// Fixed size of the `prp` file header in bytes.
pub const FILE_HEADER_SIZE: usize = 0xa9;
/// Supported `prp` file header version.
pub const FILE_VERSION: u8 = 9;
/// File header `+0x48` bit 0: body after the reel-header section is zlib-compressed.
pub const FLAG_COMPRESSED: u8 = 0x01;
/// File header `+0x48` bit 1: the reel-header section follows the file header.
pub const FLAG_REEL_HEADER: u8 = 0x02;
/// Fixed size of the empty-array reel-header section (`0x28` bytes).
pub const SECTION_SIZE: u32 = 0x28;
/// Size of each frame record header (`number`, `tick`, `payload_len`, `records`, `step`).
pub const FRAME_HEADER_SIZE: usize = 20;
/// Client frame buffer ceiling minus the 20-byte record header.
pub const MAX_PAYLOAD: usize = 0x40000 - FRAME_HEADER_SIZE;
/// Bit 31 of the frame number field marks the reel's initial snapshot frame.
pub const SNAPSHOT_FLAG: u32 = 1 << 31;
/// Default replay simulation quanta stored at file header `+0x20`.
pub const DEFAULT_QUANTA: u32 = 16;
/// Nominal server tick duration in seconds (62.5 Hz).
pub const TICK_SECONDS: f64 = 0.016;
/// Ticks before the reel's first frame where `clear_first` inserts its destroy snapshot.
pub const CLEAR_LEAD: u32 = 2;

const OFFSET_VERSION: usize = 0x03;
const OFFSET_MAP: usize = 0x08;
const OFFSET_MODE: usize = 0x10;
const OFFSET_MISSION: usize = 0x18;
const OFFSET_QUANTA: usize = 0x20;
const OFFSET_DURATION_MS: usize = 0x24;
const OFFSET_FLAGS: usize = 0x48;

const OP_TAG_CREATE: u8 = 1;
const OP_TAG_UPDATE: u8 = 2;
const OP_TAG_DESTROY: u8 = 3;

/// Replay world identity stored in the `prp` file header.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ReelWorld {
    pub map: u64,
    pub mode: u64,
    pub mission: u64,
    /// Low 16 bits become the replay game's tick quantum (`0` defaults to `DEFAULT_QUANTA`).
    pub quanta: u32,
    /// Viewpoint entity (typically the killer) whose record carries channel-0 notices.
    pub view: u32,
    /// Body entity possessed by `view` (`0` if none).
    pub view_body: u32,
}

/// Entity lifecycle operation in a replay frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReelOp {
    Create,
    Update,
    Destroy,
}

impl ReelOp {
    const fn as_tag(self) -> u8 {
        match self {
            Self::Create => OP_TAG_CREATE,
            Self::Update => OP_TAG_UPDATE,
            Self::Destroy => OP_TAG_DESTROY,
        }
    }
}

/// Single entity record in a serialized replay frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReelEntityUpdate {
    pub entity: u32,
    pub op: ReelOp,
    /// Pre-encoded opaque entity state bytes (empty for pure destroys).
    pub payload: Vec<u8>,
}

impl ReelEntityUpdate {
    #[must_use]
    pub fn create(entity: u32, payload: Vec<u8>) -> Self {
        Self {
            entity,
            op: ReelOp::Create,
            payload,
        }
    }

    #[must_use]
    pub fn update(entity: u32, payload: Vec<u8>) -> Self {
        Self {
            entity,
            op: ReelOp::Update,
            payload,
        }
    }

    #[must_use]
    pub fn destroy(entity: u32) -> Self {
        Self {
            entity,
            op: ReelOp::Destroy,
            payload: Vec::new(),
        }
    }
}

/// Ordered notice attached to a frame (e.g. kill feed / hit marker messages).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReelNotice {
    pub tail_bits: u8,
    pub bytes: Vec<u8>,
}

/// One tick of a killcam or highlight wire reel.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReelFrame {
    pub tick: u32,
    pub records: Vec<ReelEntityUpdate>,
    pub notices: Vec<ReelNotice>,
}

/// Errors produced when encoding a `prp` wire reel.
#[derive(Debug, Error)]
pub enum ReelError {
    #[error("reel contains no frames")]
    Empty,
    #[error("reel frame {frame} regresses from tick {prev} to {tick}")]
    TickRegression { frame: usize, tick: u32, prev: u32 },
    #[error("reel frame {frame} (tick {tick}) payload {size} bytes exceeds max {MAX_PAYLOAD}")]
    PayloadTooLarge {
        frame: usize,
        tick: u32,
        size: usize,
    },
    #[error("reel frame {frame} contains more records ({count}) than u32 supports")]
    TooManyRecords { frame: usize, count: usize },
    #[error("reel payload field length ({len}) exceeds u32")]
    LengthOverflow { len: usize },
    #[error("reel zlib compression failed: {0}")]
    Compression(#[from] std::io::Error),
}

/// Actor metadata used to select a killcam's viewpoint and record stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReelActorView {
    pub entity: u32,
    pub body: u32,
    pub has_client: bool,
}

/// Selected viewpoint and viewer stream for a killcam cut.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedReelView {
    /// Player entity whose outgoing record stream supplies the reel's frames.
    pub viewer_entity: u32,
    /// Entity ID the replay camera follows (always the killer's entity).
    pub view_entity: u32,
    /// Body entity possessed by `view_entity` (`0` if none).
    pub view_body: u32,
    /// `true` when the killer had no live client (e.g. bot/disconnected) and
    /// the victim's record stream was used as fallback.
    pub used_victim_fallback: bool,
}

/// Resolves the killcam viewpoint using OpenWatch's bot-killer-to-victim fallback.
///
/// When the killer has an active client, both the record stream and camera view
/// come from the killer. When the killer is a bot or disconnected, the victim's
/// record stream supplies the reel while keeping the killer as the camera view.
/// Returns `None` if neither combatant has a live client.
#[must_use]
pub fn resolve_killcam_view(
    killer: ReelActorView,
    victim: ReelActorView,
) -> Option<ResolvedReelView> {
    if killer.has_client {
        return Some(ResolvedReelView {
            viewer_entity: killer.entity,
            view_entity: killer.entity,
            view_body: killer.body,
            used_victim_fallback: false,
        });
    }
    if victim.has_client {
        return Some(ResolvedReelView {
            viewer_entity: victim.entity,
            view_entity: killer.entity,
            view_body: killer.body,
            used_victim_fallback: true,
        });
    }
    None
}

/// Prepends a snapshot frame at `first_tick - CLEAR_LEAD` destroying every
/// unique entity ID created anywhere in `frames`.
///
/// A killcam cut short by respawn leaves its entities inside the client's replay
/// world; if the next reel creates an ID the client still holds with a different
/// entity kind, the client aborts with error `0x40136`. Prepending destroys frees
/// those IDs before the first create frame runs as a delta.
///
/// Reels with `first_tick < CLEAR_LEAD`, zero frames, or zero `Create` records
/// are returned unchanged.
#[must_use]
pub fn clear_first(frames: &[ReelFrame]) -> Vec<ReelFrame> {
    let Some(first) = frames.first() else {
        return Vec::new();
    };
    if first.tick < CLEAR_LEAD {
        return frames.to_vec();
    }

    let mut seen = HashSet::new();
    let mut clears = Vec::new();
    for frame in frames {
        for update in &frame.records {
            if update.op == ReelOp::Create && seen.insert(update.entity) {
                clears.push(ReelEntityUpdate::destroy(update.entity));
            }
        }
    }
    if clears.is_empty() {
        return frames.to_vec();
    }

    let mut result = Vec::with_capacity(frames.len() + 1);
    result.push(ReelFrame {
        tick: first.tick - CLEAR_LEAD,
        records: clears,
        notices: Vec::new(),
    });
    result.extend(frames.iter().cloned());
    result
}

/// Converts EURYDICE's 30 Hz `ReplayFrame` poses into `ReelFrame` records.
///
/// The first sighting of an entity emits `ReelOp::Create`; subsequent sightings
/// emit `ReelOp::Update`. Each pose payload is encoded deterministically in
/// little-endian byte order so `clear_first` and `KeptCutCache` can inspect and
/// deduplicate frames directly.
#[must_use]
pub fn frames_from_replay(frames: &[ReplayFrame]) -> Vec<ReelFrame> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(frames.len());
    for frame in frames {
        let mut records = Vec::with_capacity(frame.actors.len());
        for actor in &frame.actors {
            let mut payload = Vec::with_capacity(37);
            payload.push(actor.team);
            payload.extend_from_slice(&actor.hero.to_le_bytes());
            for axis in actor.position {
                payload.extend_from_slice(&axis.to_le_bytes());
            }
            payload.extend_from_slice(&actor.yaw.to_le_bytes());
            payload.extend_from_slice(&actor.pitch.to_le_bytes());
            payload.extend_from_slice(&actor.health.to_le_bytes());
            payload.push(u8::from(actor.alive));

            let op = if seen.insert(actor.entity) {
                ReelOp::Create
            } else {
                ReelOp::Update
            };
            records.push(ReelEntityUpdate {
                entity: actor.entity,
                op,
                payload,
            });
        }
        out.push(ReelFrame {
            tick: frame.tick,
            records,
            notices: Vec::new(),
        });
    }
    out
}

/// Encoding options for killcam wire reels.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ReelEncodeOptions {
    /// Prepend a `ClearFirst` destroy snapshot at `first_tick - CLEAR_LEAD`.
    pub clear_first: bool,
    /// Compress frame records with zlib and set `FLAG_COMPRESSED`.
    pub compress_zlib: bool,
}

impl Default for ReelEncodeOptions {
    fn default() -> Self {
        Self {
            clear_first: true,
            compress_zlib: true,
        }
    }
}

/// Cache key identifying a killcam cut produced on a single simulation tick.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct KeptCutKey {
    pub tick: u32,
    pub viewer_entity: u32,
    pub world: ReelWorld,
    pub from_tick: u32,
    pub to_tick: u32,
    pub options: ReelEncodeOptions,
}

struct KeptCutEntry {
    key: KeptCutKey,
    frames: Vec<ReelFrame>,
    data: Arc<[u8]>,
}

/// Same-tick multi-kill reel cache (OpenWatch `keptCut`).
///
/// When one killer eliminates multiple victims on the same tick (e.g. a
/// multi-target ultimate), each victim receives the exact bytes already encoded
/// for the first victim as long as the key and every frame's contents match.
/// Entries from earlier ticks are evicted automatically on the next tick.
#[derive(Default)]
pub struct KeptCutCache {
    entries: Vec<KeptCutEntry>,
}

impl KeptCutCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of cached cuts currently retained for the active tick.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns cached reel bytes for `key` if an identical same-tick cut exists.
    #[must_use]
    pub fn get(&self, key: &KeptCutKey, frames: &[ReelFrame]) -> Option<Arc<[u8]>> {
        self.entries
            .iter()
            .find(|entry| entry.key == *key && entry.frames.as_slice() == frames)
            .map(|entry| Arc::clone(&entry.data))
    }

    /// Encodes `frames` using `key.options` or reuses identical bytes encoded
    /// earlier on the same tick. Returns `(bytes, cache_hit)`.
    pub fn encode_or_reuse(
        &mut self,
        key: KeptCutKey,
        frames: &[ReelFrame],
    ) -> Result<(Arc<[u8]>, bool), ReelError> {
        if let Some(hit) = self.get(&key, frames) {
            return Ok((hit, true));
        }

        let effective_frames;
        let to_encode = if key.options.clear_first {
            effective_frames = clear_first(frames);
            effective_frames.as_slice()
        } else {
            frames
        };

        let encoded = if key.options.compress_zlib {
            encode_reel_compressed(key.world, to_encode)?
        } else {
            encode_reel(key.world, to_encode)?
        };

        if self.entries.first().is_some_and(|e| e.key.tick != key.tick) {
            self.entries.clear();
        }
        let data: Arc<[u8]> = Arc::from(encoded);
        self.entries.push(KeptCutEntry {
            key,
            frames: frames.to_vec(),
            data: Arc::clone(&data),
        });
        Ok((data, false))
    }
}

/// Encodes an uncompressed `prp` wire reel.
pub fn encode_reel(world: ReelWorld, frames: &[ReelFrame]) -> Result<Vec<u8>, ReelError> {
    let (header, body) = encode_parts(world, frames, false)?;
    let mut out = Vec::with_capacity(header.len() + body.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&body);
    Ok(out)
}

/// Encodes a zlib-compressed `prp` wire reel with `FLAG_COMPRESSED` set.
pub fn encode_reel_compressed(
    world: ReelWorld,
    frames: &[ReelFrame],
) -> Result<Vec<u8>, ReelError> {
    let (header, body) = encode_parts(world, frames, true)?;
    let mut encoder = ZlibEncoder::new(header, Compression::default());
    encoder.write_all(&body)?;
    Ok(encoder.finish()?)
}

fn encode_parts(
    world: ReelWorld,
    frames: &[ReelFrame],
    compressed: bool,
) -> Result<(Vec<u8>, Vec<u8>), ReelError> {
    let (Some(first_frame), Some(last_frame)) = (frames.first(), frames.last()) else {
        return Err(ReelError::Empty);
    };
    let first_tick = first_frame.tick;
    let last_tick = last_frame.tick;
    if last_tick < first_tick {
        return Err(ReelError::TickRegression {
            frame: frames.len(),
            tick: last_tick,
            prev: first_tick,
        });
    }

    let duration_ticks = u64::from(last_tick - first_tick) + 1;
    let duration_ms_f64 = (duration_ticks as f64 * TICK_SECONDS * 1000.0).round();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let duration_ms = duration_ms_f64.max(0.0) as u64;
    let frame_count =
        u32::try_from(frames.len()).map_err(|_| ReelError::LengthOverflow { len: frames.len() })?;

    let header = build_header(
        world,
        duration_ms,
        first_tick,
        last_tick,
        frame_count,
        compressed,
    );
    let mut body = Vec::with_capacity(frames.len().saturating_mul(FRAME_HEADER_SIZE + 32));
    let mut prev_tick = first_tick;

    for (idx, frame) in frames.iter().enumerate() {
        let frame_num = idx + 1;
        if frame.tick < prev_tick {
            return Err(ReelError::TickRegression {
                frame: frame_num,
                tick: frame.tick,
                prev: prev_tick,
            });
        }
        let payload = encode_frame_payload(frame_num, frame)?;
        if payload.len() > MAX_PAYLOAD {
            return Err(ReelError::PayloadTooLarge {
                frame: frame_num,
                tick: frame.tick,
                size: payload.len(),
            });
        }
        let record_count =
            u32::try_from(frame.records.len()).map_err(|_| ReelError::TooManyRecords {
                frame: frame_num,
                count: frame.records.len(),
            })?;
        let payload_len = u32::try_from(payload.len())
            .map_err(|_| ReelError::LengthOverflow { len: payload.len() })?;

        let mut number =
            u32::try_from(frame_num).map_err(|_| ReelError::LengthOverflow { len: frame_num })?;
        if idx == 0 {
            number |= SNAPSHOT_FLAG;
        }
        #[allow(clippy::cast_possible_truncation)]
        let step_secs = (f64::from(frame.tick - prev_tick) * TICK_SECONDS) as f32;

        body.extend_from_slice(&number.to_le_bytes());
        body.extend_from_slice(&frame.tick.to_le_bytes());
        body.extend_from_slice(&payload_len.to_le_bytes());
        body.extend_from_slice(&record_count.to_le_bytes());
        body.extend_from_slice(&step_secs.to_le_bytes());
        body.extend_from_slice(&payload);
        prev_tick = frame.tick;
    }

    Ok((header, body))
}

fn build_header(
    world: ReelWorld,
    duration_ms: u64,
    first_tick: u32,
    last_tick: u32,
    frame_count: u32,
    compressed: bool,
) -> Vec<u8> {
    let mut header = vec![0u8; FILE_HEADER_SIZE];
    header[0..3].copy_from_slice(&FILE_MAGIC);
    header[OFFSET_VERSION] = FILE_VERSION;
    header[OFFSET_MAP..OFFSET_MAP + 8].copy_from_slice(&world.map.to_le_bytes());
    header[OFFSET_MODE..OFFSET_MODE + 8].copy_from_slice(&world.mode.to_le_bytes());
    header[OFFSET_MISSION..OFFSET_MISSION + 8].copy_from_slice(&world.mission.to_le_bytes());
    let quanta = if world.quanta == 0 {
        DEFAULT_QUANTA
    } else {
        world.quanta
    };
    header[OFFSET_QUANTA..OFFSET_QUANTA + 4].copy_from_slice(&quanta.to_le_bytes());
    let duration_ms_u32 = u32::try_from(duration_ms).unwrap_or(u32::MAX);
    header[OFFSET_DURATION_MS..OFFSET_DURATION_MS + 4]
        .copy_from_slice(&duration_ms_u32.to_le_bytes());
    let mut flags = FLAG_REEL_HEADER;
    if compressed {
        flags |= FLAG_COMPRESSED;
    }
    header[OFFSET_FLAGS] = flags;

    // Reel-header section (flag 0x02): empty 0x68-byte entry array followed by
    // duration ms, first/last tick, and first/last 1-based frame number.
    header.reserve(4 + SECTION_SIZE as usize);
    header.extend_from_slice(&SECTION_SIZE.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&duration_ms.to_le_bytes());
    header.extend_from_slice(&u64::from(first_tick).to_le_bytes());
    header.extend_from_slice(&u64::from(last_tick).to_le_bytes());
    header.extend_from_slice(&1u32.to_le_bytes());
    header.extend_from_slice(&frame_count.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header
}

fn encode_frame_payload(frame_num: usize, frame: &ReelFrame) -> Result<Vec<u8>, ReelError> {
    let mut payload = Vec::new();
    for update in &frame.records {
        let len = u32::try_from(update.payload.len()).map_err(|_| ReelError::LengthOverflow {
            len: update.payload.len(),
        })?;
        payload.extend_from_slice(&update.entity.to_le_bytes());
        payload.push(update.op.as_tag());
        payload.extend_from_slice(&len.to_le_bytes());
        payload.extend_from_slice(&update.payload);
    }
    let notice_count =
        u32::try_from(frame.notices.len()).map_err(|_| ReelError::TooManyRecords {
            frame: frame_num,
            count: frame.notices.len(),
        })?;
    payload.extend_from_slice(&notice_count.to_le_bytes());
    for notice in &frame.notices {
        let len = u32::try_from(notice.bytes.len()).map_err(|_| ReelError::LengthOverflow {
            len: notice.bytes.len(),
        })?;
        payload.push(notice.tail_bits);
        payload.extend_from_slice(&len.to_le_bytes());
        payload.extend_from_slice(&notice.bytes);
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::ZlibDecoder;

    use super::*;
    use crate::game_replay::ReplayActorPose;

    #[derive(Debug, PartialEq)]
    struct DecodedFrame {
        snapshot: bool,
        number: u32,
        tick: u32,
        step_secs: f32,
        records: Vec<ReelEntityUpdate>,
        notices: Vec<ReelNotice>,
    }

    #[derive(Debug)]
    struct DecodedReel {
        world: ReelWorld,
        compressed: bool,
        first_tick: u64,
        last_tick: u64,
        frame_count: u32,
        frames: Vec<DecodedFrame>,
    }

    fn read_u32(data: &[u8], pos: &mut usize) -> u32 {
        let bytes: [u8; 4] = data[*pos..*pos + 4].try_into().unwrap();
        *pos += 4;
        u32::from_le_bytes(bytes)
    }

    fn read_u64(data: &[u8], pos: &mut usize) -> u64 {
        let bytes: [u8; 8] = data[*pos..*pos + 8].try_into().unwrap();
        *pos += 8;
        u64::from_le_bytes(bytes)
    }

    fn decode_reel(data: &[u8]) -> DecodedReel {
        assert_eq!(&data[0..3], &FILE_MAGIC);
        assert_eq!(data[OFFSET_VERSION], FILE_VERSION);
        let flags = data[OFFSET_FLAGS];
        assert_ne!(flags & FLAG_REEL_HEADER, 0);
        let compressed = (flags & FLAG_COMPRESSED) != 0;

        let world = ReelWorld {
            map: u64::from_le_bytes(data[OFFSET_MAP..OFFSET_MAP + 8].try_into().unwrap()),
            mode: u64::from_le_bytes(data[OFFSET_MODE..OFFSET_MODE + 8].try_into().unwrap()),
            mission: u64::from_le_bytes(
                data[OFFSET_MISSION..OFFSET_MISSION + 8].try_into().unwrap(),
            ),
            quanta: u32::from_le_bytes(data[OFFSET_QUANTA..OFFSET_QUANTA + 4].try_into().unwrap()),
            view: 0,
            view_body: 0,
        };

        let mut pos = FILE_HEADER_SIZE;
        assert_eq!(read_u32(data, &mut pos), SECTION_SIZE);
        assert_eq!(read_u32(data, &mut pos), 0); // empty entry array
        let _duration_ms = read_u64(data, &mut pos);
        let first_tick = read_u64(data, &mut pos);
        let last_tick = read_u64(data, &mut pos);
        assert_eq!(read_u32(data, &mut pos), 1);
        let frame_count = read_u32(data, &mut pos);
        assert_eq!(read_u32(data, &mut pos), 0);

        let body: Vec<u8> = if compressed {
            let mut decoder = ZlibDecoder::new(&data[pos..]);
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).unwrap();
            out
        } else {
            data[pos..].to_vec()
        };

        let mut bpos = 0usize;
        let mut frames = Vec::new();
        while bpos < body.len() {
            let raw_number = read_u32(&body, &mut bpos);
            let snapshot = (raw_number & SNAPSHOT_FLAG) != 0;
            let number = raw_number & !SNAPSHOT_FLAG;
            let tick = read_u32(&body, &mut bpos);
            let payload_len = read_u32(&body, &mut bpos) as usize;
            let record_count = read_u32(&body, &mut bpos) as usize;
            let step_secs = f32::from_bits(read_u32(&body, &mut bpos));
            let payload_end = bpos + payload_len;

            let mut records = Vec::with_capacity(record_count);
            for _ in 0..record_count {
                let entity = read_u32(&body, &mut bpos);
                let op = match body[bpos] {
                    OP_TAG_CREATE => ReelOp::Create,
                    OP_TAG_UPDATE => ReelOp::Update,
                    OP_TAG_DESTROY => ReelOp::Destroy,
                    other => panic!("unexpected op tag {other}"),
                };
                bpos += 1;
                let len = read_u32(&body, &mut bpos) as usize;
                let payload = body[bpos..bpos + len].to_vec();
                bpos += len;
                records.push(ReelEntityUpdate {
                    entity,
                    op,
                    payload,
                });
            }
            let notice_count = read_u32(&body, &mut bpos) as usize;
            let mut notices = Vec::with_capacity(notice_count);
            for _ in 0..notice_count {
                let tail_bits = body[bpos];
                bpos += 1;
                let len = read_u32(&body, &mut bpos) as usize;
                let bytes = body[bpos..bpos + len].to_vec();
                bpos += len;
                notices.push(ReelNotice { tail_bits, bytes });
            }
            assert_eq!(bpos, payload_end);
            frames.push(DecodedFrame {
                snapshot,
                number,
                tick,
                step_secs,
                records,
                notices,
            });
        }

        DecodedReel {
            world,
            compressed,
            first_tick,
            last_tick,
            frame_count,
            frames,
        }
    }

    #[test]
    fn clear_first_prepends_destroys_at_first_tick_minus_two() {
        let frames = vec![
            ReelFrame {
                tick: 100,
                records: vec![
                    ReelEntityUpdate::create(10, vec![1]),
                    ReelEntityUpdate::create(20, vec![2]),
                ],
                notices: Vec::new(),
            },
            ReelFrame {
                tick: 102,
                records: vec![
                    ReelEntityUpdate::update(10, vec![3]),
                    ReelEntityUpdate::create(20, vec![4]), // duplicate create must be deduplicated
                    ReelEntityUpdate::create(30, vec![5]),
                ],
                notices: Vec::new(),
            },
        ];

        let cleared = clear_first(&frames);
        assert_eq!(cleared.len(), 3);
        assert_eq!(cleared[0].tick, 100 - CLEAR_LEAD);
        assert_eq!(
            cleared[0].records,
            vec![
                ReelEntityUpdate::destroy(10),
                ReelEntityUpdate::destroy(20),
                ReelEntityUpdate::destroy(30),
            ]
        );
        assert!(cleared[0].notices.is_empty());
        assert_eq!(&cleared[1..], frames.as_slice());

        // Verify no entity ID is created before its destroy in the prepended snapshot.
        let mut destroyed = HashSet::new();
        for rec in &cleared[0].records {
            assert_eq!(rec.op, ReelOp::Destroy);
            destroyed.insert(rec.entity);
        }
        for frame in &cleared[1..] {
            for rec in &frame.records {
                if rec.op == ReelOp::Create {
                    assert!(
                        destroyed.contains(&rec.entity),
                        "entity {} created without prior destroy",
                        rec.entity
                    );
                }
            }
        }
    }

    #[test]
    fn clear_first_leaves_early_empty_or_create_free_reels_unchanged() {
        assert!(clear_first(&[]).is_empty());

        for tick in [0u32, 1u32] {
            let early = vec![ReelFrame {
                tick,
                records: vec![ReelEntityUpdate::create(7, vec![0xAA])],
                notices: Vec::new(),
            }];
            assert_eq!(clear_first(&early), early);
        }

        let updates_only = vec![ReelFrame {
            tick: 50,
            records: vec![
                ReelEntityUpdate::update(1, vec![9]),
                ReelEntityUpdate::destroy(2),
            ],
            notices: Vec::new(),
        }];
        assert_eq!(clear_first(&updates_only), updates_only);
    }

    #[test]
    fn encoded_reel_round_trips_clear_first_snapshot_and_deltas() {
        let world = ReelWorld {
            map: 0x1122_3344_5566_7788,
            mode: 0x99AA_BBCC_DDEE_FF00,
            mission: 0,
            quanta: 0, // defaults to 16
            view: 1,
            view_body: 2,
        };
        let frames = clear_first(&[
            ReelFrame {
                tick: 20,
                records: vec![ReelEntityUpdate::create(1, vec![0xDE, 0xAD])],
                notices: vec![ReelNotice {
                    tail_bits: 3,
                    bytes: vec![0x42],
                }],
            },
            ReelFrame {
                tick: 22,
                records: vec![
                    ReelEntityUpdate::update(1, vec![0xBE, 0xEF]),
                    ReelEntityUpdate::create(2, vec![0x01]),
                ],
                notices: Vec::new(),
            },
        ]);

        for compressed in [false, true] {
            let bytes = if compressed {
                encode_reel_compressed(world, &frames).unwrap()
            } else {
                encode_reel(world, &frames).unwrap()
            };
            let decoded = decode_reel(&bytes);
            assert_eq!(decoded.compressed, compressed);
            assert_eq!(decoded.world.map, world.map);
            assert_eq!(decoded.world.mode, world.mode);
            assert_eq!(decoded.world.quanta, DEFAULT_QUANTA);
            assert_eq!(decoded.first_tick, 18);
            assert_eq!(decoded.last_tick, 22);
            assert_eq!(decoded.frame_count, 3);
            assert_eq!(decoded.frames.len(), 3);

            assert!(decoded.frames[0].snapshot);
            assert_eq!(decoded.frames[0].number, 1);
            assert_eq!(decoded.frames[0].tick, 18);
            assert_eq!(
                decoded.frames[0].records,
                vec![ReelEntityUpdate::destroy(1), ReelEntityUpdate::destroy(2)]
            );
            assert!(!decoded.frames[1].snapshot);
            assert_eq!(decoded.frames[1].number, 2);
            assert_eq!(decoded.frames[1].tick, 20);
            assert_eq!(decoded.frames[1].notices, frames[1].notices);
            assert!(!decoded.frames[2].snapshot);
            assert_eq!(decoded.frames[2].number, 3);
            assert_eq!(decoded.frames[2].tick, 22);
        }
    }

    #[test]
    fn encode_rejects_empty_and_regressing_ticks() {
        let world = ReelWorld::default();
        assert!(matches!(encode_reel(world, &[]), Err(ReelError::Empty)));

        let regressed = vec![
            ReelFrame {
                tick: 10,
                records: Vec::new(),
                notices: Vec::new(),
            },
            ReelFrame {
                tick: 8,
                records: Vec::new(),
                notices: Vec::new(),
            },
        ];
        assert!(matches!(
            encode_reel(world, &regressed),
            Err(ReelError::TickRegression { .. })
        ));
    }

    #[test]
    fn kept_cut_cache_reuses_same_tick_multikill_and_invalidates_on_change_or_next_tick() {
        let mut cache = KeptCutCache::new();
        let key = KeptCutKey {
            tick: 120,
            viewer_entity: 1,
            world: ReelWorld {
                map: 1,
                mode: 2,
                view: 1,
                view_body: 10,
                ..ReelWorld::default()
            },
            from_tick: 60,
            to_tick: 120,
            options: ReelEncodeOptions::default(),
        };
        let frames = vec![ReelFrame {
            tick: 60,
            records: vec![ReelEntityUpdate::create(10, vec![1, 2, 3])],
            notices: Vec::new(),
        }];

        let (first, hit1) = cache.encode_or_reuse(key, &frames).unwrap();
        assert!(!hit1);
        assert_eq!(cache.len(), 1);

        let (second, hit2) = cache.encode_or_reuse(key, &frames).unwrap();
        assert!(hit2);
        assert!(Arc::ptr_eq(&first, &second));

        // Mutating frame contents must miss the cache and re-encode.
        let mut changed = frames.clone();
        changed[0].records[0].payload = vec![9, 9, 9];
        let (third, hit3) = cache.encode_or_reuse(key, &changed).unwrap();
        assert!(!hit3);
        assert!(!Arc::ptr_eq(&first, &third));
        assert_ne!(first.as_ref(), third.as_ref());

        // Advancing to a later tick evicts prior-tick entries.
        let mut next_tick_key = key;
        next_tick_key.tick = 121;
        let (_fourth, hit4) = cache.encode_or_reuse(next_tick_key, &frames).unwrap();
        assert!(!hit4);
        assert_eq!(cache.len(), 1);
        assert!(cache.get(&key, &frames).is_none());
    }

    #[test]
    fn bot_killer_falls_back_to_victim_stream_with_killer_view() {
        let human_killer = ReelActorView {
            entity: 1,
            body: 101,
            has_client: true,
        };
        let human_victim = ReelActorView {
            entity: 2,
            body: 102,
            has_client: true,
        };
        let bot_killer = ReelActorView {
            entity: 3,
            body: 103,
            has_client: false,
        };
        let bot_victim = ReelActorView {
            entity: 4,
            body: 104,
            has_client: false,
        };

        assert_eq!(
            resolve_killcam_view(human_killer, human_victim),
            Some(ResolvedReelView {
                viewer_entity: 1,
                view_entity: 1,
                view_body: 101,
                used_victim_fallback: false,
            })
        );
        assert_eq!(
            resolve_killcam_view(bot_killer, human_victim),
            Some(ResolvedReelView {
                viewer_entity: 2,
                view_entity: 3,
                view_body: 103,
                used_victim_fallback: true,
            })
        );
        assert_eq!(resolve_killcam_view(bot_killer, bot_victim), None);
    }

    #[test]
    fn frames_from_replay_marks_first_sighting_create_and_subsequent_update() {
        let pose = |entity, tick_x| ReplayActorPose {
            entity,
            team: 0,
            hero: 0x29,
            position: [tick_x, 0.0, 0.0],
            yaw: 0,
            pitch: 0,
            health: 200.0,
            alive: true,
        };
        let replay = vec![
            ReplayFrame {
                tick: 10,
                actors: vec![pose(1, 1.0)],
            },
            ReplayFrame {
                tick: 12,
                actors: vec![pose(1, 2.0), pose(2, 5.0)],
            },
        ];

        let reel_frames = frames_from_replay(&replay);
        assert_eq!(reel_frames[0].records[0].op, ReelOp::Create);
        assert_eq!(reel_frames[1].records[0].op, ReelOp::Update);
        assert_eq!(reel_frames[1].records[1].op, ReelOp::Create);

        let cleared = clear_first(&reel_frames);
        assert_eq!(cleared[0].tick, 8);
        assert_eq!(
            cleared[0].records,
            vec![ReelEntityUpdate::destroy(1), ReelEntityUpdate::destroy(2)]
        );
    }
}
