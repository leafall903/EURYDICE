//! Frame-aligned owner movement corrections and the command replay window.
//!
//! Follows `ow174/game/correction.py`. A correction describes the state after
//! its command frame. The packet can carry it once that frame has passed and
//! the owner has acknowledged this body's create.

use std::collections::VecDeque;

use orpheus_core::Movement;

const HISTORY: usize = 64;
// Protocol floor: the client retains input from ACK - 1, so replaying after F
// requires at least F + 1 when RTT <= 1 frame.
pub const MIN_ACK_LEAD: u32 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BodyLifetime {
    entity: u32,
    generation: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Correction {
    body: BodyLifetime,
    frame: u32,
    pose: Movement,
}

impl Correction {
    pub fn frame(&self) -> u32 {
        self.frame
    }

    pub fn limit_replay_ack(&self, newest: u32) -> u32 {
        self.limit_replay_ack_with_lead(newest, MIN_ACK_LEAD)
    }

    pub fn limit_replay_ack_with_lead(&self, newest: u32, ack_lead: u32) -> u32 {
        newest.min(self.frame.saturating_add(ack_lead.max(MIN_ACK_LEAD)))
    }

    pub fn entity(&self) -> u32 {
        self.body.entity
    }

    pub fn pose(&self) -> Movement {
        self.pose
    }
}

/// State for a body whose mover and statescript are eligible for correction.
/// Renew the generation when replacing the mover or reusing the entity ID.
pub struct CorrectionHistory {
    body: BodyLifetime,
    poses: VecDeque<Movement>,
    corrected: Option<u32>,
    processed_at_spawn: Option<u32>,
    impulse_correction: Option<(u32, u32)>,
    measured_rtt_us: Option<u32>,
    ack_lead_frames: u32,
    /// First frame of the active Attach hold (`HeldOn`), if any.
    held_from: Option<u32>,
    /// Most recent frame recorded while `HeldOn` is active.
    held_at: Option<u32>,
    /// Frozen `air_ticks` value captured while a facing Attach hold (`HeldOn`) is active.
    ///
    /// OpenWatch provenance: `internal/game/mover/parent.go` (`HeldOn`).
    held_air_ticks: Option<u32>,
}

impl CorrectionHistory {
    pub fn new(entity: u32, generation: u64) -> Self {
        Self {
            body: BodyLifetime { entity, generation },
            poses: VecDeque::with_capacity(HISTORY),
            corrected: None,
            processed_at_spawn: None,
            impulse_correction: None,
            measured_rtt_us: None,
            ack_lead_frames: MIN_ACK_LEAD,
            held_from: None,
            held_at: None,
            held_air_ticks: None,
        }
    }

    /// Update the dynamic ACK lead and correction tail duration from measured RTT.
    pub fn set_measured_rtt_us(&mut self, rtt_us: u32, frame_us: u32) {
        self.measured_rtt_us = Some(rtt_us);
        if let Some(frames) = rtt_us.checked_div(frame_us) {
            self.ack_lead_frames = frames.max(MIN_ACK_LEAD);
        }
    }

    pub fn ack_lead(&self) -> u32 {
        self.ack_lead_frames
    }

    pub fn motion_tail_us(&self, frame_us: u32) -> u32 {
        let floor = frame_us.saturating_mul(self.ack_lead_frames.max(MIN_ACK_LEAD));
        match self.measured_rtt_us {
            Some(rtt_us) => rtt_us.saturating_mul(2).max(floor),
            None => floor,
        }
    }

    /// Open or extend the correction window when authoritative state diverges from prediction.
    pub fn record_divergence(&mut self, frame: u32, frame_us: u32, position_error: f64) {
        if position_error.is_finite() && position_error > 0.0 {
            let tail_us = self.motion_tail_us(frame_us);
            self.motion_correction_window(frame, frame_us, tail_us, true);
        }
    }

    /// Open a correction window for air-tick drift unless `HeldOn` is currently freezing it.
    ///
    /// OpenWatch provenance: `internal/game/mover/parent.go` (`HeldOn`). During delayed
    /// acknowledgments while held on an Attach parent with facing active, the client skips
    /// counting air ticks; freezing drift here prevents spurious correction windows while
    /// preserving EURYDICE's RTT-scaled `BodyLifetime` bounds once released.
    pub fn record_air_tick_divergence(
        &mut self,
        frame: u32,
        frame_us: u32,
        server_air_ticks: u32,
        client_air_ticks: u32,
    ) {
        if self.held_air_ticks.is_some() {
            return;
        }
        if server_air_ticks != client_air_ticks {
            let tail_us = self.motion_tail_us(frame_us);
            self.motion_correction_window(frame, frame_us, tail_us, true);
        }
    }

    /// Engage an Attach hold (`HeldOn`) for the most recently recorded pose.
    ///
    /// Records the parent frame `(parent, sub)` with zero velocity at `local`. When `faced`
    /// is true, freezes `air_ticks` to the prior contiguous frame's value so delayed client
    /// acknowledgments do not accumulate spurious air-tick drift.
    ///
    /// OpenWatch provenance: `internal/game/mover/parent.go` (`HeldOn`).
    pub fn set_held_on(&mut self, parent: u32, sub: u32, local: [f64; 3], faced: bool) {
        let Some(frame) = self.poses.back().and_then(|last| last.frame) else {
            return;
        };
        let prev_state = self
            .poses
            .len()
            .checked_sub(2)
            .and_then(|idx| self.poses.get(idx))
            .and_then(|prev| Some((prev.frame?, prev.air_ticks)));
        let Some(last) = self.poses.back_mut() else {
            return;
        };
        let follows =
            prev_state.is_some_and(|(prev_frame, _)| prev_frame.saturating_add(1) == frame);
        let held_air_ticks = if faced {
            let frozen = prev_state
                .filter(|_| follows)
                .map_or(last.air_ticks, |(_, prev_air_ticks)| prev_air_ticks);
            last.air_ticks = frozen;
            Some(frozen)
        } else {
            None
        };
        last.parent = Some((parent, sub));
        last.position = local;
        last.velocity = [0.0; 3];
        self.held_air_ticks = held_air_ticks;
        if !follows || self.held_at != Some(frame.saturating_sub(1)) {
            self.held_from = Some(frame);
        }
        self.held_at = Some(frame);
    }

    /// Clear the active `HeldOn` hold so air-tick progression and drift detection resume cleanly.
    pub fn release_held_on(&mut self) {
        self.held_from = None;
        self.held_at = None;
        self.held_air_ticks = None;
    }

    /// Return the first frame of the active `HeldOn` hold if the newest pose is held.
    pub fn held_from(&self) -> Option<u32> {
        let newest = self.poses.back()?.frame?;
        (self.held_at == Some(newest)).then_some(self.held_from?)
    }

    /// Whether `HeldOn` is currently freezing air-tick drift.
    pub fn is_held_air_ticks_frozen(&self) -> bool {
        self.held_air_ticks.is_some()
    }

    /// Commands consumed before this body was created do not belong in its replay window.
    pub fn with_processed_at_spawn(mut self, processed: Option<u32>) -> Self {
        self.processed_at_spawn = processed;
        self
    }

    /// Open or extend the server-only motion correction window through this frame's tail.
    pub fn server_motion(&mut self, frame: u32, frame_us: u32) {
        let tail_us = self.motion_tail_us(frame_us);
        self.server_motion_with_tail(frame, frame_us, tail_us);
    }

    /// Open or extend the server-only motion correction window with an explicit tail duration.
    pub fn server_motion_with_tail(&mut self, frame: u32, frame_us: u32, tail_us: u32) {
        self.motion_correction_window(frame.saturating_add(1), frame_us, tail_us, false);
    }

    /// Correct a swept displacement starting with the pose where it actually moved.
    pub fn swept_motion(&mut self, first_moved_frame: u32, frame_us: u32) {
        let tail_us = self.motion_tail_us(frame_us);
        self.motion_correction_window(first_moved_frame, frame_us, tail_us, true);
    }

    fn motion_correction_window(
        &mut self,
        first: u32,
        frame_us: u32,
        tail_us: u32,
        include_earlier_frame: bool,
    ) {
        if frame_us == 0 || tail_us == 0 {
            return;
        }
        let through = first.saturating_add((tail_us - 1) / frame_us);
        self.impulse_correction = Some(match self.impulse_correction {
            Some((prev_first, prev_through)) => (
                if include_earlier_frame {
                    prev_first.min(first)
                } else {
                    prev_first
                },
                prev_through.max(through),
            ),
            None => (first, through),
        });
    }

    /// Open or extend a walking-ability correction window from `start_frame`.
    pub fn walking_ability_window(&mut self, start_frame: u32, frame_us: u32) {
        let tail_us = self.motion_tail_us(frame_us);
        self.motion_correction_window(start_frame, frame_us, tail_us, true);
    }

    pub fn impulse_correction(&self) -> Option<(u32, u32)> {
        self.impulse_correction
    }

    /// Save each simulated pose, including recovered poses in a command gap.
    /// Only increasing, explicit command frames belong to this lifetime.
    pub fn record(&mut self, mut pose: Movement) -> bool {
        let Some(frame) = pose.frame else {
            return false;
        };
        if self.processed_at_spawn.is_some_and(|spawn| frame < spawn)
            || self
                .poses
                .back()
                .and_then(|pose| pose.frame)
                .is_some_and(|last| frame <= last)
        {
            return false;
        }
        if let Some(frozen_air_ticks) = self.held_air_ticks {
            pose.air_ticks = frozen_air_ticks;
            if self.held_at.is_some_and(|at| at.saturating_add(1) == frame) {
                self.held_at = Some(frame);
            }
        }
        if self.poses.len() == HISTORY {
            self.poses.pop_front();
        }
        self.poses.push_back(pose);
        true
    }

    pub fn corrected(&self) -> Option<u32> {
        self.corrected
    }

    fn snapshot_for(&self, tick: u32) -> Option<(u32, Movement)> {
        self.poses
            .iter()
            .rev()
            .find_map(|&pose| {
                let frame = pose.frame?;
                (frame <= tick).then_some((frame, pose))
            })
            .filter(|&(frame, _)| {
                self.corrected.is_none_or(|sent| frame > sent)
                    && self
                        .impulse_correction
                        .is_none_or(|(first, _)| frame >= first)
            })
    }

    pub fn candidate(&self, tick: u32, create_arrived: bool) -> Option<Correction> {
        self.candidate_with_mode(tick, create_arrived, true)
    }

    /// Return a correction candidate only when `create_arrived` and either the
    /// body mode always corrects or a server-only `impulse_correction` window is open.
    pub fn candidate_with_mode(
        &self,
        tick: u32,
        create_arrived: bool,
        always_correct: bool,
    ) -> Option<Correction> {
        if !create_arrived || (!always_correct && self.impulse_correction.is_none()) {
            return None;
        }
        let (frame, pose) = self.snapshot_for(tick)?;
        Some(Correction {
            body: self.body,
            frame,
            pose,
        })
    }

    /// Use the correction only if this exact candidate is in the packet under
    /// consideration. Until the first send, a usable pose already caps the ACK
    /// even when the body create or packet budget holds that pose back.
    ///
    /// A sent correction holds the replay point only while a newer usable pose
    /// is still waiting to go out. Once every recorded pose at or before the
    /// tick has been sent (a command gap inside an open impulse window), the
    /// client already applied that correction and re-pinpointing the ACK at
    /// its frame rewinds the client to the stale pose on every later packet.
    /// In-flight protection is the caller's delivery-tracked pending correction.
    pub fn command_ack(
        &self,
        tick: u32,
        latest_input: Option<u32>,
        selected: Option<&Correction>,
    ) -> u32 {
        let newest = latest_input.unwrap_or(tick);
        let replay_from = selected
            .filter(|candidate| candidate.body == self.body)
            .map(Correction::frame)
            .or_else(|| {
                self.snapshot_for(tick)
                    .map(|(frame, _)| self.corrected.unwrap_or(frame))
            })
            .unwrap_or(tick);
        // A fresh body can have no usable pose yet while the room clock trails
        // the input stream. Its initial pose already replaces the earlier history.
        let replay_from = replay_from.max(self.processed_at_spawn.unwrap_or_default());
        newest.min(replay_from.saturating_add(self.ack_lead_frames))
    }

    /// Commit after the selected datagram has been sent successfully.
    pub fn sent(&mut self, correction: &Correction) -> bool {
        if correction.body != self.body
            || self.corrected.is_some_and(|sent| correction.frame <= sent)
        {
            return false;
        }
        self.corrected = Some(correction.frame);
        if self
            .impulse_correction
            .is_some_and(|(_, through)| correction.frame >= through)
        {
            self.impulse_correction = None;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose_at(frame: u32, air_ticks: u32) -> Movement {
        Movement {
            frame: Some(frame),
            air_ticks,
            ..Movement::default()
        }
    }

    #[test]
    fn held_on_freezes_air_ticks_during_delayed_acks_and_resumes_on_release() {
        let mut history = CorrectionHistory::new(42, 7);
        history.set_measured_rtt_us(128_000, 16_000);
        assert!(history.record(pose_at(10, 5)));
        assert!(history.record(pose_at(11, 6)));

        history.set_held_on(900, 3, [1.0, 2.0, 3.0], true);
        assert_eq!(history.held_from(), Some(11));
        assert!(history.is_held_air_ticks_frozen());
        let held_pose = history.poses.back().copied().unwrap();
        assert_eq!(held_pose.parent, Some((900, 3)));
        assert_eq!(held_pose.position, [1.0, 2.0, 3.0]);
        assert_eq!(held_pose.velocity, [0.0; 3]);
        assert_eq!(held_pose.air_ticks, 5);

        // During delayed acks, air ticks stay frozen and spurious air-tick drift opens no window.
        assert!(history.record(pose_at(12, 7)));
        assert!(history.record(pose_at(13, 8)));
        assert_eq!(history.poses.back().unwrap().air_ticks, 5);
        assert_eq!(history.held_from(), Some(11));
        history.record_air_tick_divergence(13, 16_000, 8, 5);
        assert_eq!(history.impulse_correction(), None);
        assert_eq!(history.candidate_with_mode(13, true, false).is_none(), true);

        // Releasing HeldOn resumes normal air-tick progression and RTT-scaled correction windows.
        history.release_held_on();
        assert_eq!(history.held_from(), None);
        assert!(!history.is_held_air_ticks_frozen());
        assert!(history.record(pose_at(14, 9)));
        assert_eq!(history.poses.back().unwrap().air_ticks, 9);
        history.record_air_tick_divergence(14, 16_000, 9, 5);
        assert_eq!(history.impulse_correction(), Some((14, 29)));
        assert_eq!(
            history
                .candidate_with_mode(14, true, false)
                .unwrap()
                .frame(),
            14
        );
    }

    #[test]
    fn held_on_without_facing_does_not_freeze_air_ticks() {
        let mut history = CorrectionHistory::new(42, 7);
        assert!(history.record(pose_at(20, 3)));
        assert!(history.record(pose_at(21, 4)));

        history.set_held_on(77, 0, [0.0, 1.0, 0.0], false);
        assert_eq!(history.held_from(), Some(21));
        assert!(!history.is_held_air_ticks_frozen());
        assert_eq!(history.poses.back().unwrap().air_ticks, 4);
        assert!(history.record(pose_at(22, 5)));
        assert_eq!(history.poses.back().unwrap().air_ticks, 5);
    }

    #[test]
    fn held_on_non_contiguous_frame_resets_held_from() {
        let mut history = CorrectionHistory::new(42, 7);
        assert!(history.record(pose_at(30, 1)));
        assert!(history.record(pose_at(31, 2)));
        history.set_held_on(50, 1, [0.0; 3], true);
        assert_eq!(history.held_from(), Some(31));

        // Gap in command frames drops contiguous hold continuity.
        assert!(history.record(pose_at(35, 6)));
        assert_eq!(history.held_from(), None);
        history.set_held_on(50, 1, [0.0; 3], true);
        assert_eq!(history.held_from(), Some(35));
    }

    #[test]
    fn held_on_preserves_rtt_ack_lead_and_body_lifetime_bounds() {
        let mut history = CorrectionHistory::new(99, 3);
        history.set_measured_rtt_us(160_000, 16_000);
        assert!(history.record(pose_at(100, 2)));
        assert!(history.record(pose_at(101, 3)));
        history.set_held_on(12, 4, [0.5, 0.0, -0.5], true);

        let ack = history.command_ack(101, Some(150), None);
        assert_eq!(ack, 111);
        assert_eq!(history.ack_lead(), 10);

        let wrong_body = Correction {
            body: BodyLifetime {
                entity: 99,
                generation: 2,
            },
            frame: 101,
            pose: pose_at(101, 2),
        };
        assert!(!history.sent(&wrong_body));
    }
}
