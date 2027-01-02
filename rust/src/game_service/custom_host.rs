//! Live custom-game host controls routed through `RoomCommand`.
//!
//! Reference design adapted from OpenWatch `internal/gamehost/host.go` (`SetAI`,
//! `EndMatch`, same-map `RestartMatch`) and `internal/gamehost/types.go`
//! (`PauseOnDisconnect`, `MinimumLatencyNS`), LicenseRef-OpenWatch-Snapshot-1.0.
//! Retains EURYDICE's typed `RoomCommand` message-passing boundary between
//! `UdpRouter` and each `ResidentRoom` thread.

use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};

use thiserror::Error;

/// Upper bound for custom-game minimum round-trip latency (1 second in ns).
pub const MAX_MINIMUM_LATENCY_NS: i64 = 1_000_000_000;

/// AI difficulty tiers matching the custom-game room lobby protocol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CustomAiDifficulty {
    Easy = 1,
    Medium = 2,
    Hard = 3,
}

impl CustomAiDifficulty {
    pub const fn from_level(level: u8) -> Option<Self> {
        match level {
            1 => Some(Self::Easy),
            2 => Some(Self::Medium),
            3 => Some(Self::Hard),
            _ => None,
        }
    }

    pub const fn level(self) -> u8 {
        self as u8
    }
}

/// One custom-game AI row keyed by the lobby's stable row ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CustomAiSpec {
    pub id: u64,
    pub hero: u64,
    /// Team index: `0` or `1`.
    pub team: u8,
    pub difficulty: CustomAiDifficulty,
}

/// Result of reconciling the room's AI roster against a new `SetAI` snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SetAiReport {
    pub added: Vec<u64>,
    pub removed: Vec<u64>,
    pub moved: Vec<u64>,
}

/// Host options configurable on a custom-game room.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CustomHostOptions {
    pub custom: bool,
    pub pause_on_disconnect: bool,
    pub minimum_latency_ns: i64,
}

/// Map/mode identity checked before allowing an in-place `RestartMatch`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CustomRestartTarget {
    pub map_guid: u64,
    pub mode_guid: u64,
}

/// Errors returned by live custom-game host controls.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum CustomHostError {
    #[error("match not found or already ended")]
    MatchEnded,
    #[error("match cannot be restarted in place on another map or mode")]
    RestartElsewhere,
    #[error("duplicate AI row id {0}")]
    DuplicateAiId(u64),
    #[error("invalid AI team {0}; expected 0 or 1")]
    InvalidAiTeam(u8),
    #[error("minimum latency {0}ns is out of range (0..={MAX_MINIMUM_LATENCY_NS})")]
    InvalidMinimumLatency(i64),
}

/// Outcome of an `EndMatch` command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndMatchReport {
    /// True when a custom match was actively ended; false when ignored.
    pub ended: bool,
    /// Number of connected peers notified / sent home.
    pub notified_peers: usize,
}

/// Outcome of a same-map `RestartMatch` command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RestartMatchReport {
    pub generation: u64,
    pub kept_peers: usize,
    pub dropped_peers: usize,
}

/// Validate `minimum_latency_ns` against `0..=MAX_MINIMUM_LATENCY_NS`.
pub fn validate_minimum_latency_ns(latency_ns: i64) -> Result<i64, CustomHostError> {
    if !(0..=MAX_MINIMUM_LATENCY_NS).contains(&latency_ns) {
        return Err(CustomHostError::InvalidMinimumLatency(latency_ns));
    }
    Ok(latency_ns)
}

/// Per-room live custom-game host control state.
#[derive(Clone, Debug, Default)]
pub(super) struct CustomHostState {
    custom: bool,
    pause_on_disconnect: bool,
    minimum_latency_ns: i64,
    ended: bool,
    restart_generation: u64,
    paused_since: Option<(u32, Duration)>,
    paused_ticks_total: u32,
    paused_duration_total: Duration,
    ai_roster: BTreeMap<u64, CustomAiSpec>,
}

impl CustomHostState {
    pub(super) fn configure(&mut self, options: CustomHostOptions) -> Result<(), CustomHostError> {
        let latency = validate_minimum_latency_ns(options.minimum_latency_ns)?;
        self.custom = options.custom;
        self.pause_on_disconnect = options.pause_on_disconnect;
        self.minimum_latency_ns = latency;
        Ok(())
    }

    pub(super) fn is_paused(&self) -> bool {
        self.paused_since.is_some()
    }

    pub(super) fn set_ai(&mut self, next: &[CustomAiSpec]) -> Result<SetAiReport, CustomHostError> {
        if !self.custom || self.ended {
            return Ok(SetAiReport::default());
        }
        let mut seen = HashSet::with_capacity(next.len());
        let mut validated = BTreeMap::new();
        for &spec in next {
            if !seen.insert(spec.id) {
                return Err(CustomHostError::DuplicateAiId(spec.id));
            }
            if spec.team > 1 {
                return Err(CustomHostError::InvalidAiTeam(spec.team));
            }
            validated.insert(spec.id, spec);
        }

        let mut report = SetAiReport::default();
        for &id in self.ai_roster.keys() {
            if !validated.contains_key(&id) {
                report.removed.push(id);
            }
        }
        for (&id, &spec) in &validated {
            match self.ai_roster.get(&id) {
                None => report.added.push(id),
                Some(&prev) if prev != spec => report.moved.push(id),
                Some(_) => {}
            }
        }
        self.ai_roster = validated;
        Ok(report)
    }

    pub(super) fn end_match(&mut self) -> bool {
        if !self.custom || self.ended {
            return false;
        }
        self.ended = true;
        self.paused_since = None;
        true
    }

    pub(super) fn restart_match(
        &mut self,
        current_map_guid: u64,
        current_mode_guid: u64,
        target: CustomRestartTarget,
    ) -> Result<u64, CustomHostError> {
        if target.map_guid != current_map_guid || target.mode_guid != current_mode_guid {
            return Err(CustomHostError::RestartElsewhere);
        }
        self.ended = false;
        self.paused_since = None;
        self.paused_ticks_total = 0;
        self.paused_duration_total = Duration::ZERO;
        self.restart_generation = self.restart_generation.saturating_add(1);
        Ok(self.restart_generation)
    }

    pub(super) fn on_human_disconnect(&mut self, global_tick: u32, global_now: Duration) -> bool {
        if !self.pause_on_disconnect || self.ended || self.paused_since.is_some() {
            return false;
        }
        self.paused_since = Some((global_tick, global_now));
        true
    }

    pub(super) fn resume(&mut self, global_tick: u32, global_now: Duration) -> bool {
        let Some((start_tick, start_now)) = self.paused_since.take() else {
            return false;
        };
        self.paused_ticks_total = self
            .paused_ticks_total
            .saturating_add(global_tick.saturating_sub(start_tick));
        self.paused_duration_total = self
            .paused_duration_total
            .saturating_add(global_now.saturating_sub(start_now));
        true
    }

    #[cfg(any(test, not(feature = "inspector")))]
    pub(super) fn effective_tick(&self, global_tick: u32) -> u32 {
        match self.paused_since {
            Some((start_tick, _)) => start_tick.saturating_sub(self.paused_ticks_total),
            None => global_tick.saturating_sub(self.paused_ticks_total),
        }
    }

    #[cfg(any(test, not(feature = "inspector")))]
    pub(super) fn effective_now(&self, global_now: Duration) -> Duration {
        match self.paused_since {
            Some((_, start_now)) => start_now.saturating_sub(self.paused_duration_total),
            None => global_now.saturating_sub(self.paused_duration_total),
        }
    }

    #[cfg(test)]
    pub(super) fn minimum_latency_ns(&self) -> i64 {
        self.minimum_latency_ns
    }

    #[cfg(test)]
    pub(super) fn ai_roster(&self) -> &BTreeMap<u64, CustomAiSpec> {
        &self.ai_roster
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ai(id: u64, hero: u64, team: u8, difficulty: CustomAiDifficulty) -> CustomAiSpec {
        CustomAiSpec {
            id,
            hero,
            team,
            difficulty,
        }
    }

    #[test]
    fn set_ai_adds_removes_and_moves_without_duplicates() {
        let mut state = CustomHostState::default();
        assert_eq!(
            state.configure(CustomHostOptions {
                custom: true,
                pause_on_disconnect: false,
                minimum_latency_ns: 0,
            }),
            Ok(())
        );

        let initial = vec![
            ai(10, 0x100, 0, CustomAiDifficulty::Easy),
            ai(20, 0x200, 1, CustomAiDifficulty::Medium),
        ];
        let added = state.set_ai(&initial).unwrap();
        assert_eq!(added.added, vec![10, 20]);
        assert!(added.removed.is_empty());
        assert!(added.moved.is_empty());
        assert_eq!(state.ai_roster().len(), 2);

        // Move 10 to team 1, keep 20 unchanged, remove nothing, add 30.
        let updated = vec![
            ai(10, 0x100, 1, CustomAiDifficulty::Easy),
            ai(20, 0x200, 1, CustomAiDifficulty::Medium),
            ai(30, 0x300, 0, CustomAiDifficulty::Hard),
        ];
        let diff = state.set_ai(&updated).unwrap();
        assert_eq!(diff.added, vec![30]);
        assert_eq!(diff.moved, vec![10]);
        assert!(diff.removed.is_empty());

        // Remove 20 and 30.
        let shrunk = vec![ai(10, 0x100, 1, CustomAiDifficulty::Easy)];
        let removed = state.set_ai(&shrunk).unwrap();
        assert_eq!(removed.removed, vec![20, 30]);
        assert!(removed.added.is_empty());
        assert!(removed.moved.is_empty());
        assert_eq!(state.ai_roster().len(), 1);

        // Reject duplicate IDs atomically without corrupting existing roster.
        let dup = vec![
            ai(10, 0x100, 0, CustomAiDifficulty::Easy),
            ai(10, 0x200, 1, CustomAiDifficulty::Hard),
        ];
        assert_eq!(state.set_ai(&dup), Err(CustomHostError::DuplicateAiId(10)));
        assert_eq!(state.ai_roster().get(&10).map(|s| s.team), Some(1));

        // Reject out-of-range team atomically.
        let bad_team = vec![ai(10, 0x100, 2, CustomAiDifficulty::Easy)];
        assert_eq!(
            state.set_ai(&bad_team),
            Err(CustomHostError::InvalidAiTeam(2))
        );
        assert_eq!(state.ai_roster().get(&10).map(|s| s.team), Some(1));
    }

    #[test]
    fn set_ai_and_end_match_ignored_for_non_custom_room() {
        let mut state = CustomHostState::default();
        let report = state
            .set_ai(&[ai(1, 0x100, 0, CustomAiDifficulty::Easy)])
            .unwrap();
        assert_eq!(report, SetAiReport::default());
        assert!(state.ai_roster().is_empty());
        assert!(!state.end_match());
    }

    #[test]
    fn restart_match_rejects_cross_map_or_mode_and_allows_same_map() {
        let mut state = CustomHostState::default();
        assert_eq!(
            state.configure(CustomHostOptions {
                custom: true,
                pause_on_disconnect: true,
                minimum_latency_ns: 0,
            }),
            Ok(())
        );
        assert!(state.end_match());
        assert!(!state.end_match());

        assert_eq!(
            state.restart_match(
                0x800,
                0x230,
                CustomRestartTarget {
                    map_guid: 0x801,
                    mode_guid: 0x230,
                }
            ),
            Err(CustomHostError::RestartElsewhere)
        );
        assert_eq!(
            state.restart_match(
                0x800,
                0x230,
                CustomRestartTarget {
                    map_guid: 0x800,
                    mode_guid: 0x231,
                }
            ),
            Err(CustomHostError::RestartElsewhere)
        );

        let generation = state
            .restart_match(
                0x800,
                0x230,
                CustomRestartTarget {
                    map_guid: 0x800,
                    mode_guid: 0x230,
                },
            )
            .unwrap();
        assert_eq!(generation, 1);
        assert!(state.end_match());
    }

    #[test]
    fn pause_on_disconnect_freezes_and_resumes_timers_without_loss() {
        let mut state = CustomHostState::default();
        assert_eq!(
            state.configure(CustomHostOptions {
                custom: true,
                pause_on_disconnect: true,
                minimum_latency_ns: 0,
            }),
            Ok(())
        );

        let t10 = Duration::from_secs(10);
        let t15 = Duration::from_secs(15);
        let t20 = Duration::from_secs(20);
        let t23 = Duration::from_secs(23);

        assert!(!state.is_paused());
        assert!(state.on_human_disconnect(100, t10));
        assert!(state.is_paused());
        // Second disconnect while already paused is a no-op and preserves original freeze time.
        assert!(!state.on_human_disconnect(150, t15));
        assert_eq!(state.effective_tick(200), 100);
        assert_eq!(state.effective_now(t20), t10);

        // Resume at t=20s (tick 200): 10s / 100 ticks elapsed while paused.
        assert!(state.resume(200, t20));
        assert!(!state.is_paused());
        assert!(!state.resume(210, t20));
        // Timers continue smoothly from tick 100 / 10s.
        assert_eq!(state.effective_tick(230), 130);
        assert_eq!(state.effective_now(t23), Duration::from_secs(13));
    }

    #[test]
    fn minimum_latency_validation_rejects_negative_and_excessive_values() {
        let mut state = CustomHostState::default();
        assert_eq!(
            validate_minimum_latency_ns(-1),
            Err(CustomHostError::InvalidMinimumLatency(-1))
        );
        assert_eq!(
            validate_minimum_latency_ns(MAX_MINIMUM_LATENCY_NS + 1),
            Err(CustomHostError::InvalidMinimumLatency(
                MAX_MINIMUM_LATENCY_NS + 1
            ))
        );
        assert_eq!(
            state.configure(CustomHostOptions {
                custom: true,
                pause_on_disconnect: false,
                minimum_latency_ns: 50_000_000,
            }),
            Ok(())
        );
        assert_eq!(state.minimum_latency_ns(), 50_000_000);
        assert_eq!(
            state.configure(CustomHostOptions {
                custom: true,
                pause_on_disconnect: false,
                minimum_latency_ns: -10,
            }),
            Err(CustomHostError::InvalidMinimumLatency(-10))
        );
        // Previous valid latency remains intact after failed update.
        assert_eq!(state.minimum_latency_ns(), 50_000_000);
    }
}
