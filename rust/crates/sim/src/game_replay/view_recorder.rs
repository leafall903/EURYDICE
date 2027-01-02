//! Continuous per-authorized-viewpoint frame recorder (`CMP-R10` / `F-R10`).
//!
//! # OpenWatch Provenance & Design Trade-offs
//!
//! Compared against OpenWatch (`LicenseRef-OpenWatch-Snapshot-1.0`, commit `45b5c2ce`):
//! - `C:\OpenWatch-ref\internal\game\reel\recorder.go` (`Recorder.Add`, `Window`, `Forget`):
//!   maintains a per-viewer ring buffer with forward-only tick ordering, slice reuse, and explicit
//!   teardown via `Forget` when a viewer leaves.
//! - `C:\OpenWatch-ref\internal\game\reel\file.go` (`WriteReady`, `PrepareFrame`):
//!   binds pre-encoded frame payloads strictly to `(view, body)` and checks structural equality
//!   before reuse so one viewpoint can never inherit another viewpoint's encoded frame.
//!
//! Retained unchanged from EURYDICE (`super`):
//! - [`super::HighlightRecorder`] 30 Hz pose ring buffer, killcam clips, and POTG scoring.
//! - [`super::event_envelope`] read-only offline event envelopes and [`super::wire_reel`] `prp`
//!   framing.
//! - Dedicated per-room OS threads (`ResidentRoom`) with independent 16 ms tick scheduling.
//!
//! Added by this module (best of both worlds):
//! - Per-authorized-viewpoint continuous recording with strict visibility filtering so no
//!   cross-viewpoint private/team data can leak into another viewer's queue or sink.
//! - Bounded per-viewer queues that coalesce dropped frames into [`ViewGapMarker`] entries on
//!   saturation rather than blocking the room thread or abandoning the entire match recording.
//! - Verifiable lifecycle boundaries ([`ViewBoundary::FirstFrame`], [`ViewBoundary::Restart`],
//!   [`ViewBoundary::Completed`], [`ViewBoundary::ViewerForgotten`]).
//! - Non-blocking I/O boundary via [`ViewFrameSink`] so slow downstream writers cannot stall
//!   simulation ticks or neighboring rooms.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Schema version for serialized [`ViewRecordingTrace`] fixtures.
pub const VIEW_RECORDING_VERSION: u32 = 1;

/// Default keyframe cadence in simulation ticks (~1 s at 62.5 Hz; mirrors OpenWatch `KeyEvery = 63`).
pub const DEFAULT_VIEW_KEYFRAME_INTERVAL_TICKS: u32 = 63;

/// Default bounded per-viewer queue depth (frames retained before saturation emits gap markers).
pub const DEFAULT_VIEW_MAX_QUEUED_FRAMES: usize = 256;

/// Default bounded per-viewer payload byte ceiling (`4 MiB`).
pub const DEFAULT_VIEW_MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;

/// Visibility scope attached to an entity/event record committed at a simulation tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", content = "value")]
pub enum ViewVisibility {
    /// Visible to every authorized viewpoint in the match.
    Public,
    /// Visible only to viewers authorized for the matching team index (or full-match observers).
    Team(u8),
    /// Visible only to the owning viewer entity (e.g. local prediction/private state).
    Private(u32),
}

/// Access policy governing which records an authorized viewpoint may consume.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewAccessPolicy {
    /// Only `Public` records and `Private` records owned by this viewer.
    SelfOnly,
    /// `Public` records, `Team(viewer_team)` records, and `Private(viewer_entity)` records.
    OwnTeamOnly,
    /// `Public` and all `Team(_)` records; still excludes other viewers' `Private` records.
    ObserverTeams,
}

/// Authorization binding for a single continuous viewpoint recording stream.
///
/// Mirrors OpenWatch's `(view, body)` binding in `PrepareFrame` / `WriteReady` and extends it
/// with explicit `world_generation` and team-visibility scoping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewAuthorization {
    pub viewer_entity: u32,
    pub view_body: u32,
    pub team: u8,
    pub policy: ViewAccessPolicy,
}

impl ViewAuthorization {
    /// Returns `true` if this viewpoint is permitted to record an item with `visibility`.
    #[must_use]
    pub fn allows(self, visibility: ViewVisibility) -> bool {
        match (self.policy, visibility) {
            (_, ViewVisibility::Public) => true,
            (_, ViewVisibility::Private(owner)) => owner == self.viewer_entity,
            (ViewAccessPolicy::SelfOnly, ViewVisibility::Team(_)) => false,
            (ViewAccessPolicy::OwnTeamOnly, ViewVisibility::Team(team)) => team == self.team,
            (ViewAccessPolicy::ObserverTeams, ViewVisibility::Team(_)) => true,
        }
    }
}

/// Single opaque record committed for a simulation tick before viewpoint filtering.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewRecordItem {
    pub entity: u32,
    pub visibility: ViewVisibility,
    pub payload: Vec<u8>,
}

impl ViewRecordItem {
    #[must_use]
    pub fn public(entity: u32, payload: Vec<u8>) -> Self {
        Self {
            entity,
            visibility: ViewVisibility::Public,
            payload,
        }
    }

    #[must_use]
    pub fn team(entity: u32, team: u8, payload: Vec<u8>) -> Self {
        Self {
            entity,
            visibility: ViewVisibility::Team(team),
            payload,
        }
    }

    #[must_use]
    pub fn private(entity: u32, owner: u32, payload: Vec<u8>) -> Self {
        Self {
            entity,
            visibility: ViewVisibility::Private(owner),
            payload,
        }
    }
}

/// Configuration for a bounded [`ViewRecorder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewRecorderConfig {
    pub keyframe_interval_ticks: u32,
    pub max_queued_frames: usize,
    pub max_queued_bytes: usize,
}

impl Default for ViewRecorderConfig {
    fn default() -> Self {
        Self {
            keyframe_interval_ticks: DEFAULT_VIEW_KEYFRAME_INTERVAL_TICKS,
            max_queued_frames: DEFAULT_VIEW_MAX_QUEUED_FRAMES,
            max_queued_bytes: DEFAULT_VIEW_MAX_QUEUED_BYTES,
        }
    }
}

/// Reason one or more committed frames were omitted from a viewer's continuous stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewGapReason {
    QueueFull,
    ByteBudgetExceeded,
    SinkClosed,
}

/// Coalesced marker describing missing committed frames for a single viewpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewGapMarker {
    pub world_generation: u64,
    pub first_missing_sequence: u64,
    pub last_missing_sequence: u64,
    pub first_missing_tick: u32,
    pub last_missing_tick: u32,
    pub dropped_count: u64,
    pub reason: ViewGapReason,
}

impl ViewGapMarker {
    fn can_coalesce(
        &self,
        world_generation: u64,
        next_sequence: u64,
        tick: u32,
        reason: ViewGapReason,
    ) -> bool {
        self.world_generation == world_generation
            && self.reason == reason
            && self.last_missing_sequence.checked_add(1) == Some(next_sequence)
            && tick >= self.last_missing_tick
    }

    fn validate(&self) -> Result<(), ViewRecorderError> {
        let span = self
            .last_missing_sequence
            .checked_sub(self.first_missing_sequence)
            .and_then(|d| d.checked_add(1));
        if self.dropped_count == 0
            || span != Some(self.dropped_count)
            || self.first_missing_tick > self.last_missing_tick
        {
            return Err(ViewRecorderError::InvalidGapMarker {
                first_missing_sequence: self.first_missing_sequence,
                last_missing_sequence: self.last_missing_sequence,
                dropped_count: self.dropped_count,
            });
        }
        Ok(())
    }
}

/// Explicit lifecycle boundary emitted in-order into a viewpoint's continuous stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "boundary", content = "data")]
pub enum ViewBoundary {
    /// First accepted frame of a recording generation.
    FirstFrame {
        world_generation: u64,
        sequence: u64,
        tick: u32,
    },
    /// Match restarted into a new world generation; subsequent frames restart at a keyframe.
    Restart {
        previous_generation: u64,
        new_generation: u64,
        sequence: u64,
        tick: u32,
    },
    /// Normal match completion summarizing counts recorded for this generation.
    Completed {
        world_generation: u64,
        sequence: u64,
        tick: u32,
        total_frames: u64,
        total_gaps: u64,
        total_dropped: u64,
    },
    /// Viewer detached/left (mirrors OpenWatch `Recorder.Forget`).
    ViewerForgotten {
        world_generation: u64,
        viewer_entity: u32,
        tick: u32,
    },
}

/// One authorized frame captured for a single viewpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedViewFrame {
    pub viewer_entity: u32,
    pub view_body: u32,
    pub world_generation: u64,
    pub sequence: u64,
    pub tick: u32,
    pub is_keyframe: bool,
    pub records: Vec<ViewRecordItem>,
}

impl RecordedViewFrame {
    #[must_use]
    pub fn payload_bytes(&self) -> usize {
        self.records.iter().map(|r| r.payload.len()).sum()
    }
}

/// Ordered event emitted to a non-blocking [`ViewFrameSink`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum ViewRecorderEvent {
    Boundary(ViewBoundary),
    Frame(RecordedViewFrame),
    Gap(ViewGapMarker),
}

/// Non-blocking result returned by [`ViewFrameSink::try_accept`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum SinkWriteResult {
    Accepted,
    Full,
    Closed,
}

/// Non-blocking downstream I/O boundary isolating slow writers from the room thread.
pub trait ViewFrameSink {
    fn try_accept(&mut self, event: ViewRecorderEvent) -> SinkWriteResult;
}

/// Outcome of committing one tick's frame to a [`ViewRecorder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum ViewRecordOutcome {
    Recorded {
        sequence: u64,
        is_keyframe: bool,
        first_frame: bool,
    },
    DroppedAsGap {
        sequence: u64,
        reason: ViewGapReason,
    },
    IgnoredAfterComplete,
}

/// Aggregate result of draining queued events to a [`ViewFrameSink`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrainReport {
    pub accepted: usize,
    pub blocked_full: bool,
    pub sink_closed: bool,
    pub remaining: usize,
}

/// Errors produced by [`ViewRecorder`] validation and configuration checks.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ViewRecorderError {
    #[error("unsupported view recording version {found} (expected {expected})")]
    UnsupportedVersion { found: u32, expected: u32 },
    #[error("invalid view recorder config: max_queued_frames must be >= 1")]
    ZeroQueueCapacity,
    #[error("world generation mismatch: commit has {found}, recorder expects {expected}")]
    WorldGenerationMismatch { found: u64, expected: u64 },
    #[error("tick regression for viewer {viewer}: {found} after {previous}")]
    TickRegression {
        viewer: u32,
        previous: u32,
        found: u32,
    },
    #[error(
        "invalid view gap marker ({first_missing_sequence}..={last_missing_sequence}, dropped {dropped_count})"
    )]
    InvalidGapMarker {
        first_missing_sequence: u64,
        last_missing_sequence: u64,
        dropped_count: u64,
    },
    #[error("view recording JSON error: {0}")]
    Json(String),
}

/// Read-only runtime statistics for one authorized viewpoint recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewRecorderStats {
    pub viewer_entity: u32,
    pub world_generation: u64,
    pub queued_events: usize,
    pub queued_bytes: usize,
    pub total_frames: u64,
    pub total_keyframes: u64,
    pub total_gaps: u64,
    pub total_dropped: u64,
    pub completed: bool,
}

/// Bounded continuous recorder for a single authorized viewpoint.
#[derive(Clone, Debug)]
pub struct ViewRecorder {
    auth: ViewAuthorization,
    config: ViewRecorderConfig,
    world_generation: u64,
    next_sequence: u64,
    last_tick: Option<u32>,
    last_keyframe_tick: Option<u32>,
    has_first_frame: bool,
    force_next_keyframe: bool,
    completed: bool,
    queue: VecDeque<ViewRecorderEvent>,
    queued_bytes: usize,
    pending_gap: Option<ViewGapMarker>,
    total_frames: u64,
    total_keyframes: u64,
    total_gaps: u64,
    total_dropped: u64,
}

impl ViewRecorder {
    /// Creates a new bounded recorder bound to `auth` and starting at `world_generation`.
    pub fn new(
        auth: ViewAuthorization,
        world_generation: u64,
        config: ViewRecorderConfig,
    ) -> Result<Self, ViewRecorderError> {
        if config.max_queued_frames == 0 {
            return Err(ViewRecorderError::ZeroQueueCapacity);
        }
        Ok(Self {
            auth,
            config,
            world_generation,
            next_sequence: 1,
            last_tick: None,
            last_keyframe_tick: None,
            has_first_frame: false,
            force_next_keyframe: true,
            completed: false,
            queue: VecDeque::new(),
            queued_bytes: 0,
            pending_gap: None,
            total_frames: 0,
            total_keyframes: 0,
            total_gaps: 0,
            total_dropped: 0,
        })
    }

    #[must_use]
    pub fn authorization(&self) -> ViewAuthorization {
        self.auth
    }

    #[must_use]
    pub fn world_generation(&self) -> u64 {
        self.world_generation
    }

    #[must_use]
    pub fn stats(&self) -> ViewRecorderStats {
        ViewRecorderStats {
            viewer_entity: self.auth.viewer_entity,
            world_generation: self.world_generation,
            queued_events: self.queue.len() + usize::from(self.pending_gap.is_some()),
            queued_bytes: self.queued_bytes,
            total_frames: self.total_frames,
            total_keyframes: self.total_keyframes,
            total_gaps: self.total_gaps,
            total_dropped: self.total_dropped,
            completed: self.completed,
        }
    }

    /// Commits one ordered simulation tick, strictly filtering records to `self.auth`.
    ///
    /// Never blocks and never drops already-queued frames on saturation; instead it coalesces
    /// dropped frames into a [`ViewGapMarker`] and forces the next accepted frame to be a keyframe.
    pub fn commit_frame(
        &mut self,
        world_generation: u64,
        tick: u32,
        items: &[ViewRecordItem],
        requested_keyframe: bool,
    ) -> Result<ViewRecordOutcome, ViewRecorderError> {
        if world_generation != self.world_generation {
            return Err(ViewRecorderError::WorldGenerationMismatch {
                found: world_generation,
                expected: self.world_generation,
            });
        }
        if self.completed {
            return Ok(ViewRecordOutcome::IgnoredAfterComplete);
        }
        if let Some(prev) = self.last_tick {
            if tick < prev {
                return Err(ViewRecorderError::TickRegression {
                    viewer: self.auth.viewer_entity,
                    previous: prev,
                    found: tick,
                });
            }
        }

        // Strict viewpoint isolation: unauthorized records are discarded before sizing or queuing.
        let filtered: Vec<ViewRecordItem> = items
            .iter()
            .filter(|item| self.auth.allows(item.visibility))
            .cloned()
            .collect();
        let frame_bytes: usize = filtered.iter().map(|r| r.payload.len()).sum();

        let sequence = self.next_sequence;
        self.next_sequence = sequence.saturating_add(1);
        self.last_tick = Some(tick);

        // Enforce bounded queue capacity (frames and bytes).
        if self.queue.len() >= self.config.max_queued_frames {
            self.record_gap(sequence, tick, ViewGapReason::QueueFull);
            return Ok(ViewRecordOutcome::DroppedAsGap {
                sequence,
                reason: ViewGapReason::QueueFull,
            });
        }
        if self.config.max_queued_bytes > 0
            && self.queued_bytes.saturating_add(frame_bytes) > self.config.max_queued_bytes
        {
            self.record_gap(sequence, tick, ViewGapReason::ByteBudgetExceeded);
            return Ok(ViewRecordOutcome::DroppedAsGap {
                sequence,
                reason: ViewGapReason::ByteBudgetExceeded,
            });
        }

        // Flush any coalesced gap marker before emitting the next accepted frame.
        self.flush_pending_gap();

        let first_frame = !self.has_first_frame;
        if first_frame {
            self.has_first_frame = true;
            self.push_boundary(ViewBoundary::FirstFrame {
                world_generation: self.world_generation,
                sequence,
                tick,
            });
        }

        let cadence_due = self.last_keyframe_tick.is_none_or(|last_kf| {
            self.config.keyframe_interval_ticks > 0
                && tick.saturating_sub(last_kf) >= self.config.keyframe_interval_ticks
        });
        let is_keyframe =
            first_frame || self.force_next_keyframe || requested_keyframe || cadence_due;
        if is_keyframe {
            self.last_keyframe_tick = Some(tick);
            self.force_next_keyframe = false;
            self.total_keyframes = self.total_keyframes.saturating_add(1);
        }

        self.queued_bytes = self.queued_bytes.saturating_add(frame_bytes);
        self.total_frames = self.total_frames.saturating_add(1);
        self.queue
            .push_back(ViewRecorderEvent::Frame(RecordedViewFrame {
                viewer_entity: self.auth.viewer_entity,
                view_body: self.auth.view_body,
                world_generation: self.world_generation,
                sequence,
                tick,
                is_keyframe,
                records: filtered,
            }));

        Ok(ViewRecordOutcome::Recorded {
            sequence,
            is_keyframe,
            first_frame,
        })
    }

    /// Transitions the recorder to a new world generation on match restart.
    ///
    /// Emits a [`ViewBoundary::Restart`] marker, resets per-generation counters and tick cadence,
    /// and forces the first frame of the new generation to emit [`ViewBoundary::FirstFrame`] as a
    /// keyframe.
    pub fn restart(&mut self, new_generation: u64, tick: u32) {
        self.flush_pending_gap();
        let previous_generation = self.world_generation;
        let sequence = self.next_sequence;
        self.next_sequence = sequence.saturating_add(1);
        self.world_generation = new_generation;
        self.last_tick = None;
        self.last_keyframe_tick = None;
        self.has_first_frame = false;
        self.force_next_keyframe = true;
        self.completed = false;
        self.total_frames = 0;
        self.total_keyframes = 0;
        self.total_gaps = 0;
        self.total_dropped = 0;
        self.push_boundary(ViewBoundary::Restart {
            previous_generation,
            new_generation,
            sequence,
            tick,
        });
    }

    /// Marks the current generation normally completed and appends [`ViewBoundary::Completed`].
    pub fn complete(&mut self, tick: u32) {
        if self.completed {
            return;
        }
        self.flush_pending_gap();
        let sequence = self.next_sequence;
        self.next_sequence = sequence.saturating_add(1);
        self.completed = true;
        self.push_boundary(ViewBoundary::Completed {
            world_generation: self.world_generation,
            sequence,
            tick,
            total_frames: self.total_frames,
            total_gaps: self.total_gaps,
            total_dropped: self.total_dropped,
        });
    }

    /// Non-blockingly drains up to `budget` queued events into `sink`.
    ///
    /// If `sink` reports [`SinkWriteResult::Full`], the unaccepted event remains at the head of the
    /// queue so ordering is preserved without blocking the caller.
    pub fn drain_to_sink(&mut self, sink: &mut dyn ViewFrameSink, budget: usize) -> DrainReport {
        self.flush_pending_gap();
        let mut report = DrainReport::default();
        while report.accepted < budget {
            let Some(event) = self.queue.pop_front() else {
                break;
            };
            let bytes = event_payload_bytes(&event);
            match sink.try_accept(event.clone()) {
                SinkWriteResult::Accepted => {
                    self.queued_bytes = self.queued_bytes.saturating_sub(bytes);
                    report.accepted += 1;
                }
                SinkWriteResult::Full => {
                    self.queue.push_front(event);
                    report.blocked_full = true;
                    break;
                }
                SinkWriteResult::Closed => {
                    self.queued_bytes = self.queued_bytes.saturating_sub(bytes);
                    if let ViewRecorderEvent::Frame(frame) = event {
                        self.record_gap(frame.sequence, frame.tick, ViewGapReason::SinkClosed);
                    }
                    report.sink_closed = true;
                    break;
                }
            }
        }
        report.remaining = self.queue.len() + usize::from(self.pending_gap.is_some());
        report
    }

    /// Pops and returns all currently buffered events (including any pending coalesced gap marker).
    pub fn drain_all(&mut self) -> Vec<ViewRecorderEvent> {
        self.flush_pending_gap();
        self.queued_bytes = 0;
        self.queue.drain(..).collect()
    }

    fn push_boundary(&mut self, boundary: ViewBoundary) {
        self.queue.push_back(ViewRecorderEvent::Boundary(boundary));
    }

    fn record_gap(&mut self, sequence: u64, tick: u32, reason: ViewGapReason) {
        self.total_dropped = self.total_dropped.saturating_add(1);
        self.force_next_keyframe = true;
        if let Some(gap) = self.pending_gap.as_mut() {
            if gap.can_coalesce(self.world_generation, sequence, tick, reason) {
                gap.last_missing_sequence = sequence;
                gap.last_missing_tick = tick;
                gap.dropped_count = gap.dropped_count.saturating_add(1);
                return;
            }
        }
        self.flush_pending_gap();
        self.total_gaps = self.total_gaps.saturating_add(1);
        self.pending_gap = Some(ViewGapMarker {
            world_generation: self.world_generation,
            first_missing_sequence: sequence,
            last_missing_sequence: sequence,
            first_missing_tick: tick,
            last_missing_tick: tick,
            dropped_count: 1,
            reason,
        });
    }

    fn flush_pending_gap(&mut self) {
        if let Some(gap) = self.pending_gap.take() {
            self.queue.push_back(ViewRecorderEvent::Gap(gap));
        }
    }
}

fn event_payload_bytes(event: &ViewRecorderEvent) -> usize {
    match event {
        ViewRecorderEvent::Frame(frame) => frame.payload_bytes(),
        ViewRecorderEvent::Boundary(_) | ViewRecorderEvent::Gap(_) => 0,
    }
}

/// Multi-viewer continuous recording hub owned by a single room thread.
///
/// Mirrors OpenWatch's `Recorder.views` map: each authorized viewer gets an isolated bounded
/// [`ViewRecorder`] so saturation or slow I/O on one viewer never affects another viewer or
/// neighboring rooms.
#[derive(Clone, Debug, Default)]
pub struct ViewRecorderHub {
    recorders: BTreeMap<u32, ViewRecorder>,
    forgotten: Vec<ViewBoundary>,
}

impl ViewRecorderHub {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.recorders.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.recorders.len()
    }

    /// Registers or replaces an authorized viewpoint recorder.
    pub fn add_viewer(
        &mut self,
        auth: ViewAuthorization,
        world_generation: u64,
        config: ViewRecorderConfig,
    ) -> Result<(), ViewRecorderError> {
        let recorder = ViewRecorder::new(auth, world_generation, config)?;
        self.recorders.insert(auth.viewer_entity, recorder);
        Ok(())
    }

    /// Drops a viewer's recorder when the player disconnects (mirrors OpenWatch `Recorder.Forget`).
    ///
    /// Returns the removed recorder (if any) so callers can flush any remaining events offline.
    pub fn forget_viewer(&mut self, viewer_entity: u32, tick: u32) -> Option<ViewRecorder> {
        let mut recorder = self.recorders.remove(&viewer_entity)?;
        recorder.flush_pending_gap();
        self.forgotten.push(ViewBoundary::ViewerForgotten {
            world_generation: recorder.world_generation(),
            viewer_entity,
            tick,
        });
        Some(recorder)
    }

    /// Takes any accumulated [`ViewBoundary::ViewerForgotten`] markers since the last drain.
    pub fn take_forgotten_boundaries(&mut self) -> Vec<ViewBoundary> {
        std::mem::take(&mut self.forgotten)
    }

    #[must_use]
    pub fn get(&self, viewer_entity: u32) -> Option<&ViewRecorder> {
        self.recorders.get(&viewer_entity)
    }

    pub fn get_mut(&mut self, viewer_entity: u32) -> Option<&mut ViewRecorder> {
        self.recorders.get_mut(&viewer_entity)
    }

    /// Commits one tick to every active authorized viewpoint independently.
    ///
    /// A saturated queue on one viewer records a gap for that viewer alone while all other
    /// viewpoints continue recording normally.
    pub fn commit_frame(
        &mut self,
        world_generation: u64,
        tick: u32,
        items: &[ViewRecordItem],
        requested_keyframe: bool,
    ) -> Result<Vec<(u32, ViewRecordOutcome)>, ViewRecorderError> {
        let mut outcomes = Vec::with_capacity(self.recorders.len());
        for (&viewer, recorder) in &mut self.recorders {
            let outcome =
                recorder.commit_frame(world_generation, tick, items, requested_keyframe)?;
            outcomes.push((viewer, outcome));
        }
        Ok(outcomes)
    }

    /// Restarts all active viewpoint recorders into `new_generation`.
    pub fn restart_all(&mut self, new_generation: u64, tick: u32) {
        for recorder in self.recorders.values_mut() {
            recorder.restart(new_generation, tick);
        }
    }

    /// Completes all active viewpoint recorders at `tick`.
    pub fn complete_all(&mut self, tick: u32) {
        for recorder in self.recorders.values_mut() {
            recorder.complete(tick);
        }
    }

    /// Collects read-only stats across all registered viewers.
    #[must_use]
    pub fn stats(&self) -> Vec<ViewRecorderStats> {
        self.recorders.values().map(ViewRecorder::stats).collect()
    }
}

/// Serializable fixture/trace contract for offline verification of continuous view recording.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewRecordingTrace {
    pub version: u32,
    pub auth: ViewAuthorization,
    pub config: ViewRecorderConfig,
    pub events: Vec<ViewRecorderEvent>,
}

impl ViewRecordingTrace {
    pub fn from_json(raw: &str) -> Result<Self, ViewRecorderError> {
        let trace: Self =
            serde_json::from_str(raw).map_err(|err| ViewRecorderError::Json(err.to_string()))?;
        trace.validate()?;
        Ok(trace)
    }

    pub fn to_json(&self) -> Result<String, ViewRecorderError> {
        self.validate()?;
        serde_json::to_string_pretty(self).map_err(|err| ViewRecorderError::Json(err.to_string()))
    }

    pub fn validate(&self) -> Result<(), ViewRecorderError> {
        if self.version != VIEW_RECORDING_VERSION {
            return Err(ViewRecorderError::UnsupportedVersion {
                found: self.version,
                expected: VIEW_RECORDING_VERSION,
            });
        }
        if self.config.max_queued_frames == 0 {
            return Err(ViewRecorderError::ZeroQueueCapacity);
        }
        for event in &self.events {
            match event {
                ViewRecorderEvent::Gap(gap) => gap.validate()?,
                ViewRecorderEvent::Frame(frame) => {
                    for record in &frame.records {
                        if !self.auth.allows(record.visibility) {
                            return Err(ViewRecorderError::Json(format!(
                                "unauthorized record for entity {} leaked to viewer {}",
                                record.entity, self.auth.viewer_entity
                            )));
                        }
                    }
                }
                ViewRecorderEvent::Boundary(_) => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_JSON: &str =
        include_str!("../../../../../fixtures/behavior/replay-view-recording-v1.json");

    struct TestSink {
        capacity: usize,
        closed: bool,
        events: Vec<ViewRecorderEvent>,
    }

    impl TestSink {
        fn new(capacity: usize) -> Self {
            Self {
                capacity,
                closed: false,
                events: Vec::new(),
            }
        }
    }

    impl ViewFrameSink for TestSink {
        fn try_accept(&mut self, event: ViewRecorderEvent) -> SinkWriteResult {
            if self.closed {
                return SinkWriteResult::Closed;
            }
            if self.events.len() >= self.capacity {
                return SinkWriteResult::Full;
            }
            self.events.push(event);
            SinkWriteResult::Accepted
        }
    }

    fn auth(viewer: u32, team: u8, policy: ViewAccessPolicy) -> ViewAuthorization {
        ViewAuthorization {
            viewer_entity: viewer,
            view_body: viewer + 100,
            team,
            policy,
        }
    }

    #[test]
    fn fixture_deserializes_and_validates_authorized_view_trace() {
        let trace = ViewRecordingTrace::from_json(FIXTURE_JSON).expect("fixture must be valid");
        assert_eq!(trace.version, VIEW_RECORDING_VERSION);
        assert_eq!(trace.auth.viewer_entity, 10);
        assert_eq!(trace.auth.policy, ViewAccessPolicy::OwnTeamOnly);
        assert!(!trace.events.is_empty());

        let has_first = trace.events.iter().any(|e| {
            matches!(
                e,
                ViewRecorderEvent::Boundary(ViewBoundary::FirstFrame { .. })
            )
        });
        let has_gap = trace
            .events
            .iter()
            .any(|e| matches!(e, ViewRecorderEvent::Gap(_)));
        let has_restart = trace
            .events
            .iter()
            .any(|e| matches!(e, ViewRecorderEvent::Boundary(ViewBoundary::Restart { .. })));
        let has_completed = trace.events.iter().any(|e| {
            matches!(
                e,
                ViewRecorderEvent::Boundary(ViewBoundary::Completed { .. })
            )
        });
        assert!(has_first);
        assert!(has_gap);
        assert!(has_restart);
        assert!(has_completed);
    }

    #[test]
    fn records_only_authorized_data_with_no_cross_viewpoint_leakage() {
        let mut hub = ViewRecorderHub::new();
        let cfg = ViewRecorderConfig::default();
        hub.add_viewer(auth(1, 0, ViewAccessPolicy::OwnTeamOnly), 5, cfg)
            .expect("viewer 1");
        hub.add_viewer(auth(2, 1, ViewAccessPolicy::OwnTeamOnly), 5, cfg)
            .expect("viewer 2");
        hub.add_viewer(auth(99, 0, ViewAccessPolicy::ObserverTeams), 5, cfg)
            .expect("observer");

        let items = vec![
            ViewRecordItem::public(100, vec![0x01]),
            ViewRecordItem::team(200, 0, vec![0x0A]),
            ViewRecordItem::team(300, 1, vec![0x0B]),
            ViewRecordItem::private(400, 1, vec![0x11]),
            ViewRecordItem::private(500, 2, vec![0x22]),
        ];

        hub.commit_frame(5, 10, &items, false)
            .expect("commit frame");

        let v1_events = hub.get_mut(1).expect("v1").drain_all();
        let v1_frame = v1_events
            .iter()
            .find_map(|e| match e {
                ViewRecorderEvent::Frame(f) => Some(f),
                _ => None,
            })
            .expect("v1 frame");
        let v1_entities: Vec<u32> = v1_frame.records.iter().map(|r| r.entity).collect();
        assert_eq!(v1_entities, vec![100, 200, 400]);

        let v2_events = hub.get_mut(2).expect("v2").drain_all();
        let v2_frame = v2_events
            .iter()
            .find_map(|e| match e {
                ViewRecorderEvent::Frame(f) => Some(f),
                _ => None,
            })
            .expect("v2 frame");
        let v2_entities: Vec<u32> = v2_frame.records.iter().map(|r| r.entity).collect();
        assert_eq!(v2_entities, vec![100, 300, 500]);

        let obs_events = hub.get_mut(99).expect("obs").drain_all();
        let obs_frame = obs_events
            .iter()
            .find_map(|e| match e {
                ViewRecorderEvent::Frame(f) => Some(f),
                _ => None,
            })
            .expect("obs frame");
        let obs_entities: Vec<u32> = obs_frame.records.iter().map(|r| r.entity).collect();
        assert_eq!(obs_entities, vec![100, 200, 300]);
    }

    #[test]
    fn queue_saturation_marks_gap_while_neighboring_viewers_and_rooms_advance() {
        let mut room_a = ViewRecorderHub::new();
        let mut room_b = ViewRecorderHub::new();

        // Tight queue for room_a's slow viewer; generous queue for room_a's healthy viewer & room_b.
        room_a
            .add_viewer(
                auth(1, 0, ViewAccessPolicy::OwnTeamOnly),
                1,
                ViewRecorderConfig {
                    keyframe_interval_ticks: 10,
                    max_queued_frames: 2,
                    max_queued_bytes: DEFAULT_VIEW_MAX_QUEUED_BYTES,
                },
            )
            .expect("slow viewer");
        room_a
            .add_viewer(
                auth(2, 0, ViewAccessPolicy::OwnTeamOnly),
                1,
                ViewRecorderConfig::default(),
            )
            .expect("healthy viewer");
        room_b
            .add_viewer(
                auth(10, 0, ViewAccessPolicy::OwnTeamOnly),
                1,
                ViewRecorderConfig::default(),
            )
            .expect("neighbor room viewer");

        let payload = vec![ViewRecordItem::public(1, vec![0xAA; 8])];
        for tick in 1..=5 {
            let _outcomes_a = room_a
                .commit_frame(1, tick, &payload, false)
                .expect("room_a commit");
            let _outcomes_b = room_b
                .commit_frame(1, tick, &payload, false)
                .expect("room_b commit");
        }

        // Slow viewer recorded FirstFrame + frame 1, then hit saturation and coalesced dropped frames.
        let slow_stats = room_a.get(1).expect("slow").stats();
        assert_eq!(slow_stats.total_frames, 1);
        assert_eq!(slow_stats.total_gaps, 1);
        assert_eq!(slow_stats.total_dropped, 4);

        // Healthy viewer in the same room and viewer in neighboring room advanced cleanly.
        assert_eq!(room_a.get(2).expect("healthy").stats().total_frames, 5);
        assert_eq!(room_a.get(2).expect("healthy").stats().total_dropped, 0);
        assert_eq!(room_b.get(10).expect("neighbor").stats().total_frames, 5);
        assert_eq!(room_b.get(10).expect("neighbor").stats().total_dropped, 0);

        // Non-blocking drain leaves unaccepted events in place when sink is full.
        let mut sink = TestSink::new(1);
        let report = room_a
            .get_mut(1)
            .expect("slow")
            .drain_to_sink(&mut sink, 10);
        assert_eq!(report.accepted, 1);
        assert!(report.blocked_full);
        assert!(report.remaining > 0);

        // Once sink has capacity, the gap marker is emitted and the next accepted frame is a keyframe.
        sink.capacity = 32;
        let drained = room_a
            .get_mut(1)
            .expect("slow")
            .drain_to_sink(&mut sink, 32);
        assert!(!drained.blocked_full);
        let gap = sink
            .events
            .iter()
            .find_map(|e| match e {
                ViewRecorderEvent::Gap(g) => Some(*g),
                _ => None,
            })
            .expect("coalesced gap marker");
        assert_eq!(gap.dropped_count, 4);
        assert_eq!(gap.first_missing_tick, 2);
        assert_eq!(gap.last_missing_tick, 5);
        assert_eq!(gap.reason, ViewGapReason::QueueFull);

        let resume = room_a
            .get_mut(1)
            .expect("slow")
            .commit_frame(1, 6, &payload, false)
            .expect("resume after gap");
        assert!(matches!(
            resume,
            ViewRecordOutcome::Recorded {
                is_keyframe: true,
                first_frame: false,
                ..
            }
        ));
    }

    #[test]
    fn first_frame_restart_and_normal_completion_produce_verifiable_boundaries() {
        let mut rec = ViewRecorder::new(
            auth(7, 0, ViewAccessPolicy::OwnTeamOnly),
            10,
            ViewRecorderConfig {
                keyframe_interval_ticks: 63,
                max_queued_frames: 16,
                max_queued_bytes: DEFAULT_VIEW_MAX_QUEUED_BYTES,
            },
        )
        .expect("recorder");

        let item = vec![ViewRecordItem::public(7, vec![0x42])];
        assert_eq!(
            rec.commit_frame(10, 1, &item, false).expect("first frame"),
            ViewRecordOutcome::Recorded {
                sequence: 1,
                is_keyframe: true,
                first_frame: true,
            }
        );
        assert_eq!(
            rec.commit_frame(10, 2, &item, false).expect("delta frame"),
            ViewRecordOutcome::Recorded {
                sequence: 2,
                is_keyframe: false,
                first_frame: false,
            }
        );

        // Restart into generation 11.
        rec.restart(11, 3);
        assert_eq!(
            rec.commit_frame(11, 0, &item, false)
                .expect("post-restart first frame"),
            ViewRecordOutcome::Recorded {
                sequence: 4,
                is_keyframe: true,
                first_frame: true,
            }
        );
        rec.complete(1);

        // Commits after normal completion are ignored without corrupting the boundary.
        assert_eq!(
            rec.commit_frame(11, 2, &item, false)
                .expect("ignored after complete"),
            ViewRecordOutcome::IgnoredAfterComplete
        );

        let events = rec.drain_all();
        let boundaries: Vec<ViewBoundary> = events
            .iter()
            .filter_map(|e| match e {
                ViewRecorderEvent::Boundary(b) => Some(*b),
                _ => None,
            })
            .collect();

        assert_eq!(
            boundaries,
            vec![
                ViewBoundary::FirstFrame {
                    world_generation: 10,
                    sequence: 1,
                    tick: 1,
                },
                ViewBoundary::Restart {
                    previous_generation: 10,
                    new_generation: 11,
                    sequence: 3,
                    tick: 3,
                },
                ViewBoundary::FirstFrame {
                    world_generation: 11,
                    sequence: 4,
                    tick: 0,
                },
                ViewBoundary::Completed {
                    world_generation: 11,
                    sequence: 5,
                    tick: 1,
                    total_frames: 1,
                    total_gaps: 0,
                    total_dropped: 0,
                },
            ]
        );
    }

    #[test]
    fn rejects_generation_mismatch_tick_regression_and_leaked_fixture() {
        let mut rec = ViewRecorder::new(
            auth(5, 0, ViewAccessPolicy::OwnTeamOnly),
            2,
            ViewRecorderConfig::default(),
        )
        .expect("recorder");

        assert_eq!(
            rec.commit_frame(99, 1, &[], false),
            Err(ViewRecorderError::WorldGenerationMismatch {
                found: 99,
                expected: 2,
            })
        );
        let _ = rec.commit_frame(2, 10, &[], false).expect("tick 10");
        assert_eq!(
            rec.commit_frame(2, 9, &[], false),
            Err(ViewRecorderError::TickRegression {
                viewer: 5,
                previous: 10,
                found: 9,
            })
        );

        let leaked = ViewRecordingTrace {
            version: VIEW_RECORDING_VERSION,
            auth: auth(5, 0, ViewAccessPolicy::OwnTeamOnly),
            config: ViewRecorderConfig::default(),
            events: vec![ViewRecorderEvent::Frame(RecordedViewFrame {
                viewer_entity: 5,
                view_body: 105,
                world_generation: 2,
                sequence: 1,
                tick: 1,
                is_keyframe: true,
                records: vec![ViewRecordItem::team(99, 1, vec![0xFF])],
            })],
        };
        assert!(leaked.validate().is_err());
    }
}
