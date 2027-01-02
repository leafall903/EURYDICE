//! Bounded, versioned, checksummed offline chunked replay container and corruption boundary reader.
//!
//! Provenance (F-R05 / #64):
//! - Adapted design concepts from OpenWatch `internal/game/reel/replay.go` (`startWriter`),
//!   `internal/game/reel/file.go` (`WriteCompressed`, `writeRecord`), and
//!   `internal/game/reel/compress_test.go` (`TestACompressedReelReadsBackAsTheSameFrames`)
//!   (`OpenWatch Snapshot License 1.0`, commit `45b5c2ce`):
//!   bounded frame/payload caps, sequential framed records, header-first streaming layout,
//!   and explicit readback-equivalence verification.
//! - Intentionally NOT ported from OpenWatch: a single unframed zlib stream after the file
//!   header (where a truncated tail or bit-flip invalidates the entire remainder without
//!   identifying a chunk index) and Go goroutine/channel writer plumbing.
//! - Retained from EURYDICE: `HighlightRecorder` short-term in-memory lookback ring
//!   (`orpheus-sim::game_replay`) and both Golden trace formats (`orpheus.golden.v1` and
//!   `orpheus.golden.v2`) remain untouched.

use std::fmt;

use sha2::{Digest, Sha256};

/// Magic bytes identifying a chunked offline replay file header (8 bytes).
pub const FILE_MAGIC: &[u8; 8] = b"ORPREPLY";

/// Magic bytes identifying an individual replay chunk header (4 bytes).
pub const CHUNK_MAGIC: &[u8; 4] = b"RCHK";

/// Supported container format version.
pub const CHUNK_FORMAT_VERSION: u16 = 1;

/// Uncompressed raw record payload codec identifier.
pub const CODEC_RAW: u16 = 0;

/// Fixed byte length of the container file header.
pub const FILE_HEADER_SIZE: usize = 32;

/// Fixed byte length of each chunk frame header.
pub const CHUNK_HEADER_SIZE: usize = 56;

/// Fixed byte length of each encoded record header inside a chunk payload.
pub const RECORD_HEADER_SIZE: usize = 16;

/// Absolute upper bound on any chunk payload size (1 MiB) regardless of file header claims.
pub const HARD_MAX_CHUNK_BYTES: u32 = 1 << 20;

/// Absolute upper bound on records allowed inside a single chunk.
pub const HARD_MAX_RECORDS_PER_CHUNK: u32 = 16_384;

/// Absolute upper bound on a single record's `kind` UTF-8 byte length.
pub const HARD_MAX_RECORD_KIND_BYTES: u32 = 256;

/// Absolute upper bound on a single record's opaque `body` byte length (256 KiB).
pub const HARD_MAX_RECORD_BODY_BYTES: u32 = 1 << 18;

/// Chunking configuration supplied when encoding offline replay records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkConfig {
    pub max_chunk_bytes: u32,
    pub max_records_per_chunk: u32,
    pub max_record_body_bytes: u32,
}

impl Default for ChunkConfig {
    fn default() -> Self {
        Self {
            max_chunk_bytes: 64 * 1024,
            max_records_per_chunk: 512,
            max_record_body_bytes: 32 * 1024,
        }
    }
}

impl ChunkConfig {
    /// Validate that all configured limits are non-zero and within hard safety caps.
    pub fn validate(self) -> Result<(), ReplayChunkError> {
        if self.max_chunk_bytes == 0 || self.max_chunk_bytes > HARD_MAX_CHUNK_BYTES {
            return Err(ReplayChunkError::InvalidLimit {
                field: "max_chunk_bytes",
                value: self.max_chunk_bytes,
                max: HARD_MAX_CHUNK_BYTES,
            });
        }
        if self.max_records_per_chunk == 0
            || self.max_records_per_chunk > HARD_MAX_RECORDS_PER_CHUNK
        {
            return Err(ReplayChunkError::InvalidLimit {
                field: "max_records_per_chunk",
                value: self.max_records_per_chunk,
                max: HARD_MAX_RECORDS_PER_CHUNK,
            });
        }
        if self.max_record_body_bytes == 0
            || self.max_record_body_bytes > HARD_MAX_RECORD_BODY_BYTES
            || self.max_record_body_bytes > self.max_chunk_bytes
        {
            return Err(ReplayChunkError::InvalidLimit {
                field: "max_record_body_bytes",
                value: self.max_record_body_bytes,
                max: HARD_MAX_RECORD_BODY_BYTES.min(self.max_chunk_bytes),
            });
        }
        Ok(())
    }
}

/// Validated container file header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayFileHeader {
    pub version: u16,
    pub codec: u16,
    pub flags: u32,
    pub max_chunk_bytes: u32,
    pub max_records_per_chunk: u32,
}

/// Single semantic record stored inside a chunked offline replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayRecord {
    pub tick: u32,
    pub sequence: u32,
    pub kind: String,
    pub body: Vec<u8>,
}

/// Metadata header of a verified replay chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkHeader {
    pub chunk_index: u32,
    pub first_tick: u32,
    pub last_tick: u32,
    pub record_count: u32,
    pub payload_len: u32,
    pub sha256: [u8; 32],
}

/// A fully validated, checksum-verified chunk and its decoded records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedChunk {
    pub header: ChunkHeader,
    pub records: Vec<ReplayRecord>,
}

/// Specific corruption or truncation failure bound to a chunk index and byte offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkBoundaryError {
    pub chunk_index: u32,
    pub byte_offset: usize,
    pub kind: ChunkFailureKind,
}

impl fmt::Display for ChunkBoundaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "chunk {} at byte offset {}: {}",
            self.chunk_index, self.byte_offset, self.kind
        )
    }
}

impl std::error::Error for ChunkBoundaryError {}

/// Reason a single chunk failed boundary validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChunkFailureKind {
    TruncatedHeader {
        available: usize,
        required: usize,
    },
    BadMagic {
        found: [u8; 4],
    },
    ChunkIndexMismatch {
        expected: u32,
        found: u32,
    },
    TickRangeInvalid {
        first_tick: u32,
        last_tick: u32,
    },
    TickRegressed {
        previous_tick: u32,
        found_tick: u32,
    },
    RecordCountExceedsLimit {
        found: u32,
        max: u32,
    },
    PayloadLengthExceedsLimit {
        found: u32,
        max: u32,
    },
    TruncatedPayload {
        available: usize,
        required: usize,
    },
    ChecksumMismatch,
    MalformedRecord {
        record_index: u32,
        reason: &'static str,
    },
    RecordLengthExceedsLimit {
        record_index: u32,
        field: &'static str,
        found: u32,
        max: u32,
    },
    RecordCountMismatch {
        declared: u32,
        trailing_bytes: usize,
    },
    RecordTickOutOfRange {
        record_index: u32,
        tick: u32,
        first_tick: u32,
        last_tick: u32,
    },
}

impl fmt::Display for ChunkFailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader {
                available,
                required,
            } => write!(
                f,
                "truncated chunk header ({available} of {required} bytes)"
            ),
            Self::BadMagic { found } => write!(f, "invalid chunk magic {found:?}"),
            Self::ChunkIndexMismatch { expected, found } => {
                write!(
                    f,
                    "chunk index mismatch (expected {expected}, found {found})"
                )
            }
            Self::TickRangeInvalid {
                first_tick,
                last_tick,
            } => write!(f, "invalid chunk tick range [{first_tick}, {last_tick}]"),
            Self::TickRegressed {
                previous_tick,
                found_tick,
            } => write!(f, "tick regressed from {previous_tick} to {found_tick}"),
            Self::RecordCountExceedsLimit { found, max } => {
                write!(f, "record count {found} exceeds limit {max}")
            }
            Self::PayloadLengthExceedsLimit { found, max } => {
                write!(f, "payload length {found} exceeds limit {max}")
            }
            Self::TruncatedPayload {
                available,
                required,
            } => write!(
                f,
                "truncated chunk payload ({available} of {required} bytes)"
            ),
            Self::ChecksumMismatch => f.write_str("chunk SHA-256 checksum mismatch"),
            Self::MalformedRecord {
                record_index,
                reason,
            } => write!(f, "record {record_index}: {reason}"),
            Self::RecordLengthExceedsLimit {
                record_index,
                field,
                found,
                max,
            } => write!(
                f,
                "record {record_index} {field} length {found} exceeds limit {max}"
            ),
            Self::RecordCountMismatch {
                declared,
                trailing_bytes,
            } => write!(
                f,
                "declared {declared} records left {trailing_bytes} trailing payload bytes"
            ),
            Self::RecordTickOutOfRange {
                record_index,
                tick,
                first_tick,
                last_tick,
            } => write!(
                f,
                "record {record_index} tick {tick} outside chunk range [{first_tick}, {last_tick}]"
            ),
        }
    }
}

/// Top-level error returned by chunked offline replay encoding or decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayChunkError {
    TruncatedFileHeader {
        available: usize,
        required: usize,
    },
    BadFileMagic {
        found: [u8; 8],
    },
    UnsupportedVersion {
        found: u16,
        supported: u16,
    },
    UnsupportedCodec {
        found: u16,
    },
    InvalidFlags {
        found: u32,
    },
    InvalidReservedField,
    InvalidLimit {
        field: &'static str,
        value: u32,
        max: u32,
    },
    RecordTooLarge {
        record_index: usize,
        encoded_bytes: usize,
        max_chunk_bytes: u32,
    },
    RecordKindTooLarge {
        record_index: usize,
        bytes: usize,
        max: u32,
    },
    RecordBodyTooLarge {
        record_index: usize,
        bytes: usize,
        max: u32,
    },
    RecordTickRegressed {
        record_index: usize,
        previous_tick: u32,
        found_tick: u32,
    },
    ChunkCountOverflow,
    ChunkBoundary(ChunkBoundaryError),
}

impl fmt::Display for ReplayChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedFileHeader {
                available,
                required,
            } => write!(
                f,
                "truncated replay file header ({available} of {required} bytes)"
            ),
            Self::BadFileMagic { found } => write!(f, "invalid replay file magic {found:?}"),
            Self::UnsupportedVersion { found, supported } => write!(
                f,
                "unsupported replay chunk version {found} (supported: {supported})"
            ),
            Self::UnsupportedCodec { found } => {
                write!(f, "unsupported replay chunk codec {found}")
            }
            Self::InvalidFlags { found } => {
                write!(f, "unsupported replay file header flags {found:#x}")
            }
            Self::InvalidReservedField => {
                f.write_str("non-zero reserved field in replay file header")
            }
            Self::InvalidLimit { field, value, max } => {
                write!(f, "invalid {field} limit {value} (allowed: 1..={max})")
            }
            Self::RecordTooLarge {
                record_index,
                encoded_bytes,
                max_chunk_bytes,
            } => write!(
                f,
                "record {record_index} encodes to {encoded_bytes} bytes (max chunk {max_chunk_bytes})"
            ),
            Self::RecordKindTooLarge {
                record_index,
                bytes,
                max,
            } => write!(f, "record {record_index} kind is {bytes} bytes (max {max})"),
            Self::RecordBodyTooLarge {
                record_index,
                bytes,
                max,
            } => write!(f, "record {record_index} body is {bytes} bytes (max {max})"),
            Self::RecordTickRegressed {
                record_index,
                previous_tick,
                found_tick,
            } => write!(
                f,
                "record {record_index} tick regressed from {previous_tick} to {found_tick}"
            ),
            Self::ChunkCountOverflow => f.write_str("chunk index overflowed u32"),
            Self::ChunkBoundary(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for ReplayChunkError {}

/// Result of prefix-tolerant decoding (`decode_prefix`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedReplay {
    pub header: ReplayFileHeader,
    pub chunks: Vec<DecodedChunk>,
    pub accepted_bytes: usize,
    pub tail_error: Option<ChunkBoundaryError>,
}

impl DecodedReplay {
    /// Flatten all records from complete, checksum-verified prefix chunks in order.
    pub fn records(&self) -> Vec<ReplayRecord> {
        let total = self.chunks.iter().map(|c| c.records.len()).sum();
        let mut out = Vec::with_capacity(total);
        for chunk in &self.chunks {
            out.extend(chunk.records.iter().cloned());
        }
        out
    }
}

/// Encode ordered replay records into a bounded, versioned, checksummed chunk stream.
pub fn encode_chunks(
    records: &[ReplayRecord],
    config: ChunkConfig,
) -> Result<Vec<u8>, ReplayChunkError> {
    config.validate()?;
    let mut out = Vec::with_capacity(FILE_HEADER_SIZE);
    write_file_header(&mut out, config);

    let max_chunk_bytes =
        usize::try_from(config.max_chunk_bytes).map_err(|_| ReplayChunkError::InvalidLimit {
            field: "max_chunk_bytes",
            value: config.max_chunk_bytes,
            max: HARD_MAX_CHUNK_BYTES,
        })?;
    let max_records = usize::try_from(config.max_records_per_chunk).map_err(|_| {
        ReplayChunkError::InvalidLimit {
            field: "max_records_per_chunk",
            value: config.max_records_per_chunk,
            max: HARD_MAX_RECORDS_PER_CHUNK,
        }
    })?;

    let mut chunk_index: u32 = 0;
    let mut chunk_payload: Vec<u8> = Vec::new();
    let mut chunk_first_tick: u32 = 0;
    let mut chunk_last_tick: u32 = 0;
    let mut chunk_record_count: u32 = 0;
    let mut previous_tick: Option<u32> = None;

    for (idx, record) in records.iter().enumerate() {
        if let Some(prev) = previous_tick {
            if record.tick < prev {
                return Err(ReplayChunkError::RecordTickRegressed {
                    record_index: idx,
                    previous_tick: prev,
                    found_tick: record.tick,
                });
            }
        }
        previous_tick = Some(record.tick);

        let kind_bytes = record.kind.as_bytes();
        if kind_bytes.len() > usize::try_from(HARD_MAX_RECORD_KIND_BYTES).unwrap_or(usize::MAX) {
            return Err(ReplayChunkError::RecordKindTooLarge {
                record_index: idx,
                bytes: kind_bytes.len(),
                max: HARD_MAX_RECORD_KIND_BYTES,
            });
        }
        if record.body.len() > usize::try_from(config.max_record_body_bytes).unwrap_or(usize::MAX) {
            return Err(ReplayChunkError::RecordBodyTooLarge {
                record_index: idx,
                bytes: record.body.len(),
                max: config.max_record_body_bytes,
            });
        }

        let encoded_len = RECORD_HEADER_SIZE
            .checked_add(kind_bytes.len())
            .and_then(|n| n.checked_add(record.body.len()))
            .ok_or(ReplayChunkError::RecordTooLarge {
                record_index: idx,
                encoded_bytes: usize::MAX,
                max_chunk_bytes: config.max_chunk_bytes,
            })?;
        if encoded_len > max_chunk_bytes {
            return Err(ReplayChunkError::RecordTooLarge {
                record_index: idx,
                encoded_bytes: encoded_len,
                max_chunk_bytes: config.max_chunk_bytes,
            });
        }

        let would_exceed_bytes = chunk_payload
            .len()
            .checked_add(encoded_len)
            .is_none_or(|n| n > max_chunk_bytes);
        let would_exceed_count =
            usize::try_from(chunk_record_count).unwrap_or(usize::MAX) >= max_records;

        if chunk_record_count > 0 && (would_exceed_bytes || would_exceed_count) {
            flush_chunk(
                &mut out,
                chunk_index,
                chunk_first_tick,
                chunk_last_tick,
                chunk_record_count,
                &chunk_payload,
            )?;
            chunk_index = chunk_index
                .checked_add(1)
                .ok_or(ReplayChunkError::ChunkCountOverflow)?;
            chunk_payload.clear();
            chunk_record_count = 0;
        }

        if chunk_record_count == 0 {
            chunk_first_tick = record.tick;
        }
        chunk_last_tick = record.tick;
        chunk_record_count = chunk_record_count
            .checked_add(1)
            .ok_or(ReplayChunkError::ChunkCountOverflow)?;
        encode_record(&mut chunk_payload, record)?;
    }

    if chunk_record_count > 0 {
        flush_chunk(
            &mut out,
            chunk_index,
            chunk_first_tick,
            chunk_last_tick,
            chunk_record_count,
            &chunk_payload,
        )?;
    }

    Ok(out)
}

/// Strictly decode all chunks, rejecting any header error, truncation, or corruption.
pub fn decode_strict(bytes: &[u8]) -> Result<Vec<ReplayRecord>, ReplayChunkError> {
    let decoded = decode_prefix(bytes)?;
    if let Some(err) = decoded.tail_error {
        return Err(ReplayChunkError::ChunkBoundary(err));
    }
    Ok(decoded.records())
}

/// Validate the file header strictly and decode every complete, checksum-verified prefix chunk.
///
/// If the tail is truncated or corrupted, all earlier verified chunks are preserved and
/// `tail_error` reports the exact failing `chunk_index` and `byte_offset`.
pub fn decode_prefix(bytes: &[u8]) -> Result<DecodedReplay, ReplayChunkError> {
    let header = parse_file_header(bytes)?;
    let mut offset = FILE_HEADER_SIZE;
    let mut chunk_index: u32 = 0;
    let mut previous_last_tick: Option<u32> = None;
    let mut chunks = Vec::new();
    let mut tail_error = None;

    while offset < bytes.len() {
        match parse_next_chunk(
            &bytes[offset..],
            offset,
            chunk_index,
            header,
            previous_last_tick,
        ) {
            Ok((chunk, consumed)) => {
                previous_last_tick = Some(chunk.header.last_tick);
                offset += consumed;
                chunk_index = match chunk_index.checked_add(1) {
                    Some(next) => next,
                    None => {
                        return Err(ReplayChunkError::ChunkCountOverflow);
                    }
                };
                chunks.push(chunk);
            }
            Err(err) => {
                tail_error = Some(err);
                break;
            }
        }
    }

    Ok(DecodedReplay {
        header,
        chunks,
        accepted_bytes: offset,
        tail_error,
    })
}

fn write_file_header(out: &mut Vec<u8>, config: ChunkConfig) {
    out.extend_from_slice(FILE_MAGIC);
    out.extend_from_slice(&CHUNK_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&CODEC_RAW.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // flags (reserved)
    out.extend_from_slice(&config.max_chunk_bytes.to_le_bytes());
    out.extend_from_slice(&config.max_records_per_chunk.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes()); // reserved
}

fn parse_file_header(bytes: &[u8]) -> Result<ReplayFileHeader, ReplayChunkError> {
    if bytes.len() < FILE_HEADER_SIZE {
        return Err(ReplayChunkError::TruncatedFileHeader {
            available: bytes.len(),
            required: FILE_HEADER_SIZE,
        });
    }
    let mut magic = [0u8; 8];
    magic.copy_from_slice(&bytes[0..8]);
    if &magic != FILE_MAGIC {
        return Err(ReplayChunkError::BadFileMagic { found: magic });
    }
    let version = read_u16_le(bytes, 8);
    if version != CHUNK_FORMAT_VERSION {
        return Err(ReplayChunkError::UnsupportedVersion {
            found: version,
            supported: CHUNK_FORMAT_VERSION,
        });
    }
    let codec = read_u16_le(bytes, 10);
    if codec != CODEC_RAW {
        return Err(ReplayChunkError::UnsupportedCodec { found: codec });
    }
    let flags = read_u32_le(bytes, 12);
    if flags != 0 {
        return Err(ReplayChunkError::InvalidFlags { found: flags });
    }
    let max_chunk_bytes = read_u32_le(bytes, 16);
    if max_chunk_bytes == 0 || max_chunk_bytes > HARD_MAX_CHUNK_BYTES {
        return Err(ReplayChunkError::InvalidLimit {
            field: "max_chunk_bytes",
            value: max_chunk_bytes,
            max: HARD_MAX_CHUNK_BYTES,
        });
    }
    let max_records_per_chunk = read_u32_le(bytes, 20);
    if max_records_per_chunk == 0 || max_records_per_chunk > HARD_MAX_RECORDS_PER_CHUNK {
        return Err(ReplayChunkError::InvalidLimit {
            field: "max_records_per_chunk",
            value: max_records_per_chunk,
            max: HARD_MAX_RECORDS_PER_CHUNK,
        });
    }
    let reserved = read_u64_le(bytes, 24);
    if reserved != 0 {
        return Err(ReplayChunkError::InvalidReservedField);
    }
    Ok(ReplayFileHeader {
        version,
        codec,
        flags,
        max_chunk_bytes,
        max_records_per_chunk,
    })
}

fn flush_chunk(
    out: &mut Vec<u8>,
    chunk_index: u32,
    first_tick: u32,
    last_tick: u32,
    record_count: u32,
    payload: &[u8],
) -> Result<(), ReplayChunkError> {
    let payload_len = u32::try_from(payload.len()).map_err(|_| ReplayChunkError::InvalidLimit {
        field: "max_chunk_bytes",
        value: u32::MAX,
        max: HARD_MAX_CHUNK_BYTES,
    })?;
    let digest = chunk_sha256(
        chunk_index,
        first_tick,
        last_tick,
        record_count,
        payload_len,
        payload,
    );
    out.extend_from_slice(CHUNK_MAGIC);
    out.extend_from_slice(&chunk_index.to_le_bytes());
    out.extend_from_slice(&first_tick.to_le_bytes());
    out.extend_from_slice(&last_tick.to_le_bytes());
    out.extend_from_slice(&record_count.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(&digest);
    out.extend_from_slice(payload);
    Ok(())
}

fn encode_record(out: &mut Vec<u8>, record: &ReplayRecord) -> Result<(), ReplayChunkError> {
    let kind_bytes = record.kind.as_bytes();
    let kind_len = u32::try_from(kind_bytes.len()).map_err(|_| ReplayChunkError::InvalidLimit {
        field: "record_kind_bytes",
        value: u32::MAX,
        max: HARD_MAX_RECORD_KIND_BYTES,
    })?;
    let body_len =
        u32::try_from(record.body.len()).map_err(|_| ReplayChunkError::InvalidLimit {
            field: "max_record_body_bytes",
            value: u32::MAX,
            max: HARD_MAX_RECORD_BODY_BYTES,
        })?;
    out.extend_from_slice(&record.tick.to_le_bytes());
    out.extend_from_slice(&record.sequence.to_le_bytes());
    out.extend_from_slice(&kind_len.to_le_bytes());
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(kind_bytes);
    out.extend_from_slice(&record.body);
    Ok(())
}

fn parse_next_chunk(
    rest: &[u8],
    byte_offset: usize,
    expected_index: u32,
    file_header: ReplayFileHeader,
    previous_last_tick: Option<u32>,
) -> Result<(DecodedChunk, usize), ChunkBoundaryError> {
    let boundary = |kind| ChunkBoundaryError {
        chunk_index: expected_index,
        byte_offset,
        kind,
    };

    if rest.len() < CHUNK_HEADER_SIZE {
        return Err(boundary(ChunkFailureKind::TruncatedHeader {
            available: rest.len(),
            required: CHUNK_HEADER_SIZE,
        }));
    }

    let mut magic = [0u8; 4];
    magic.copy_from_slice(&rest[0..4]);
    if &magic != CHUNK_MAGIC {
        return Err(boundary(ChunkFailureKind::BadMagic { found: magic }));
    }

    let chunk_index = read_u32_le(rest, 4);
    if chunk_index != expected_index {
        return Err(boundary(ChunkFailureKind::ChunkIndexMismatch {
            expected: expected_index,
            found: chunk_index,
        }));
    }

    let first_tick = read_u32_le(rest, 8);
    let last_tick = read_u32_le(rest, 12);
    if last_tick < first_tick {
        return Err(boundary(ChunkFailureKind::TickRangeInvalid {
            first_tick,
            last_tick,
        }));
    }
    if let Some(prev) = previous_last_tick {
        if first_tick < prev {
            return Err(boundary(ChunkFailureKind::TickRegressed {
                previous_tick: prev,
                found_tick: first_tick,
            }));
        }
    }

    let record_count = read_u32_le(rest, 16);
    if record_count > file_header.max_records_per_chunk {
        return Err(boundary(ChunkFailureKind::RecordCountExceedsLimit {
            found: record_count,
            max: file_header.max_records_per_chunk,
        }));
    }

    let payload_len = read_u32_le(rest, 20);
    if payload_len > file_header.max_chunk_bytes {
        return Err(boundary(ChunkFailureKind::PayloadLengthExceedsLimit {
            found: payload_len,
            max: file_header.max_chunk_bytes,
        }));
    }

    let mut expected_sha = [0u8; 32];
    expected_sha.copy_from_slice(&rest[24..56]);

    let payload_len_usize = usize::try_from(payload_len).map_err(|_| {
        boundary(ChunkFailureKind::PayloadLengthExceedsLimit {
            found: payload_len,
            max: file_header.max_chunk_bytes,
        })
    })?;
    let available_payload = rest.len() - CHUNK_HEADER_SIZE;
    if available_payload < payload_len_usize {
        return Err(boundary(ChunkFailureKind::TruncatedPayload {
            available: available_payload,
            required: payload_len_usize,
        }));
    }

    let payload = &rest[CHUNK_HEADER_SIZE..CHUNK_HEADER_SIZE + payload_len_usize];
    let actual_sha = chunk_sha256(
        chunk_index,
        first_tick,
        last_tick,
        record_count,
        payload_len,
        payload,
    );
    if actual_sha != expected_sha {
        return Err(boundary(ChunkFailureKind::ChecksumMismatch));
    }

    // Bound pre-allocation by both the declared record count and what can physically fit.
    let max_possible_records = payload_len_usize / RECORD_HEADER_SIZE;
    let initial_cap = usize::try_from(record_count)
        .unwrap_or(0)
        .min(max_possible_records);
    let mut records = Vec::with_capacity(initial_cap);
    let mut cursor = 0usize;
    let mut prev_record_tick: Option<u32> = None;

    for record_index in 0..record_count {
        let remaining = payload.len() - cursor;
        if remaining < RECORD_HEADER_SIZE {
            return Err(boundary(ChunkFailureKind::MalformedRecord {
                record_index,
                reason: "truncated record header",
            }));
        }
        let tick = read_u32_le(payload, cursor);
        let sequence = read_u32_le(payload, cursor + 4);
        let kind_len = read_u32_le(payload, cursor + 8);
        let body_len = read_u32_le(payload, cursor + 12);
        cursor += RECORD_HEADER_SIZE;

        if kind_len > HARD_MAX_RECORD_KIND_BYTES {
            return Err(boundary(ChunkFailureKind::RecordLengthExceedsLimit {
                record_index,
                field: "kind",
                found: kind_len,
                max: HARD_MAX_RECORD_KIND_BYTES,
            }));
        }
        if body_len > HARD_MAX_RECORD_BODY_BYTES {
            return Err(boundary(ChunkFailureKind::RecordLengthExceedsLimit {
                record_index,
                field: "body",
                found: body_len,
                max: HARD_MAX_RECORD_BODY_BYTES,
            }));
        }

        let kind_len_usize = usize::try_from(kind_len).map_err(|_| {
            boundary(ChunkFailureKind::RecordLengthExceedsLimit {
                record_index,
                field: "kind",
                found: kind_len,
                max: HARD_MAX_RECORD_KIND_BYTES,
            })
        })?;
        let body_len_usize = usize::try_from(body_len).map_err(|_| {
            boundary(ChunkFailureKind::RecordLengthExceedsLimit {
                record_index,
                field: "body",
                found: body_len,
                max: HARD_MAX_RECORD_BODY_BYTES,
            })
        })?;
        let total_var = kind_len_usize.checked_add(body_len_usize).ok_or_else(|| {
            boundary(ChunkFailureKind::MalformedRecord {
                record_index,
                reason: "record length overflow",
            })
        })?;
        if payload.len() - cursor < total_var {
            return Err(boundary(ChunkFailureKind::MalformedRecord {
                record_index,
                reason: "truncated record body",
            }));
        }

        if tick < first_tick || tick > last_tick {
            return Err(boundary(ChunkFailureKind::RecordTickOutOfRange {
                record_index,
                tick,
                first_tick,
                last_tick,
            }));
        }
        if let Some(prev) = prev_record_tick {
            if tick < prev {
                return Err(boundary(ChunkFailureKind::TickRegressed {
                    previous_tick: prev,
                    found_tick: tick,
                }));
            }
        }
        prev_record_tick = Some(tick);

        let kind_end = cursor + kind_len_usize;
        let kind = std::str::from_utf8(&payload[cursor..kind_end])
            .map_err(|_| {
                boundary(ChunkFailureKind::MalformedRecord {
                    record_index,
                    reason: "record kind is not valid UTF-8",
                })
            })?
            .to_owned();
        let body_end = kind_end + body_len_usize;
        let body = payload[kind_end..body_end].to_vec();
        cursor = body_end;

        records.push(ReplayRecord {
            tick,
            sequence,
            kind,
            body,
        });
    }

    if cursor != payload.len() {
        return Err(boundary(ChunkFailureKind::RecordCountMismatch {
            declared: record_count,
            trailing_bytes: payload.len() - cursor,
        }));
    }

    let consumed = CHUNK_HEADER_SIZE + payload_len_usize;
    Ok((
        DecodedChunk {
            header: ChunkHeader {
                chunk_index,
                first_tick,
                last_tick,
                record_count,
                payload_len,
                sha256: expected_sha,
            },
            records,
        },
        consumed,
    ))
}

fn chunk_sha256(
    chunk_index: u32,
    first_tick: u32,
    last_tick: u32,
    record_count: u32,
    payload_len: u32,
    payload: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(chunk_index.to_le_bytes());
    hasher.update(first_tick.to_le_bytes());
    hasher.update(last_tick.to_le_bytes());
    hasher.update(record_count.to_le_bytes());
    hasher.update(payload_len.to_le_bytes());
    hasher.update(payload);
    hasher.finalize().into()
}

fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(tick: u32, sequence: u32, kind: &str, body_len: usize) -> ReplayRecord {
        ReplayRecord {
            tick,
            sequence,
            kind: kind.to_owned(),
            body: (0..body_len).map(|i| (i % 251) as u8).collect(),
        }
    }

    #[test]
    fn readback_equivalence_across_two_chunks() {
        let records = vec![
            sample_record(10, 1, "entity_create", 32),
            sample_record(11, 2, "movement_delta", 40),
            sample_record(12, 3, "ability_event", 36),
            sample_record(13, 4, "elimination", 28),
        ];
        // Force a clean split into exactly 2 chunks (2 records each).
        let config = ChunkConfig {
            max_chunk_bytes: 140,
            max_records_per_chunk: 8,
            max_record_body_bytes: 64,
        };
        let encoded = encode_chunks(&records, config).unwrap();
        let decoded = decode_prefix(&encoded).unwrap();
        assert_eq!(decoded.chunks.len(), 2);
        assert!(decoded.tail_error.is_none());
        assert_eq!(decoded.accepted_bytes, encoded.len());
        assert_eq!(decoded.chunks[0].header.chunk_index, 0);
        assert_eq!(decoded.chunks[1].header.chunk_index, 1);
        assert_eq!(decoded.records(), records);

        let strict = decode_strict(&encoded).unwrap();
        assert_eq!(strict, records);
    }

    #[test]
    fn truncated_tail_chunk_accepts_only_complete_prefix_and_reports_index() {
        let records = vec![
            sample_record(20, 1, "spawn", 24),
            sample_record(21, 2, "delta", 24),
            sample_record(22, 3, "hit", 24),
            sample_record(23, 4, "destroy", 24),
        ];
        let config = ChunkConfig {
            max_chunk_bytes: 1024,
            max_records_per_chunk: 2,
            max_record_body_bytes: 64,
        };
        let encoded = encode_chunks(&records, config).unwrap();
        let full = decode_prefix(&encoded).unwrap();
        assert_eq!(full.chunks.len(), 2);

        // Truncate inside chunk 1's payload.
        let truncated_payload = &encoded[..encoded.len() - 5];
        let decoded_payload = decode_prefix(truncated_payload).unwrap();
        assert_eq!(decoded_payload.chunks.len(), 1);
        assert_eq!(decoded_payload.records(), records[..2].to_vec());
        let tail_err = decoded_payload.tail_error.unwrap();
        assert_eq!(tail_err.chunk_index, 1);
        assert!(matches!(
            tail_err.kind,
            ChunkFailureKind::TruncatedPayload { .. }
        ));

        // Strict decode must reject the truncated stream.
        assert!(matches!(
            decode_strict(truncated_payload),
            Err(ReplayChunkError::ChunkBoundary(err)) if err.chunk_index == 1
        ));

        // Truncate inside chunk 1's header.
        let chunk1_start = FILE_HEADER_SIZE
            + CHUNK_HEADER_SIZE
            + usize::try_from(full.chunks[0].header.payload_len).unwrap();
        let truncated_header = &encoded[..chunk1_start + 12];
        let decoded_header = decode_prefix(truncated_header).unwrap();
        assert_eq!(decoded_header.chunks.len(), 1);
        assert_eq!(decoded_header.accepted_bytes, chunk1_start);
        let hdr_err = decoded_header.tail_error.unwrap();
        assert_eq!(hdr_err.chunk_index, 1);
        assert_eq!(hdr_err.byte_offset, chunk1_start);
        assert!(matches!(
            hdr_err.kind,
            ChunkFailureKind::TruncatedHeader {
                available: 12,
                required: CHUNK_HEADER_SIZE
            }
        ));
    }

    #[test]
    fn corrupted_tail_payload_checksum_preserves_prefix_and_reports_chunk_index() {
        let records = vec![
            sample_record(1, 1, "a", 16),
            sample_record(2, 2, "b", 16),
            sample_record(3, 3, "c", 16),
        ];
        let config = ChunkConfig {
            max_chunk_bytes: 1024,
            max_records_per_chunk: 1,
            max_record_body_bytes: 64,
        };
        let mut encoded = encode_chunks(&records, config).unwrap();
        let last = encoded.len() - 1;
        encoded[last] ^= 0xFF;

        let decoded = decode_prefix(&encoded).unwrap();
        assert_eq!(decoded.chunks.len(), 2);
        assert_eq!(decoded.records(), records[..2].to_vec());
        let err = decoded.tail_error.unwrap();
        assert_eq!(err.chunk_index, 2);
        assert_eq!(err.kind, ChunkFailureKind::ChecksumMismatch);
    }

    #[test]
    fn invalid_lengths_and_unknown_versions_are_rejected_without_over_allocation() {
        let records = vec![sample_record(1, 1, "tick", 16)];
        let encoded = encode_chunks(&records, ChunkConfig::default()).unwrap();

        // Unknown file version.
        let mut bad_version = encoded.clone();
        bad_version[8..10].copy_from_slice(&99u16.to_le_bytes());
        assert_eq!(
            decode_prefix(&bad_version),
            Err(ReplayChunkError::UnsupportedVersion {
                found: 99,
                supported: CHUNK_FORMAT_VERSION
            })
        );

        // Unknown codec.
        let mut bad_codec = encoded.clone();
        bad_codec[10..12].copy_from_slice(&7u16.to_le_bytes());
        assert_eq!(
            decode_prefix(&bad_codec),
            Err(ReplayChunkError::UnsupportedCodec { found: 7 })
        );

        // File header claiming an oversized max_chunk_bytes (u32::MAX) must be rejected immediately.
        let mut huge_header_cap = encoded.clone();
        huge_header_cap[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            decode_prefix(&huge_header_cap),
            Err(ReplayChunkError::InvalidLimit {
                field: "max_chunk_bytes",
                value: u32::MAX,
                max: HARD_MAX_CHUNK_BYTES
            })
        );

        // Chunk header claiming u32::MAX payload length must fail before any allocation.
        let mut huge_chunk_payload = encoded.clone();
        huge_chunk_payload[FILE_HEADER_SIZE + 20..FILE_HEADER_SIZE + 24]
            .copy_from_slice(&u32::MAX.to_le_bytes());
        let decoded = decode_prefix(&huge_chunk_payload).unwrap();
        assert!(decoded.chunks.is_empty());
        let err = decoded.tail_error.unwrap();
        assert_eq!(err.chunk_index, 0);
        assert_eq!(
            err.kind,
            ChunkFailureKind::PayloadLengthExceedsLimit {
                found: u32::MAX,
                max: ChunkConfig::default().max_chunk_bytes
            }
        );

        // Chunk header claiming u32::MAX record count must fail before any allocation.
        let mut huge_record_count = encoded;
        huge_record_count[FILE_HEADER_SIZE + 16..FILE_HEADER_SIZE + 20]
            .copy_from_slice(&u32::MAX.to_le_bytes());
        let decoded_count = decode_prefix(&huge_record_count).unwrap();
        assert!(decoded_count.chunks.is_empty());
        let err_count = decoded_count.tail_error.unwrap();
        assert_eq!(err_count.chunk_index, 0);
        assert_eq!(
            err_count.kind,
            ChunkFailureKind::RecordCountExceedsLimit {
                found: u32::MAX,
                max: ChunkConfig::default().max_records_per_chunk
            }
        );
    }

    #[test]
    fn empty_stream_and_invalid_config_boundaries() {
        let empty = encode_chunks(&[], ChunkConfig::default()).unwrap();
        assert_eq!(empty.len(), FILE_HEADER_SIZE);
        assert!(decode_strict(&empty).unwrap().is_empty());

        assert!(matches!(
            encode_chunks(
                &[],
                ChunkConfig {
                    max_chunk_bytes: 0,
                    ..ChunkConfig::default()
                }
            ),
            Err(ReplayChunkError::InvalidLimit {
                field: "max_chunk_bytes",
                ..
            })
        ));
        assert!(matches!(
            encode_chunks(
                &[],
                ChunkConfig {
                    max_chunk_bytes: HARD_MAX_CHUNK_BYTES + 1,
                    ..ChunkConfig::default()
                }
            ),
            Err(ReplayChunkError::InvalidLimit {
                field: "max_chunk_bytes",
                ..
            })
        ));
    }

    #[test]
    fn fixture_contract_constants_match_implementation() {
        let raw = include_str!("../../../../../fixtures/behavior/replay-chunk-v1.json");
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["case_id"], "replay-chunk-v1");
        assert_eq!(v["format"]["version"], u64::from(CHUNK_FORMAT_VERSION));
        assert_eq!(v["format"]["codec_raw"], u64::from(CODEC_RAW));
        assert_eq!(v["format"]["file_header_bytes"], FILE_HEADER_SIZE);
        assert_eq!(v["format"]["chunk_header_bytes"], CHUNK_HEADER_SIZE);
        assert_eq!(v["format"]["record_header_bytes"], RECORD_HEADER_SIZE);
        assert_eq!(
            v["limits"]["hard_max_chunk_bytes"],
            u64::from(HARD_MAX_CHUNK_BYTES)
        );
        assert_eq!(
            v["limits"]["hard_max_records_per_chunk"],
            u64::from(HARD_MAX_RECORDS_PER_CHUNK)
        );
        assert_eq!(
            v["limits"]["hard_max_record_kind_bytes"],
            u64::from(HARD_MAX_RECORD_KIND_BYTES)
        );
        assert_eq!(
            v["limits"]["hard_max_record_body_bytes"],
            u64::from(HARD_MAX_RECORD_BODY_BYTES)
        );
    }
}
