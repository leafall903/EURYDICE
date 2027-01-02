//! Full-match replay stream selection, chunking, and validated keyframe seeking (`F-R12`).
//!
//! # OpenWatch Provenance & Design Trade-offs
//!
//! Adapted from OpenWatch (`LicenseRef-OpenWatch-Snapshot-1.0`, commit `45b5c2ce`):
//! - `internal/replays/stream.go` (`firstPlayerKeyframe`, `renumber`, `BuildStream`, `cutChunks`,
//!   `jsonFloat`, `manifest`): trimming the stream to the first snapshot containing player records,
//!   strictly renumbering streamed frames `1..=N`, cutting chunks of at least `chunk_seconds` that
//!   always begin at a snapshot, recording per-keyframe `{t, o}` byte offsets, and emitting strict
//!   v1 viewer manifests with decimal-point floats.
//!
//! Retained unchanged from EURYDICE (`super` / `orpheus-golden-trace`):
//! - [`super::HighlightRecorder`], [`super::HighlightRecorder::start_killcam_playback`], and
//!   [`super::HighlightPlayback::next_frame`] remain the independent in-match sequential playback
//!   path.
//! - Offline bounded chunk validation (`F-R05` in `orpheus-golden-trace::replay_chunks`) remains
//!   intact and decoupled.
//!
//! Improvements over OpenWatch:
//! - Explicit validation of truncated chunks, chunk size mismatches, SHA-256 digests, missing
//!   keyframes, non-snapshot keyframe offsets, and out-of-bounds seek targets.
//! - Lock-free [`AccessRevocationHandle`] checked on every seek, chunk load, and frame read so
//!   permission revocation immediately blocks continued stream access without affecting in-match
//!   killcam/POTG clips.
//! - Raw frame record bytes are stored directly inside chunks without a separate zstd-raw framing
//!   dependency so `orpheus-sim` keeps zero extra dependencies.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::ReplayFrame;

/// Manifest schema version matching OpenWatch `stream.go` viewer manifests.
pub const KEYFRAME_STREAM_VERSION: u32 = 1;
/// Primary replay channel ID expected by viewer manifests.
pub const PRIMARY_CHANNEL_ID: u32 = 1;
/// Fixed size in bytes of each encoded frame record header (`number`, `tick`, `len`, `records`, `step`).
pub const FRAME_HEADER_SIZE: usize = 20;
/// Bit 31 of the encoded frame number field marks a snapshot (keyframe) record.
pub const SNAPSHOT_FLAG: u32 = 1 << 31;
/// Maximum frame payload length permitted by the wire frame buffer.
pub const MAX_FRAME_PAYLOAD: usize = 0x40000 - FRAME_HEADER_SIZE;
/// Default minimum match duration per chunk in seconds (matches OpenWatch `ChunkSeconds = 10`).
pub const DEFAULT_CHUNK_SECONDS: f64 = 10.0;
/// Safety ceiling on chunks accepted inside a single manifest.
pub const MAX_MANIFEST_CHUNKS: usize = 4096;
/// Safety ceiling on keyframes accepted inside a single chunk.
pub const MAX_KEYFRAMES_PER_CHUNK: usize = 16_384;

/// Errors produced when building, validating, or seeking a full-match replay stream.
#[derive(Debug, Error, Clone, PartialEq)]
pub enum SeekError {
    #[error("replay stream contains no frames")]
    EmptyStream,
    #[error("replay stream does not start with a snapshot keyframe")]
    MissingInitialKeyframe,
    #[error("invalid chunk duration {seconds}; expected a finite positive value")]
    InvalidChunkDuration { seconds: f64 },
    #[error("frame {frame_index} has invalid step duration {step_secs}")]
    InvalidFrameStep { frame_index: usize, step_secs: f32 },
    #[error("frame {frame_index} payload length {len} exceeds maximum {MAX_FRAME_PAYLOAD}")]
    FramePayloadTooLarge { frame_index: usize, len: usize },
    #[error("unsupported replay stream manifest version {version}")]
    UnsupportedManifestVersion { version: u32 },
    #[error("manifest declares {count} chunks, exceeding limit {MAX_MANIFEST_CHUNKS}")]
    TooManyChunks { count: usize },
    #[error("chunk {hash} referenced by manifest is missing")]
    MissingChunk { hash: String },
    #[error(
        "chunk {chunk_index} is truncated: expected {expected_bytes} bytes, found {actual_bytes}"
    )]
    TruncatedChunk {
        chunk_index: usize,
        expected_bytes: usize,
        actual_bytes: usize,
    },
    #[error(
        "chunk {chunk_index} size mismatch: expected {expected_bytes} bytes, found {actual_bytes}"
    )]
    ChunkSizeMismatch {
        chunk_index: usize,
        expected_bytes: usize,
        actual_bytes: usize,
    },
    #[error("chunk {chunk_index} SHA-256 mismatch: expected {expected}, found {actual}")]
    ChecksumMismatch {
        chunk_index: usize,
        expected: String,
        actual: String,
    },
    #[error("chunk {chunk_index} missing valid keyframe: {reason}")]
    MissingKeyframe { chunk_index: usize, reason: String },
    #[error("chunk {chunk_index} declares {count} keyframes, exceeding {MAX_KEYFRAMES_PER_CHUNK}")]
    TooManyKeyframes { chunk_index: usize, count: usize },
    #[error("chunk {chunk_index} keyframe offset {offset} exceeds chunk length {chunk_len}")]
    InvalidKeyframeOffset {
        chunk_index: usize,
        offset: usize,
        chunk_len: usize,
    },
    #[error("chunk {chunk_index} invalid frame at byte offset {offset}: {reason}")]
    InvalidFrameEncoding {
        chunk_index: usize,
        offset: usize,
        reason: String,
    },
    #[error("seek target out of bounds: {target}")]
    OutOfBounds { target: String },
    #[error("replay stream access has been revoked")]
    AccessRevoked,
    #[error("numeric overflow in field {field}")]
    NumericOverflow { field: &'static str },
}

/// One frame record inside a full-match replay stream.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamFrame {
    /// Monotonic frame number without [`SNAPSHOT_FLAG`].
    pub number: u32,
    /// True when this frame is a self-contained snapshot (seekable keyframe).
    pub is_snapshot: bool,
    /// Authoritative simulation tick.
    pub tick: u32,
    /// Count of entity records carried in `payload`.
    pub record_count: u32,
    /// Match seconds elapsed since the previous frame.
    pub step_secs: f32,
    /// Opaque frame payload bytes.
    pub payload: Vec<u8>,
}

impl StreamFrame {
    /// Total encoded byte length including the 20-byte header.
    #[must_use]
    pub fn encoded_size(&self) -> usize {
        FRAME_HEADER_SIZE + self.payload.len()
    }

    /// Encodes this frame record in little-endian layout matching OpenWatch `stream.go`.
    pub fn encode_into(&self, out: &mut Vec<u8>, frame_index: usize) -> Result<(), SeekError> {
        if self.payload.len() > MAX_FRAME_PAYLOAD {
            return Err(SeekError::FramePayloadTooLarge {
                frame_index,
                len: self.payload.len(),
            });
        }
        let payload_len =
            u32::try_from(self.payload.len()).map_err(|_| SeekError::NumericOverflow {
                field: "payload_len",
            })?;
        let number =
            (self.number & !SNAPSHOT_FLAG) | if self.is_snapshot { SNAPSHOT_FLAG } else { 0 };
        out.extend_from_slice(&number.to_le_bytes());
        out.extend_from_slice(&self.tick.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&self.record_count.to_le_bytes());
        out.extend_from_slice(&self.step_secs.to_bits().to_le_bytes());
        out.extend_from_slice(&self.payload);
        Ok(())
    }

    /// Decodes a single frame record starting at `offset` within `bytes`.
    pub fn decode_at(
        bytes: &[u8],
        chunk_index: usize,
        offset: usize,
    ) -> Result<(Self, usize), SeekError> {
        let remaining = bytes.len().saturating_sub(offset);
        if remaining < FRAME_HEADER_SIZE {
            return Err(SeekError::TruncatedChunk {
                chunk_index,
                expected_bytes: offset.saturating_add(FRAME_HEADER_SIZE),
                actual_bytes: bytes.len(),
            });
        }
        let header = &bytes[offset..offset + FRAME_HEADER_SIZE];
        let raw_number = read_u32_le(header, 0)?;
        let tick = read_u32_le(header, 4)?;
        let payload_len_u32 = read_u32_le(header, 8)?;
        let record_count = read_u32_le(header, 12)?;
        let step_bits = read_u32_le(header, 16)?;
        let payload_len =
            usize::try_from(payload_len_u32).map_err(|_| SeekError::NumericOverflow {
                field: "payload_len",
            })?;
        if payload_len > MAX_FRAME_PAYLOAD {
            return Err(SeekError::InvalidFrameEncoding {
                chunk_index,
                offset,
                reason: format!("payload length {payload_len} exceeds {MAX_FRAME_PAYLOAD}"),
            });
        }
        let payload_start = offset.saturating_add(FRAME_HEADER_SIZE);
        let payload_end =
            payload_start
                .checked_add(payload_len)
                .ok_or(SeekError::NumericOverflow {
                    field: "payload_end",
                })?;
        if payload_end > bytes.len() {
            return Err(SeekError::TruncatedChunk {
                chunk_index,
                expected_bytes: payload_end,
                actual_bytes: bytes.len(),
            });
        }
        let step_secs = f32::from_bits(step_bits);
        if !step_secs.is_finite() || step_secs < 0.0 {
            return Err(SeekError::InvalidFrameEncoding {
                chunk_index,
                offset,
                reason: format!("invalid step duration {step_secs}"),
            });
        }
        let frame = Self {
            number: raw_number & !SNAPSHOT_FLAG,
            is_snapshot: (raw_number & SNAPSHOT_FLAG) != 0,
            tick,
            record_count,
            step_secs,
            payload: bytes[payload_start..payload_end].to_vec(),
        };
        Ok((frame, payload_end))
    }
}

/// Seek point inside one replay chunk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StreamKeyframe {
    /// Stream time in seconds relative to the first streamed player keyframe.
    pub time_secs: f64,
    /// Byte offset of the snapshot frame header inside the chunk payload.
    pub byte_offset: u32,
    /// Simulation tick of this keyframe.
    pub tick: u32,
    /// Renumbered 1-based frame number of this keyframe.
    pub frame_number: u32,
}

/// Manifest entry describing one contiguous replay chunk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StreamChunkDescriptor {
    pub index: usize,
    pub stream_offset: u64,
    pub start_time_secs: f64,
    pub end_time_secs: f64,
    pub start_tick: u32,
    pub end_tick: u32,
    pub first_frame_number: u32,
    pub last_frame_number: u32,
    pub byte_len: usize,
    pub sha256_hex: String,
    pub keyframes: Vec<StreamKeyframe>,
}

/// Full-match replay stream manifest metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayStreamManifest {
    pub version: u32,
    pub channel: u32,
    pub match_id: [u64; 2],
    pub total_frames: usize,
    pub total_duration_secs: f64,
    pub first_player_keyframe_index: usize,
    pub chunks: Vec<StreamChunkDescriptor>,
}

impl ReplayStreamManifest {
    /// Formats a strict version-1 viewer manifest JSON where float fields always carry a decimal point.
    #[must_use]
    pub fn to_viewer_manifest_json(&self) -> String {
        let mut out = String::new();
        // `fmt::Write` on `String` is infallible.
        let _written = write!(
            &mut out,
            "{{\"version\":{},\"match_id\":[\"{:016x}\",\"{:016x}\"],\"channels\":[{{\"channel\":{},\"chunks\":[",
            self.version, self.match_id[0], self.match_id[1], self.channel
        );
        for (idx, chunk) in self.chunks.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let _written = write!(
                &mut out,
                "{{\"offset\":{},\"time\":{},\"end\":{},\"size\":{},\"hash\":\"{}\",\"keyframes\":[",
                chunk.stream_offset,
                json_float(chunk.start_time_secs),
                json_float(chunk.end_time_secs),
                chunk.byte_len,
                chunk.sha256_hex
            );
            for (kf_idx, kf) in chunk.keyframes.iter().enumerate() {
                if kf_idx > 0 {
                    out.push(',');
                }
                let _written = write!(
                    &mut out,
                    "{{\"t\":{},\"o\":{}}}",
                    json_float(kf.time_secs),
                    kf.byte_offset
                );
            }
            out.push_str("]}");
        }
        out.push_str("]}]}");
        out
    }
}

/// Assembled replay stream containing its manifest and SHA-256-indexed chunks.
#[derive(Clone, Debug, PartialEq)]
pub struct BuiltReplayStream {
    pub manifest: ReplayStreamManifest,
    pub chunks: BTreeMap<String, Vec<u8>>,
}

impl BuiltReplayStream {
    /// Total bytes held across all encoded chunk payloads.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.chunks.values().map(Vec::len).sum()
    }
}

/// Lock-free revocation handle controlling continued reading on a [`ReplayStreamReader`].
#[derive(Clone, Debug)]
pub struct AccessRevocationHandle {
    revoked: Arc<AtomicBool>,
}

impl AccessRevocationHandle {
    #[must_use]
    pub fn new() -> Self {
        Self {
            revoked: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Immediately revokes read access for every reader linked to this handle.
    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }
}

impl Default for AccessRevocationHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// Target position accepted by [`ReplayStreamReader::seek`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SeekTarget {
    /// Seek to the latest keyframe at or before `time_secs`.
    TimeSecs(f64),
    /// Seek to the latest keyframe at or before `tick`.
    Tick(u32),
    /// Seek to the latest keyframe at or before 1-based `frame_number`.
    FrameNumber(u32),
}

/// Returns the index of the first snapshot containing more entity records than the
/// recording's initial snapshot (`0` when the count never rises).
///
/// Mirrors OpenWatch `firstPlayerKeyframe` (`internal/replays/stream.go`): a match
/// recording begins in hero select with mode/map objects, and the first player body
/// increases the snapshot's entity record count.
#[must_use]
pub fn first_player_keyframe(frames: &[StreamFrame]) -> usize {
    let mut baseline: Option<u32> = None;
    for (idx, frame) in frames.iter().enumerate() {
        if !frame.is_snapshot {
            continue;
        }
        match baseline {
            None => baseline = Some(frame.record_count),
            Some(base) if frame.record_count > base => return idx,
            Some(_) => {}
        }
    }
    0
}

/// Gives every streamed frame a strictly increasing 1-based number (`1, 2, ...`),
/// preserving snapshot flags, ticks, record counts, step durations, and payloads.
pub fn renumber_frames(frames: &[StreamFrame]) -> Result<Vec<StreamFrame>, SeekError> {
    let mut out = Vec::with_capacity(frames.len());
    for (idx, frame) in frames.iter().enumerate() {
        let number_u32 =
            u32::try_from(idx.saturating_add(1)).map_err(|_| SeekError::NumericOverflow {
                field: "frame_number",
            })?;
        if (number_u32 & SNAPSHOT_FLAG) != 0 {
            return Err(SeekError::NumericOverflow {
                field: "frame_number_snapshot_bit",
            });
        }
        out.push(StreamFrame {
            number: number_u32,
            is_snapshot: frame.is_snapshot,
            tick: frame.tick,
            record_count: frame.record_count,
            step_secs: frame.step_secs,
            payload: frame.payload.clone(),
        });
    }
    Ok(out)
}

/// Converts EURYDICE [`ReplayFrame`] poses into [`StreamFrame`] records for full-match chunking.
///
/// Marks frame `0` and every `keyframe_every`-th frame as a snapshot so the resulting stream can
/// be indexed and sought without modifying [`super::HighlightRecorder`].
#[must_use]
pub fn stream_frames_from_replay(
    frames: &[ReplayFrame],
    step_secs: f32,
    keyframe_every: usize,
) -> Vec<StreamFrame> {
    let stride = keyframe_every.max(1);
    frames
        .iter()
        .enumerate()
        .map(|(idx, frame)| {
            let mut payload = Vec::with_capacity(frame.actors.len() * 37);
            for actor in &frame.actors {
                payload.push(actor.team);
                payload.extend_from_slice(&actor.hero.to_le_bytes());
                for axis in actor.position {
                    payload.extend_from_slice(&axis.to_le_bytes());
                }
                payload.extend_from_slice(&actor.yaw.to_le_bytes());
                payload.extend_from_slice(&actor.pitch.to_le_bytes());
                payload.extend_from_slice(&actor.health.to_le_bytes());
                payload.push(u8::from(actor.alive));
            }
            let record_count = u32::try_from(frame.actors.len()).unwrap_or(u32::MAX);
            let number = u32::try_from(idx.saturating_add(1)).unwrap_or(!SNAPSHOT_FLAG);
            StreamFrame {
                number,
                is_snapshot: idx == 0 || idx % stride == 0,
                tick: frame.tick,
                record_count,
                step_secs,
                payload,
            }
        })
        .collect()
}

/// Trims from [`first_player_keyframe`], renumbers frames strictly, and cuts chunks of at least
/// `chunk_seconds` of match time (each chunk starting at a snapshot keyframe).
pub fn build_replay_stream(
    match_id: [u64; 2],
    frames: &[StreamFrame],
    chunk_seconds: f64,
) -> Result<BuiltReplayStream, SeekError> {
    if frames.is_empty() {
        return Err(SeekError::EmptyStream);
    }
    if !chunk_seconds.is_finite() || chunk_seconds <= 0.0 {
        return Err(SeekError::InvalidChunkDuration {
            seconds: chunk_seconds,
        });
    }
    let start_idx = first_player_keyframe(frames);
    let trimmed = &frames[start_idx..];
    if trimmed.is_empty() || !trimmed[0].is_snapshot {
        return Err(SeekError::MissingInitialKeyframe);
    }
    for (idx, frame) in trimmed.iter().enumerate() {
        if !frame.step_secs.is_finite() || frame.step_secs < 0.0 {
            return Err(SeekError::InvalidFrameStep {
                frame_index: idx,
                step_secs: frame.step_secs,
            });
        }
    }

    let renumbered = renumber_frames(trimmed)?;
    let (descriptors, chunks, total_duration_secs) = cut_chunks(&renumbered, chunk_seconds)?;
    let manifest = ReplayStreamManifest {
        version: KEYFRAME_STREAM_VERSION,
        channel: PRIMARY_CHANNEL_ID,
        match_id,
        total_frames: renumbered.len(),
        total_duration_secs,
        first_player_keyframe_index: start_idx,
        chunks: descriptors,
    };
    Ok(BuiltReplayStream { manifest, chunks })
}

struct PendingChunk {
    stream_offset: u64,
    start_time_secs: f64,
    end_time_secs: f64,
    start_tick: u32,
    end_tick: u32,
    first_frame_number: u32,
    last_frame_number: u32,
    keyframes: Vec<StreamKeyframe>,
    body: Vec<u8>,
}

type CutChunksOutput = (Vec<StreamChunkDescriptor>, BTreeMap<String, Vec<u8>>, f64);

fn cut_chunks(frames: &[StreamFrame], chunk_seconds: f64) -> Result<CutChunksOutput, SeekError> {
    let mut pending: Vec<PendingChunk> = Vec::new();
    let mut stream_offset: u64 = 0;
    let mut time_secs: f64 = 0.0;

    for (idx, frame) in frames.iter().enumerate() {
        let should_rotate = match pending.last() {
            None => true,
            Some(cur) => frame.is_snapshot && (time_secs - cur.start_time_secs) >= chunk_seconds,
        };
        if should_rotate {
            if let Some(prev) = pending.last_mut() {
                prev.end_time_secs = time_secs;
            }
            pending.push(PendingChunk {
                stream_offset,
                start_time_secs: time_secs,
                end_time_secs: time_secs,
                start_tick: frame.tick,
                end_tick: frame.tick,
                first_frame_number: frame.number,
                last_frame_number: frame.number,
                keyframes: Vec::new(),
                body: Vec::new(),
            });
        }
        let Some(cur) = pending.last_mut() else {
            return Err(SeekError::EmptyStream);
        };
        if frame.is_snapshot {
            let byte_offset =
                u32::try_from(cur.body.len()).map_err(|_| SeekError::NumericOverflow {
                    field: "keyframe_byte_offset",
                })?;
            cur.keyframes.push(StreamKeyframe {
                time_secs,
                byte_offset,
                tick: frame.tick,
                frame_number: frame.number,
            });
        }
        let encoded_len = frame.encoded_size();
        frame.encode_into(&mut cur.body, idx)?;
        cur.end_tick = frame.tick;
        cur.last_frame_number = frame.number;
        stream_offset = stream_offset.saturating_add(encoded_len as u64);
        time_secs += f64::from(frame.step_secs);
    }

    if let Some(last) = pending.last_mut() {
        last.end_time_secs = time_secs;
    }

    let mut descriptors = Vec::with_capacity(pending.len());
    let mut chunks = BTreeMap::new();
    for (index, item) in pending.into_iter().enumerate() {
        let hash = sha256_hex(&item.body);
        descriptors.push(StreamChunkDescriptor {
            index,
            stream_offset: item.stream_offset,
            start_time_secs: item.start_time_secs,
            end_time_secs: item.end_time_secs,
            start_tick: item.start_tick,
            end_tick: item.end_tick,
            first_frame_number: item.first_frame_number,
            last_frame_number: item.last_frame_number,
            byte_len: item.body.len(),
            sha256_hex: hash.clone(),
            keyframes: item.keyframes,
        });
        chunks.insert(hash, item.body);
    }

    Ok((descriptors, chunks, time_secs))
}

/// Validated, revocation-aware reader supporting random keyframe seeking and sequential playback.
#[derive(Clone, Debug)]
pub struct ReplayStreamReader {
    stream: BuiltReplayStream,
    access: AccessRevocationHandle,
    active_chunk_index: Option<usize>,
    active_frames: Vec<StreamFrame>,
    active_frame_cursor: usize,
}

impl ReplayStreamReader {
    /// Validates the manifest structure and binds `access` for ongoing read authorization.
    pub fn open(
        stream: BuiltReplayStream,
        access: AccessRevocationHandle,
    ) -> Result<Self, SeekError> {
        if access.is_revoked() {
            return Err(SeekError::AccessRevoked);
        }
        validate_manifest(&stream.manifest)?;
        Ok(Self {
            stream,
            access,
            active_chunk_index: None,
            active_frames: Vec::new(),
            active_frame_cursor: 0,
        })
    }

    /// Returns the underlying stream manifest.
    #[must_use]
    pub fn manifest(&self) -> &ReplayStreamManifest {
        &self.stream.manifest
    }

    /// Returns whether read permission has been revoked for this reader.
    #[must_use]
    pub fn is_revoked(&self) -> bool {
        self.access.is_revoked()
    }

    /// Seeks to the first keyframe in chunk 0 and returns that snapshot frame.
    pub fn seek_head(&mut self) -> Result<StreamFrame, SeekError> {
        self.ensure_authorized()?;
        self.seek_to_keyframe(0, 0)
    }

    /// Seeks to the final keyframe in the last chunk and returns that snapshot frame.
    pub fn seek_tail(&mut self) -> Result<StreamFrame, SeekError> {
        self.ensure_authorized()?;
        let last_chunk_idx = self
            .stream
            .manifest
            .chunks
            .len()
            .checked_sub(1)
            .ok_or(SeekError::EmptyStream)?;
        let last_kf_idx = self.stream.manifest.chunks[last_chunk_idx]
            .keyframes
            .len()
            .checked_sub(1)
            .ok_or_else(|| SeekError::MissingKeyframe {
                chunk_index: last_chunk_idx,
                reason: "chunk contains no keyframes".to_owned(),
            })?;
        self.seek_to_keyframe(last_chunk_idx, last_kf_idx)
    }

    /// Seeks to the latest keyframe at or before `target`.
    pub fn seek(&mut self, target: SeekTarget) -> Result<StreamFrame, SeekError> {
        self.ensure_authorized()?;
        let (chunk_idx, kf_idx) = self.resolve_keyframe(target)?;
        self.seek_to_keyframe(chunk_idx, kf_idx)
    }

    /// Seeks to the latest keyframe at or before `frame_number`, then steps sequentially to that
    /// exact frame number.
    pub fn seek_exact_frame(&mut self, frame_number: u32) -> Result<StreamFrame, SeekError> {
        self.ensure_authorized()?;
        let mut current = self.seek(SeekTarget::FrameNumber(frame_number))?;
        while current.number < frame_number {
            let Some(next) = self.next_frame()? else {
                return Err(SeekError::OutOfBounds {
                    target: format!("frame {frame_number}"),
                });
            };
            current = next;
        }
        Ok(current)
    }

    /// Reads the next sequential frame across chunk boundaries, returning `Ok(None)` at EOF.
    pub fn next_frame(&mut self) -> Result<Option<StreamFrame>, SeekError> {
        self.ensure_authorized()?;
        let Some(mut chunk_idx) = self.active_chunk_index else {
            return Ok(None);
        };
        loop {
            if let Some(frame) = self.active_frames.get(self.active_frame_cursor) {
                self.active_frame_cursor += 1;
                return Ok(Some(frame.clone()));
            }
            chunk_idx += 1;
            if chunk_idx >= self.stream.manifest.chunks.len() {
                return Ok(None);
            }
            self.load_chunk(chunk_idx)?;
            self.active_frame_cursor = 0;
        }
    }

    fn ensure_authorized(&self) -> Result<(), SeekError> {
        if self.access.is_revoked() {
            return Err(SeekError::AccessRevoked);
        }
        Ok(())
    }

    fn resolve_keyframe(&self, target: SeekTarget) -> Result<(usize, usize), SeekError> {
        let manifest = &self.stream.manifest;
        match target {
            SeekTarget::TimeSecs(time_secs) => {
                if !time_secs.is_finite()
                    || time_secs < 0.0
                    || time_secs > manifest.total_duration_secs
                {
                    return Err(SeekError::OutOfBounds {
                        target: format!("time {time_secs}s"),
                    });
                }
                let mut best: Option<(usize, usize)> = None;
                for (c_idx, chunk) in manifest.chunks.iter().enumerate() {
                    for (k_idx, kf) in chunk.keyframes.iter().enumerate() {
                        if kf.time_secs <= time_secs {
                            best = Some((c_idx, k_idx));
                        } else {
                            return best.ok_or_else(|| SeekError::MissingKeyframe {
                                chunk_index: c_idx,
                                reason: format!("no keyframe at or before {time_secs}s"),
                            });
                        }
                    }
                }
                best.ok_or_else(|| SeekError::MissingKeyframe {
                    chunk_index: 0,
                    reason: format!("no keyframe at or before {time_secs}s"),
                })
            }
            SeekTarget::Tick(tick) => {
                let first_tick = manifest.chunks[0].start_tick;
                let last_tick = manifest.chunks[manifest.chunks.len() - 1].end_tick;
                if tick < first_tick || tick > last_tick {
                    return Err(SeekError::OutOfBounds {
                        target: format!("tick {tick}"),
                    });
                }
                let mut best: Option<(usize, usize)> = None;
                for (c_idx, chunk) in manifest.chunks.iter().enumerate() {
                    for (k_idx, kf) in chunk.keyframes.iter().enumerate() {
                        if kf.tick <= tick {
                            best = Some((c_idx, k_idx));
                        } else {
                            return best.ok_or_else(|| SeekError::MissingKeyframe {
                                chunk_index: c_idx,
                                reason: format!("no keyframe at or before tick {tick}"),
                            });
                        }
                    }
                }
                best.ok_or_else(|| SeekError::MissingKeyframe {
                    chunk_index: 0,
                    reason: format!("no keyframe at or before tick {tick}"),
                })
            }
            SeekTarget::FrameNumber(frame_number) => {
                let total = u32::try_from(manifest.total_frames).map_err(|_| {
                    SeekError::NumericOverflow {
                        field: "total_frames",
                    }
                })?;
                if frame_number == 0 || frame_number > total {
                    return Err(SeekError::OutOfBounds {
                        target: format!("frame {frame_number}"),
                    });
                }
                let mut best: Option<(usize, usize)> = None;
                for (c_idx, chunk) in manifest.chunks.iter().enumerate() {
                    for (k_idx, kf) in chunk.keyframes.iter().enumerate() {
                        if kf.frame_number <= frame_number {
                            best = Some((c_idx, k_idx));
                        } else {
                            return best.ok_or_else(|| SeekError::MissingKeyframe {
                                chunk_index: c_idx,
                                reason: format!("no keyframe at or before frame {frame_number}"),
                            });
                        }
                    }
                }
                best.ok_or_else(|| SeekError::MissingKeyframe {
                    chunk_index: 0,
                    reason: format!("no keyframe at or before frame {frame_number}"),
                })
            }
        }
    }

    fn seek_to_keyframe(
        &mut self,
        chunk_idx: usize,
        kf_idx: usize,
    ) -> Result<StreamFrame, SeekError> {
        let kf = self.stream.manifest.chunks[chunk_idx]
            .keyframes
            .get(kf_idx)
            .cloned()
            .ok_or_else(|| SeekError::MissingKeyframe {
                chunk_index: chunk_idx,
                reason: format!("keyframe index {kf_idx} does not exist"),
            })?;
        let kf_offset =
            usize::try_from(kf.byte_offset).map_err(|_| SeekError::NumericOverflow {
                field: "keyframe_byte_offset",
            })?;
        let offsets = self.load_chunk(chunk_idx)?;
        let pos = offsets
            .iter()
            .position(|&off| off == kf_offset)
            .ok_or_else(|| SeekError::InvalidKeyframeOffset {
                chunk_index: chunk_idx,
                offset: kf_offset,
                chunk_len: self.stream.manifest.chunks[chunk_idx].byte_len,
            })?;
        let frame = self.active_frames[pos].clone();
        if !frame.is_snapshot {
            return Err(SeekError::MissingKeyframe {
                chunk_index: chunk_idx,
                reason: format!("frame at offset {kf_offset} is not marked as a snapshot"),
            });
        }
        self.active_frame_cursor = pos + 1;
        Ok(frame)
    }

    fn load_chunk(&mut self, chunk_idx: usize) -> Result<Vec<usize>, SeekError> {
        let desc =
            self.stream
                .manifest
                .chunks
                .get(chunk_idx)
                .ok_or_else(|| SeekError::OutOfBounds {
                    target: format!("chunk {chunk_idx}"),
                })?;
        let bytes =
            self.stream
                .chunks
                .get(&desc.sha256_hex)
                .ok_or_else(|| SeekError::MissingChunk {
                    hash: desc.sha256_hex.clone(),
                })?;
        if bytes.len() < desc.byte_len {
            return Err(SeekError::TruncatedChunk {
                chunk_index: chunk_idx,
                expected_bytes: desc.byte_len,
                actual_bytes: bytes.len(),
            });
        }
        if bytes.len() > desc.byte_len {
            return Err(SeekError::ChunkSizeMismatch {
                chunk_index: chunk_idx,
                expected_bytes: desc.byte_len,
                actual_bytes: bytes.len(),
            });
        }
        let actual_hash = sha256_hex(bytes);
        if actual_hash != desc.sha256_hex {
            return Err(SeekError::ChecksumMismatch {
                chunk_index: chunk_idx,
                expected: desc.sha256_hex.clone(),
                actual: actual_hash,
            });
        }

        let mut frames = Vec::new();
        let mut offsets = Vec::new();
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            let (frame, next) = StreamFrame::decode_at(bytes, chunk_idx, cursor)?;
            offsets.push(cursor);
            frames.push(frame);
            cursor = next;
        }
        if frames.is_empty() || !frames[0].is_snapshot {
            return Err(SeekError::MissingKeyframe {
                chunk_index: chunk_idx,
                reason: "chunk does not start with a snapshot frame".to_owned(),
            });
        }
        for kf in &desc.keyframes {
            let off = usize::try_from(kf.byte_offset).map_err(|_| SeekError::NumericOverflow {
                field: "keyframe_byte_offset",
            })?;
            if off >= bytes.len() {
                return Err(SeekError::InvalidKeyframeOffset {
                    chunk_index: chunk_idx,
                    offset: off,
                    chunk_len: bytes.len(),
                });
            }
            let Some(frame_idx) = offsets.iter().position(|&o| o == off) else {
                return Err(SeekError::InvalidKeyframeOffset {
                    chunk_index: chunk_idx,
                    offset: off,
                    chunk_len: bytes.len(),
                });
            };
            if !frames[frame_idx].is_snapshot {
                return Err(SeekError::MissingKeyframe {
                    chunk_index: chunk_idx,
                    reason: format!("frame at offset {off} is not marked as a snapshot"),
                });
            }
        }

        self.active_chunk_index = Some(chunk_idx);
        self.active_frames = frames;
        Ok(offsets)
    }
}

fn validate_manifest(manifest: &ReplayStreamManifest) -> Result<(), SeekError> {
    if manifest.version != KEYFRAME_STREAM_VERSION {
        return Err(SeekError::UnsupportedManifestVersion {
            version: manifest.version,
        });
    }
    if manifest.chunks.is_empty() {
        return Err(SeekError::EmptyStream);
    }
    if manifest.chunks.len() > MAX_MANIFEST_CHUNKS {
        return Err(SeekError::TooManyChunks {
            count: manifest.chunks.len(),
        });
    }
    for (idx, chunk) in manifest.chunks.iter().enumerate() {
        if chunk.keyframes.is_empty() {
            return Err(SeekError::MissingKeyframe {
                chunk_index: idx,
                reason: "chunk has zero keyframes".to_owned(),
            });
        }
        if chunk.keyframes.len() > MAX_KEYFRAMES_PER_CHUNK {
            return Err(SeekError::TooManyKeyframes {
                chunk_index: idx,
                count: chunk.keyframes.len(),
            });
        }
        if chunk.keyframes[0].byte_offset != 0 {
            return Err(SeekError::MissingKeyframe {
                chunk_index: idx,
                reason: "first keyframe must start at byte offset 0".to_owned(),
            });
        }
        let mut prev_offset = 0u32;
        let mut prev_time = -1.0_f64;
        for (kf_idx, kf) in chunk.keyframes.iter().enumerate() {
            if !kf.time_secs.is_finite() || kf.time_secs < prev_time {
                return Err(SeekError::MissingKeyframe {
                    chunk_index: idx,
                    reason: format!("keyframe {kf_idx} time regresses or is non-finite"),
                });
            }
            if kf_idx > 0 && kf.byte_offset <= prev_offset {
                return Err(SeekError::MissingKeyframe {
                    chunk_index: idx,
                    reason: format!("keyframe {kf_idx} byte offset does not strictly increase"),
                });
            }
            let off_usize =
                usize::try_from(kf.byte_offset).map_err(|_| SeekError::NumericOverflow {
                    field: "keyframe_byte_offset",
                })?;
            if off_usize >= chunk.byte_len {
                return Err(SeekError::InvalidKeyframeOffset {
                    chunk_index: idx,
                    offset: off_usize,
                    chunk_len: chunk.byte_len,
                });
            }
            prev_offset = kf.byte_offset;
            prev_time = kf.time_secs;
        }
    }
    Ok(())
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, SeekError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(SeekError::NumericOverflow {
            field: "header_u32",
        })?;
    let arr: [u8; 4] = slice.try_into().map_err(|_| SeekError::NumericOverflow {
        field: "header_u32",
    })?;
    Ok(u32::from_le_bytes(arr))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _written = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Formats a float literal with a decimal point (`"12.0"`, never `"12"`), matching OpenWatch `jsonFloat`.
fn json_float(value: f64) -> String {
    let formatted = format!("{value}");
    if formatted.contains(['.', 'e', 'E']) {
        formatted
    } else {
        format!("{formatted}.0")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_replay::{HighlightRecorder, ReplayActorPose, ReplayEvent, ReplayEventKind};

    fn make_frame(
        number: u32,
        is_snapshot: bool,
        tick: u32,
        records: u32,
        step: f32,
    ) -> StreamFrame {
        StreamFrame {
            number,
            is_snapshot,
            tick,
            record_count: records,
            step_secs: step,
            payload: vec![
                u8::try_from(tick & 0xFF).unwrap_or(0);
                usize::try_from(records * 4).unwrap_or(0)
            ],
        }
    }

    fn sample_stream() -> BuiltReplayStream {
        // First snapshot has 1 record (hero select); player joins at index 2 with 3 records.
        let frames = vec![
            make_frame(1, true, 0, 1, 0.5),
            make_frame(2, false, 1, 1, 0.5),
            make_frame(3, true, 2, 3, 2.0),
            make_frame(4, false, 3, 3, 2.0),
            make_frame(5, true, 4, 3, 2.0),
            make_frame(6, false, 5, 3, 2.0),
            make_frame(7, true, 6, 3, 2.0),
            make_frame(8, false, 7, 3, 2.0),
            make_frame(9, true, 8, 3, 2.0),
            make_frame(10, false, 9, 3, 2.0),
        ];
        build_replay_stream([0x0102_0304_0506_0708, 0x1112_1314_1516_1718], &frames, 5.0)
            .expect("sample stream builds")
    }

    #[test]
    fn first_player_keyframe_trims_hero_select_and_emits_decimal_json() {
        let stream = sample_stream();
        assert_eq!(stream.manifest.first_player_keyframe_index, 2);
        assert_eq!(stream.manifest.total_frames, 8);
        assert!(stream.manifest.chunks.len() >= 2);

        let manifest_json = stream.manifest.to_viewer_manifest_json();
        assert!(manifest_json.contains("\"version\":1"));
        assert!(manifest_json.contains("\"time\":0.0"));
        assert!(manifest_json.contains("\"t\":0.0"));
    }

    #[test]
    fn head_and_tail_seeks_match_sequential_playback() {
        let stream = sample_stream();
        let access = AccessRevocationHandle::new();
        let mut reader = ReplayStreamReader::open(stream, access).expect("open reader");

        let head = reader.seek_head().expect("seek head");
        assert_eq!(head.number, 1);
        assert!(head.is_snapshot);
        assert_eq!(head.tick, 2);

        let mut sequential = vec![head];
        while let Some(frame) = reader.next_frame().expect("read sequential") {
            sequential.push(frame);
        }
        assert_eq!(sequential.len(), 8);
        for (idx, frame) in sequential.iter().enumerate() {
            assert_eq!(frame.number, u32::try_from(idx + 1).expect("fit u32"));
        }

        let tail = reader.seek_tail().expect("seek tail");
        let matching_seq = sequential
            .iter()
            .find(|f| f.number == tail.number)
            .expect("tail exists in sequential stream");
        assert_eq!(&tail, matching_seq);

        let exact = reader.seek_exact_frame(6).expect("seek exact frame 6");
        assert_eq!(exact, sequential[5]);

        let by_time = reader
            .seek(SeekTarget::TimeSecs(4.0))
            .expect("seek by time");
        assert_eq!(by_time, sequential[2]);

        let by_tick = reader.seek(SeekTarget::Tick(7)).expect("seek by tick");
        assert_eq!(by_tick, sequential[4]);

        // Re-seeking back to head matches sequential[0].
        assert_eq!(reader.seek_head().expect("re-seek head"), sequential[0]);
    }

    #[test]
    fn rejects_truncated_chunks_out_of_bounds_and_missing_keyframes() {
        let stream = sample_stream();
        let access = AccessRevocationHandle::new();

        // Out-of-bounds seeks.
        let mut reader = ReplayStreamReader::open(stream.clone(), access.clone()).expect("open");
        assert!(matches!(
            reader.seek(SeekTarget::TimeSecs(-0.1)),
            Err(SeekError::OutOfBounds { .. })
        ));
        assert!(matches!(
            reader.seek(SeekTarget::TimeSecs(999.0)),
            Err(SeekError::OutOfBounds { .. })
        ));
        assert!(matches!(
            reader.seek(SeekTarget::Tick(999)),
            Err(SeekError::OutOfBounds { .. })
        ));
        assert!(matches!(
            reader.seek(SeekTarget::FrameNumber(0)),
            Err(SeekError::OutOfBounds { .. })
        ));
        assert!(matches!(
            reader.seek(SeekTarget::FrameNumber(999)),
            Err(SeekError::OutOfBounds { .. })
        ));

        // Truncated chunk.
        let mut truncated = stream.clone();
        let first_hash = truncated.manifest.chunks[0].sha256_hex.clone();
        if let Some(bytes) = truncated.chunks.get_mut(&first_hash) {
            bytes.truncate(bytes.len().saturating_sub(5));
        }
        let mut trunc_reader = ReplayStreamReader::open(truncated, access.clone()).expect("open");
        assert!(matches!(
            trunc_reader.seek_head(),
            Err(SeekError::TruncatedChunk { chunk_index: 0, .. })
        ));

        // Missing keyframe list in manifest.
        let mut no_kf = stream.clone();
        no_kf.manifest.chunks[0].keyframes.clear();
        assert!(matches!(
            ReplayStreamReader::open(no_kf, access.clone()),
            Err(SeekError::MissingKeyframe { chunk_index: 0, .. })
        ));

        // Keyframe pointing to non-zero start offset in manifest.
        let mut bad_start_kf = stream.clone();
        bad_start_kf.manifest.chunks[0].keyframes[0].byte_offset = 4;
        assert!(matches!(
            ReplayStreamReader::open(bad_start_kf, access.clone()),
            Err(SeekError::MissingKeyframe { chunk_index: 0, .. })
        ));

        // Checksum mismatch when content is mutated without changing length.
        let mut corrupted = stream.clone();
        if let Some(bytes) = corrupted.chunks.get_mut(&first_hash) {
            let last = bytes.len() - 1;
            bytes[last] ^= 0xFF;
        }
        let mut corrupt_reader = ReplayStreamReader::open(corrupted, access.clone()).expect("open");
        assert!(matches!(
            corrupt_reader.seek_head(),
            Err(SeekError::ChecksumMismatch { chunk_index: 0, .. })
        ));

        // Missing initial snapshot rejected at build time.
        let no_snap = vec![make_frame(1, false, 0, 1, 1.0)];
        assert!(matches!(
            build_replay_stream([1, 2], &no_snap, 5.0),
            Err(SeekError::MissingInitialKeyframe)
        ));

        // Non-snapshot keyframe offset inside chunk rejected during load.
        let mut non_snap_kf = stream;
        let second_frame_offset = non_snap_kf.manifest.chunks[0].keyframes[0].byte_offset
            + u32::try_from(make_frame(3, true, 2, 3, 2.0).encoded_size()).expect("fit u32");
        non_snap_kf.manifest.chunks[0]
            .keyframes
            .push(StreamKeyframe {
                time_secs: 2.0,
                byte_offset: second_frame_offset,
                tick: 3,
                frame_number: 2,
            });
        non_snap_kf.manifest.chunks[0]
            .keyframes
            .sort_by_key(|k| k.byte_offset);
        let mut non_snap_reader = ReplayStreamReader::open(non_snap_kf, access).expect("open");
        assert!(matches!(
            non_snap_reader.seek_head(),
            Err(SeekError::MissingKeyframe { chunk_index: 0, .. })
        ));
    }

    #[test]
    fn permission_revocation_blocks_reading_without_affecting_old_clips() {
        // Prepare an old in-match HighlightRecorder killcam clip.
        let mut recorder = HighlightRecorder::default();
        for t in (0..=40).step_by(2) {
            recorder.record_frame(
                t,
                vec![
                    ReplayActorPose {
                        entity: 1,
                        team: 0,
                        hero: 0x29,
                        position: [0.0, 0.0, 0.0],
                        yaw: 0,
                        pitch: 0,
                        health: 200.0,
                        alive: true,
                    },
                    ReplayActorPose {
                        entity: 2,
                        team: 1,
                        hero: 0x6e,
                        position: [5.0, 0.0, 0.0],
                        yaw: 0,
                        pitch: 0,
                        health: 0.0,
                        alive: false,
                    },
                ],
            );
        }
        recorder.record_event(ReplayEvent {
            tick: 40,
            kind: ReplayEventKind::Elimination {
                killer: 1,
                victim: 2,
                critical: false,
                environmental: false,
                ult_shutdown: false,
                lifesaver: false,
                distance: 5.0,
            },
        });

        let mut old_clip = recorder.start_killcam_playback(2).expect("killcam clip");
        let stream = sample_stream();
        let access = AccessRevocationHandle::new();
        let mut reader = ReplayStreamReader::open(stream, access.clone()).expect("open reader");

        assert!(reader.seek_head().is_ok());
        assert!(reader.next_frame().expect("read before revoke").is_some());

        // Revoke permission mid-stream.
        access.revoke();
        assert!(reader.is_revoked());
        assert_eq!(reader.next_frame(), Err(SeekError::AccessRevoked));
        assert_eq!(reader.seek_head(), Err(SeekError::AccessRevoked));
        assert_eq!(reader.seek_tail(), Err(SeekError::AccessRevoked));
        assert_eq!(
            reader.seek(SeekTarget::Tick(4)),
            Err(SeekError::AccessRevoked)
        );

        // Old in-match killcam clip continues playing normally.
        let mut frames_read = 0usize;
        while old_clip.next_frame().is_some() {
            frames_read += 1;
        }
        assert!(old_clip.is_finished());
        assert!(frames_read > 0);
    }

    #[test]
    fn bridges_replay_frames_into_seekable_stream() {
        let frames: Vec<ReplayFrame> = (0..10u32)
            .map(|i| ReplayFrame {
                tick: i * 2,
                actors: vec![ReplayActorPose {
                    entity: 1,
                    team: 0,
                    hero: 0x29,
                    position: [i as f64, 0.0, 0.0],
                    yaw: 0,
                    pitch: 0,
                    health: 200.0,
                    alive: true,
                }],
            })
            .collect();
        let stream_frames = stream_frames_from_replay(&frames, 0.5, 3);
        let built = build_replay_stream([0xA, 0xB], &stream_frames, 2.0).expect("build stream");
        let mut reader =
            ReplayStreamReader::open(built, AccessRevocationHandle::new()).expect("open reader");
        assert_eq!(reader.seek_head().expect("head").tick, 0);
        assert_eq!(reader.seek_tail().expect("tail").tick, 18);
    }
}
