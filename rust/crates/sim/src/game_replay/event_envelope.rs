//! Minimal read-only event envelope for offline full-match replay testing (`CMP-R04` / `F-R04`).
//!
//! # OpenWatch provenance
//! Compared against `C:\OpenWatch-ref\internal\game\reel\`:
//! - `replay.go` (`frame`, `startWriter`, `KeyEvery = 63`): OpenWatch streams full-match `.prp`
//!   files from a bounded channel (`RecordQueue = 1024`, `RecordQueueBytes = 8 << 20`) to a writer
//!   goroutine and abandons the whole file on queue overflow (`giveUp`).
//! - `file.go` (`WriteReady`): caches pre-encoded frame payloads keyed by tick/view/contents.
//! - `breaks_test.go`: verifies snapshot frames carry accumulated state while delta frames carry
//!   per-tick changes.
//!
//! # EURYDICE design
//! EURYDICE retains [`super::HighlightRecorder`]'s short-term 30 Hz pose ring, killcam clips, and
//! POTG scoring unchanged. This submodule adds an orthogonal, in-memory, read-only offline event
//! envelope that:
//! - Never writes to disk inside a room and never retains mutable room references.
//! - Records monotonic sequence numbers, `world_generation`, inputs, sampled frame indices,
//!   participant/room exits, and explicit queue-full gap markers.
//! - Preserves already captured events on queue overflow by coalescing dropped frames into
//!   bounded `QueueFull` gap markers instead of abandoning the entire recording.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Schema version for [`ReplayEventEnvelope`].
pub const EVENT_ENVELOPE_VERSION: u32 = 1;

/// Default bounded record capacity for offline event envelopes.
pub const DEFAULT_ENVELOPE_MAX_EVENTS: usize = 65_536;

/// Default keyframe interval in simulation ticks (~1 s at 62.5 Hz; mirrors OpenWatch `KeyEvery = 63`).
pub const DEFAULT_KEYFRAME_INTERVAL_TICKS: u32 = 63;

/// Metadata header attached to an offline replay event envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayEnvelopeHeader {
    pub version: u32,
    pub world_generation: u64,
    pub recording_id: String,
    pub keyframe_interval_ticks: u32,
    pub max_events: usize,
}

impl ReplayEnvelopeHeader {
    pub fn new(recording_id: impl Into<String>, world_generation: u64) -> Self {
        Self {
            version: EVENT_ENVELOPE_VERSION,
            world_generation,
            recording_id: recording_id.into(),
            keyframe_interval_ticks: DEFAULT_KEYFRAME_INTERVAL_TICKS,
            max_events: DEFAULT_ENVELOPE_MAX_EVENTS,
        }
    }

    pub fn with_max_events(mut self, max_events: usize) -> Self {
        self.max_events = max_events;
        self
    }

    pub fn with_keyframe_interval_ticks(mut self, interval_ticks: u32) -> Self {
        self.keyframe_interval_ticks = interval_ticks;
        self
    }
}

/// Reason a participant or room exited during a recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplayExitReason {
    Graceful,
    Disconnected,
    Kicked,
    MatchEnded,
    RoomRetired,
    Fault,
}

/// Reason one or more replay sequence numbers are missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplayGapReason {
    QueueFull,
    WorldGenerationMismatch,
    ExplicitDrop,
}

/// Summary of a player/bot input command observed at a simulation tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayInputRecord {
    pub entity: u32,
    pub command_sequence: u32,
    pub input_tick: u32,
    pub input_mask: u64,
    pub payload_bytes: usize,
}

/// Reference to a sampled pose frame (for example from [`super::HighlightRecorder`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaySampleRef {
    pub sample_index: u64,
    pub is_keyframe: bool,
    pub entity_count: u32,
}

/// Participant or room departure event, including the tick drained prior to release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayExitRecord {
    pub entity: u32,
    pub reason: ReplayExitReason,
    pub drained_through_tick: u32,
}

/// Coalesced marker for missing frames/events in the sequence stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayGapMarker {
    pub first_missing_sequence: u64,
    pub last_missing_sequence: u64,
    pub dropped_count: u64,
    pub first_missing_tick: u32,
    pub last_missing_tick: u32,
    pub reason: ReplayGapReason,
}

impl ReplayGapMarker {
    fn validate(&self) -> Result<(), ReplayEnvelopeError> {
        let span = self
            .last_missing_sequence
            .checked_sub(self.first_missing_sequence)
            .and_then(|diff| diff.checked_add(1));
        if self.dropped_count == 0
            || span != Some(self.dropped_count)
            || self.first_missing_tick > self.last_missing_tick
        {
            return Err(ReplayEnvelopeError::InvalidGapMarker {
                first_missing_sequence: self.first_missing_sequence,
                last_missing_sequence: self.last_missing_sequence,
                dropped_count: self.dropped_count,
            });
        }
        Ok(())
    }

    fn can_coalesce(&self, next_sequence: u64, tick: u32, reason: ReplayGapReason) -> bool {
        self.reason == reason
            && self.last_missing_sequence.checked_add(1) == Some(next_sequence)
            && tick >= self.last_missing_tick
    }
}

/// Tagged payload carried by each sequenced envelope record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum ReplayEnvelopePayload {
    Input(ReplayInputRecord),
    Sample(ReplaySampleRef),
    Exit(ReplayExitRecord),
    Gap(ReplayGapMarker),
}

/// Single sequenced record inside a [`ReplayEventEnvelope`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayEnvelopeRecord {
    pub sequence: u64,
    pub world_generation: u64,
    pub tick: u32,
    pub payload: ReplayEnvelopePayload,
}

/// Outcome of attempting to append a record to a bounded [`ReplayEnvelopeRecorder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum PushOutcome {
    Recorded { sequence: u64 },
    DroppedAsGap { sequence: u64 },
}

/// Aggregate read-only statistics computed from a [`ReplayEventEnvelope`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayEnvelopeSummary {
    pub version: u32,
    pub world_generation: u64,
    pub first_tick: Option<u32>,
    pub last_tick: Option<u32>,
    pub record_count: usize,
    pub input_count: usize,
    pub sample_count: usize,
    pub keyframe_count: usize,
    pub exit_count: usize,
    pub gap_event_count: usize,
    pub overflow_gap_count: usize,
    pub total_dropped_frames: u64,
    pub next_sequence: u64,
}

/// Validation and serialization errors for replay event envelopes.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ReplayEnvelopeError {
    #[error("unsupported replay event envelope version {found} (expected {expected})")]
    UnsupportedVersion { found: u32, expected: u32 },
    #[error(
        "world generation mismatch: record has {record_generation}, envelope expects {expected_generation}"
    )]
    WorldGenerationMismatch {
        record_generation: u64,
        expected_generation: u64,
    },
    #[error("non-monotonic replay sequence {found} after {previous}")]
    NonMonotonicSequence { previous: u64, found: u64 },
    #[error("replay tick regression {found} after {previous}")]
    TickRegression { previous: u32, found: u32 },
    #[error(
        "invalid replay gap marker ({first_missing_sequence}..={last_missing_sequence}, dropped {dropped_count})"
    )]
    InvalidGapMarker {
        first_missing_sequence: u64,
        last_missing_sequence: u64,
        dropped_count: u64,
    },
    #[error("replay envelope JSON error: {0}")]
    Json(String),
}

/// Bounded in-memory recorder that produces an immutable [`ReplayEventEnvelope`].
///
/// Performs no disk I/O and retains no references to any room or simulation world.
#[derive(Clone, Debug)]
pub struct ReplayEnvelopeRecorder {
    header: ReplayEnvelopeHeader,
    records: Vec<ReplayEnvelopeRecord>,
    overflow_gaps: Vec<ReplayGapMarker>,
    next_sequence: u64,
    last_tick: Option<u32>,
}

impl ReplayEnvelopeRecorder {
    pub fn new(header: ReplayEnvelopeHeader) -> Result<Self, ReplayEnvelopeError> {
        if header.version != EVENT_ENVELOPE_VERSION {
            return Err(ReplayEnvelopeError::UnsupportedVersion {
                found: header.version,
                expected: EVENT_ENVELOPE_VERSION,
            });
        }
        Ok(Self {
            header,
            records: Vec::new(),
            overflow_gaps: Vec::new(),
            next_sequence: 1,
            last_tick: None,
        })
    }

    pub fn header(&self) -> &ReplayEnvelopeHeader {
        &self.header
    }

    pub fn record_count(&self) -> usize {
        self.records.len()
    }

    pub fn overflow_gap_count(&self) -> usize {
        self.overflow_gaps.len()
    }

    pub fn try_record_input(
        &mut self,
        world_generation: u64,
        tick: u32,
        input: ReplayInputRecord,
    ) -> Result<PushOutcome, ReplayEnvelopeError> {
        self.try_push(world_generation, tick, ReplayEnvelopePayload::Input(input))
    }

    pub fn try_record_sample(
        &mut self,
        world_generation: u64,
        tick: u32,
        sample: ReplaySampleRef,
    ) -> Result<PushOutcome, ReplayEnvelopeError> {
        self.try_push(
            world_generation,
            tick,
            ReplayEnvelopePayload::Sample(sample),
        )
    }

    pub fn try_record_exit(
        &mut self,
        world_generation: u64,
        tick: u32,
        exit: ReplayExitRecord,
    ) -> Result<PushOutcome, ReplayEnvelopeError> {
        self.try_push(world_generation, tick, ReplayEnvelopePayload::Exit(exit))
    }

    /// Explicitly record a gap of `dropped_count` sequence numbers at `tick`.
    pub fn try_record_explicit_gap(
        &mut self,
        world_generation: u64,
        tick: u32,
        dropped_count: u64,
        reason: ReplayGapReason,
    ) -> Result<PushOutcome, ReplayEnvelopeError> {
        self.check_context(world_generation, tick)?;
        if dropped_count == 0 {
            return Err(ReplayEnvelopeError::InvalidGapMarker {
                first_missing_sequence: self.next_sequence,
                last_missing_sequence: self.next_sequence,
                dropped_count,
            });
        }
        let first_seq = self.next_sequence;
        let last_seq = first_seq.saturating_add(dropped_count.saturating_sub(1));
        let gap = ReplayGapMarker {
            first_missing_sequence: first_seq,
            last_missing_sequence: last_seq,
            dropped_count,
            first_missing_tick: tick,
            last_missing_tick: tick,
            reason,
        };
        gap.validate()?;
        self.next_sequence = last_seq.saturating_add(1);
        self.last_tick = Some(tick);
        if self.records.len() >= self.header.max_events {
            self.push_overflow_gap(gap);
            return Ok(PushOutcome::DroppedAsGap {
                sequence: first_seq,
            });
        }
        self.records.push(ReplayEnvelopeRecord {
            sequence: first_seq,
            world_generation,
            tick,
            payload: ReplayEnvelopePayload::Gap(gap),
        });
        Ok(PushOutcome::Recorded {
            sequence: first_seq,
        })
    }

    /// Consume the recorder and return an immutable, read-only [`ReplayEventEnvelope`].
    pub fn freeze(self) -> ReplayEventEnvelope {
        ReplayEventEnvelope {
            header: self.header,
            records: self.records,
            gaps: self.overflow_gaps,
            next_sequence: self.next_sequence,
        }
    }

    fn check_context(&self, world_generation: u64, tick: u32) -> Result<(), ReplayEnvelopeError> {
        if world_generation != self.header.world_generation {
            return Err(ReplayEnvelopeError::WorldGenerationMismatch {
                record_generation: world_generation,
                expected_generation: self.header.world_generation,
            });
        }
        if let Some(prev) = self.last_tick {
            if tick < prev {
                return Err(ReplayEnvelopeError::TickRegression {
                    previous: prev,
                    found: tick,
                });
            }
        }
        Ok(())
    }

    fn try_push(
        &mut self,
        world_generation: u64,
        tick: u32,
        payload: ReplayEnvelopePayload,
    ) -> Result<PushOutcome, ReplayEnvelopeError> {
        self.check_context(world_generation, tick)?;
        let sequence = self.next_sequence;
        self.next_sequence = sequence.saturating_add(1);
        self.last_tick = Some(tick);
        if self.records.len() >= self.header.max_events {
            self.record_queue_full_gap(sequence, tick);
            return Ok(PushOutcome::DroppedAsGap { sequence });
        }
        self.records.push(ReplayEnvelopeRecord {
            sequence,
            world_generation,
            tick,
            payload,
        });
        Ok(PushOutcome::Recorded { sequence })
    }

    fn record_queue_full_gap(&mut self, sequence: u64, tick: u32) {
        if let Some(last) = self.overflow_gaps.last_mut() {
            if last.can_coalesce(sequence, tick, ReplayGapReason::QueueFull) {
                last.last_missing_sequence = sequence;
                last.last_missing_tick = tick;
                last.dropped_count = last.dropped_count.saturating_add(1);
                return;
            }
        }
        self.overflow_gaps.push(ReplayGapMarker {
            first_missing_sequence: sequence,
            last_missing_sequence: sequence,
            dropped_count: 1,
            first_missing_tick: tick,
            last_missing_tick: tick,
            reason: ReplayGapReason::QueueFull,
        });
    }

    fn push_overflow_gap(&mut self, gap: ReplayGapMarker) {
        if let Some(last) = self.overflow_gaps.last_mut() {
            if last.reason == gap.reason
                && last.last_missing_sequence.checked_add(1) == Some(gap.first_missing_sequence)
                && gap.first_missing_tick >= last.last_missing_tick
            {
                last.last_missing_sequence = gap.last_missing_sequence;
                last.last_missing_tick = gap.last_missing_tick;
                last.dropped_count = last.dropped_count.saturating_add(gap.dropped_count);
                return;
            }
        }
        self.overflow_gaps.push(gap);
    }
}

/// Immutable, read-only offline replay event envelope.
///
/// All fields are private so deserialized and frozen envelopes cannot be mutated after validation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayEventEnvelope {
    header: ReplayEnvelopeHeader,
    records: Vec<ReplayEnvelopeRecord>,
    gaps: Vec<ReplayGapMarker>,
    next_sequence: u64,
}

impl ReplayEventEnvelope {
    pub fn header(&self) -> &ReplayEnvelopeHeader {
        &self.header
    }

    pub fn records(&self) -> &[ReplayEnvelopeRecord] {
        &self.records
    }

    /// Out-of-band overflow gap markers recorded when `records` reached `header.max_events`.
    pub fn overflow_gaps(&self) -> &[ReplayGapMarker] {
        &self.gaps
    }

    pub fn next_sequence(&self) -> u64 {
        self.next_sequence
    }

    pub fn inputs(&self) -> impl Iterator<Item = (u64, u32, ReplayInputRecord)> + '_ {
        self.records.iter().filter_map(|r| match r.payload {
            ReplayEnvelopePayload::Input(input) => Some((r.sequence, r.tick, input)),
            _ => None,
        })
    }

    pub fn samples(&self) -> impl Iterator<Item = (u64, u32, ReplaySampleRef)> + '_ {
        self.records.iter().filter_map(|r| match r.payload {
            ReplayEnvelopePayload::Sample(sample) => Some((r.sequence, r.tick, sample)),
            _ => None,
        })
    }

    pub fn exits(&self) -> impl Iterator<Item = (u64, u32, ReplayExitRecord)> + '_ {
        self.records.iter().filter_map(|r| match r.payload {
            ReplayEnvelopePayload::Exit(exit) => Some((r.sequence, r.tick, exit)),
            _ => None,
        })
    }

    pub fn summary(&self) -> ReplayEnvelopeSummary {
        let mut input_count = 0usize;
        let mut sample_count = 0usize;
        let mut keyframe_count = 0usize;
        let mut exit_count = 0usize;
        let mut gap_event_count = 0usize;
        let mut total_dropped_frames = 0u64;

        for record in &self.records {
            match record.payload {
                ReplayEnvelopePayload::Input(_) => input_count += 1,
                ReplayEnvelopePayload::Sample(sample) => {
                    sample_count += 1;
                    if sample.is_keyframe {
                        keyframe_count += 1;
                    }
                }
                ReplayEnvelopePayload::Exit(_) => exit_count += 1,
                ReplayEnvelopePayload::Gap(gap) => {
                    gap_event_count += 1;
                    total_dropped_frames = total_dropped_frames.saturating_add(gap.dropped_count);
                }
            }
        }
        for gap in &self.gaps {
            total_dropped_frames = total_dropped_frames.saturating_add(gap.dropped_count);
        }

        let first_tick = self.records.first().map(|r| r.tick);
        let last_tick = self
            .records
            .last()
            .map(|r| r.tick)
            .into_iter()
            .chain(self.gaps.last().map(|g| g.last_missing_tick))
            .max();

        ReplayEnvelopeSummary {
            version: self.header.version,
            world_generation: self.header.world_generation,
            first_tick,
            last_tick,
            record_count: self.records.len(),
            input_count,
            sample_count,
            keyframe_count,
            exit_count,
            gap_event_count,
            overflow_gap_count: self.gaps.len(),
            total_dropped_frames,
            next_sequence: self.next_sequence,
        }
    }

    pub fn validate(&self) -> Result<(), ReplayEnvelopeError> {
        if self.header.version != EVENT_ENVELOPE_VERSION {
            return Err(ReplayEnvelopeError::UnsupportedVersion {
                found: self.header.version,
                expected: EVENT_ENVELOPE_VERSION,
            });
        }
        let mut prev_seq = 0u64;
        let mut prev_tick: Option<u32> = None;
        for record in &self.records {
            if record.world_generation != self.header.world_generation {
                return Err(ReplayEnvelopeError::WorldGenerationMismatch {
                    record_generation: record.world_generation,
                    expected_generation: self.header.world_generation,
                });
            }
            if record.sequence <= prev_seq {
                return Err(ReplayEnvelopeError::NonMonotonicSequence {
                    previous: prev_seq,
                    found: record.sequence,
                });
            }
            if let Some(pt) = prev_tick {
                if record.tick < pt {
                    return Err(ReplayEnvelopeError::TickRegression {
                        previous: pt,
                        found: record.tick,
                    });
                }
            }
            if let ReplayEnvelopePayload::Gap(gap) = record.payload {
                gap.validate()?;
            }
            prev_seq = record.sequence;
            prev_tick = Some(record.tick);
        }
        for gap in &self.gaps {
            gap.validate()?;
        }
        Ok(())
    }

    pub fn to_json(&self) -> Result<String, ReplayEnvelopeError> {
        self.validate()?;
        serde_json::to_string_pretty(self).map_err(|err| ReplayEnvelopeError::Json(err.to_string()))
    }

    pub fn from_json(raw: &str) -> Result<Self, ReplayEnvelopeError> {
        let envelope: Self =
            serde_json::from_str(raw).map_err(|err| ReplayEnvelopeError::Json(err.to_string()))?;
        envelope.validate()?;
        Ok(envelope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_JSON: &str =
        include_str!("../../../../../fixtures/behavior/replay-event-envelope-v1.json");

    fn test_recorder(world_generation: u64, max_events: usize) -> ReplayEnvelopeRecorder {
        let header = ReplayEnvelopeHeader::new("offline-test-match", world_generation)
            .with_max_events(max_events);
        ReplayEnvelopeRecorder::new(header).expect("valid header")
    }

    #[test]
    fn fixture_deserializes_and_validates_read_only() {
        let env = ReplayEventEnvelope::from_json(FIXTURE_JSON).expect("fixture must be valid");
        let summary = env.summary();
        assert_eq!(summary.version, EVENT_ENVELOPE_VERSION);
        assert_eq!(summary.world_generation, 7);
        assert_eq!(summary.first_tick, Some(10));
        assert_eq!(summary.last_tick, Some(16));
        assert_eq!(summary.record_count, 5);
        assert_eq!(summary.input_count, 1);
        assert_eq!(summary.sample_count, 2);
        assert_eq!(summary.keyframe_count, 1);
        assert_eq!(summary.exit_count, 1);
        assert_eq!(summary.gap_event_count, 1);
        assert_eq!(summary.overflow_gap_count, 0);
        assert_eq!(summary.total_dropped_frames, 1);
        assert_eq!(env.inputs().count(), 1);
        assert_eq!(env.samples().count(), 2);
        assert_eq!(env.exits().count(), 1);
    }

    #[test]
    fn records_sequence_inputs_samples_exits_and_roundtrips_json() {
        let mut rec = test_recorder(42, 16);
        assert_eq!(
            rec.try_record_sample(
                42,
                10,
                ReplaySampleRef {
                    sample_index: 0,
                    is_keyframe: true,
                    entity_count: 12,
                }
            )
            .expect("keyframe sample"),
            PushOutcome::Recorded { sequence: 1 }
        );
        assert_eq!(
            rec.try_record_input(
                42,
                10,
                ReplayInputRecord {
                    entity: 101,
                    command_sequence: 7,
                    input_tick: 10,
                    input_mask: 0b101,
                    payload_bytes: 16,
                }
            )
            .expect("input"),
            PushOutcome::Recorded { sequence: 2 }
        );
        assert_eq!(
            rec.try_record_exit(
                42,
                12,
                ReplayExitRecord {
                    entity: 102,
                    reason: ReplayExitReason::Disconnected,
                    drained_through_tick: 11,
                }
            )
            .expect("exit"),
            PushOutcome::Recorded { sequence: 3 }
        );

        let frozen = rec.freeze();
        let json = frozen.to_json().expect("serialize");
        let parsed = ReplayEventEnvelope::from_json(&json).expect("deserialize");
        assert_eq!(parsed, frozen);
        let summary = parsed.summary();
        assert_eq!(summary.next_sequence, 4);
        assert_eq!(summary.total_dropped_frames, 0);
    }

    #[test]
    fn queue_full_preserves_prior_records_and_coalesces_gap_markers() {
        let mut rec = test_recorder(3, 2);
        assert_eq!(
            rec.try_record_sample(
                3,
                1,
                ReplaySampleRef {
                    sample_index: 0,
                    is_keyframe: true,
                    entity_count: 4,
                }
            )
            .expect("first"),
            PushOutcome::Recorded { sequence: 1 }
        );
        assert_eq!(
            rec.try_record_input(
                3,
                2,
                ReplayInputRecord {
                    entity: 1,
                    command_sequence: 1,
                    input_tick: 2,
                    input_mask: 1,
                    payload_bytes: 8,
                }
            )
            .expect("second"),
            PushOutcome::Recorded { sequence: 2 }
        );
        assert_eq!(
            rec.try_record_input(
                3,
                3,
                ReplayInputRecord {
                    entity: 1,
                    command_sequence: 2,
                    input_tick: 3,
                    input_mask: 2,
                    payload_bytes: 8,
                }
            )
            .expect("dropped 1"),
            PushOutcome::DroppedAsGap { sequence: 3 }
        );
        assert_eq!(
            rec.try_record_sample(
                3,
                5,
                ReplaySampleRef {
                    sample_index: 1,
                    is_keyframe: false,
                    entity_count: 4,
                }
            )
            .expect("dropped 2"),
            PushOutcome::DroppedAsGap { sequence: 4 }
        );

        let frozen = rec.freeze();
        assert_eq!(frozen.records().len(), 2);
        assert_eq!(frozen.overflow_gaps().len(), 1);
        let gap = frozen.overflow_gaps()[0];
        assert_eq!(gap.first_missing_sequence, 3);
        assert_eq!(gap.last_missing_sequence, 4);
        assert_eq!(gap.dropped_count, 2);
        assert_eq!(gap.first_missing_tick, 3);
        assert_eq!(gap.last_missing_tick, 5);
        assert_eq!(gap.reason, ReplayGapReason::QueueFull);
        assert_eq!(frozen.summary().last_tick, Some(5));
        assert_eq!(frozen.summary().total_dropped_frames, 2);
        frozen.validate().expect("coalesced gap stays valid");
    }

    #[test]
    fn rejects_world_generation_mismatch_and_tick_regression() {
        let mut rec = test_recorder(9, 8);
        assert_eq!(
            rec.try_record_sample(
                9,
                20,
                ReplaySampleRef {
                    sample_index: 0,
                    is_keyframe: true,
                    entity_count: 2,
                }
            )
            .expect("valid sample"),
            PushOutcome::Recorded { sequence: 1 }
        );

        let mismatch = rec.try_record_exit(
            10,
            21,
            ReplayExitRecord {
                entity: 1,
                reason: ReplayExitReason::MatchEnded,
                drained_through_tick: 20,
            },
        );
        assert_eq!(
            mismatch,
            Err(ReplayEnvelopeError::WorldGenerationMismatch {
                record_generation: 10,
                expected_generation: 9,
            })
        );

        let regression = rec.try_record_input(
            9,
            19,
            ReplayInputRecord {
                entity: 1,
                command_sequence: 1,
                input_tick: 19,
                input_mask: 0,
                payload_bytes: 0,
            },
        );
        assert_eq!(
            regression,
            Err(ReplayEnvelopeError::TickRegression {
                previous: 20,
                found: 19,
            })
        );
        assert_eq!(rec.record_count(), 1);
    }

    #[test]
    fn zero_capacity_records_all_events_as_gaps() {
        let mut rec = test_recorder(1, 0);
        assert_eq!(
            rec.try_record_exit(
                1,
                4,
                ReplayExitRecord {
                    entity: 9,
                    reason: ReplayExitReason::RoomRetired,
                    drained_through_tick: 4,
                }
            )
            .expect("gap"),
            PushOutcome::DroppedAsGap { sequence: 1 }
        );
        let env = rec.freeze();
        assert!(env.records().is_empty());
        assert_eq!(env.overflow_gaps().len(), 1);
        assert_eq!(env.summary().first_tick, None);
        assert_eq!(env.summary().last_tick, Some(4));
        assert_eq!(env.summary().total_dropped_frames, 1);
    }

    #[test]
    fn rejects_corrupted_json_version_sequence_and_gap_bounds() {
        let bad_version = FIXTURE_JSON.replace("\"version\": 1", "\"version\": 99");
        assert!(matches!(
            ReplayEventEnvelope::from_json(&bad_version),
            Err(ReplayEnvelopeError::UnsupportedVersion {
                found: 99,
                expected: 1
            })
        ));

        let bad_seq = FIXTURE_JSON.replace("\"sequence\": 2", "\"sequence\": 1");
        assert!(matches!(
            ReplayEventEnvelope::from_json(&bad_seq),
            Err(ReplayEnvelopeError::NonMonotonicSequence {
                previous: 1,
                found: 1
            })
        ));

        let bad_gap = FIXTURE_JSON.replace("\"dropped_count\": 1", "\"dropped_count\": 3");
        assert!(matches!(
            ReplayEventEnvelope::from_json(&bad_gap),
            Err(ReplayEnvelopeError::InvalidGapMarker { .. })
        ));
    }

    #[test]
    fn explicit_gap_rejects_zero_count_and_advances_sequence() {
        let mut rec = test_recorder(5, 8);
        assert!(matches!(
            rec.try_record_explicit_gap(5, 10, 0, ReplayGapReason::ExplicitDrop),
            Err(ReplayEnvelopeError::InvalidGapMarker { .. })
        ));
        assert_eq!(
            rec.try_record_explicit_gap(5, 10, 3, ReplayGapReason::ExplicitDrop)
                .expect("explicit gap"),
            PushOutcome::Recorded { sequence: 1 }
        );
        assert_eq!(
            rec.try_record_sample(
                5,
                11,
                ReplaySampleRef {
                    sample_index: 1,
                    is_keyframe: false,
                    entity_count: 1,
                }
            )
            .expect("after gap"),
            PushOutcome::Recorded { sequence: 4 }
        );
        let env = rec.freeze();
        env.validate().expect("valid envelope");
        assert_eq!(env.summary().total_dropped_frames, 3);
        assert_eq!(env.summary().next_sequence, 5);
    }

    #[test]
    fn constructor_rejects_unsupported_header_version() {
        let mut header = ReplayEnvelopeHeader::new("bad", 1);
        header.version = 2;
        assert_eq!(
            ReplayEnvelopeRecorder::new(header).unwrap_err(),
            ReplayEnvelopeError::UnsupportedVersion {
                found: 2,
                expected: 1,
            }
        );
    }
}
