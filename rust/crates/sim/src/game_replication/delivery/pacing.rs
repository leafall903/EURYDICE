//! Credit-bucket input pacing adapted from OpenWatch `internal/game/commands/commands.go`
//! (`Pace`, `paceSlack`, `ClientLead`; LicenseRef-OpenWatch-Snapshot-1.0).
//!
//! Bounds how far ahead of the server clock a client command may run and how many
//! simulation steps a burst may consume, while guaranteeing button-release edges
//! are never dropped by credit exhaustion.

use crate::commands::Command;

/// Default client lead bound in command frames (matches OpenWatch `commands.client_lead`).
pub const DEFAULT_CLIENT_LEAD: u32 = 16;

/// Credit refill slack above nominal rate (`1/8 = 0.125`), matching OpenWatch `paceSlack`.
pub const PACE_SLACK: f64 = 1.0 / 8.0;

/// Configuration parameters for [`InputPace`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputPaceConfig {
    /// Client command frames expected per packet frame tick.
    pub rate: f64,
    /// Maximum simulation frames a single command jump may consume.
    pub max_step: u32,
    /// Maximum accumulated step credit a client may spend in a burst.
    pub max_credit: u32,
    /// Maximum frames a command may lead the client's paced clock or packet tick.
    pub client_lead: u32,
}

impl Default for InputPaceConfig {
    fn default() -> Self {
        Self {
            rate: 1.0,
            max_step: 64,
            max_credit: 96,
            client_lead: DEFAULT_CLIENT_LEAD,
        }
    }
}

/// Per-peer credit-bucket input pacer.
///
/// The client's paced clock starts at `max(first_frame, tick)` and advances at
/// `rate` frames per packet tick. Credit refills at `rate * (1.0 + PACE_SLACK)`
/// capped at `max_credit`. Commands more than `max_step` behind the clock keep
/// a reserve of up to `2 * max_step` so catch-up bursts after a network stall
/// cannot starve newer commands.
#[derive(Clone, Debug)]
pub struct InputPace {
    config: InputPaceConfig,
    clock: f64,
    credit: f64,
    tick: u32,
    last: i64,
    started: bool,
    rejected: usize,
    release_bypasses: usize,
}

impl InputPace {
    pub fn new(config: InputPaceConfig) -> Self {
        Self {
            config,
            clock: 0.0,
            credit: 0.0,
            tick: 0,
            last: 0,
            started: false,
            rejected: 0,
            release_bypasses: 0,
        }
    }

    pub fn config(&self) -> InputPaceConfig {
        self.config
    }

    /// Returns whether `buttons` releases any button that was held in `prev_buttons`.
    #[inline]
    pub fn has_button_release(prev_buttons: u32, buttons: u32) -> bool {
        (prev_buttons & !buttons) != 0
    }

    /// Returns and clears the count of commands rejected since the last call.
    pub fn take_rejected(&mut self) -> usize {
        std::mem::take(&mut self.rejected)
    }

    /// Returns and clears the count of button-release commands admitted past credit limits.
    pub fn take_release_bypasses(&mut self) -> usize {
        std::mem::take(&mut self.release_bypasses)
    }

    /// Current available credit (for diagnostics and tests).
    pub fn credit(&self) -> f64 {
        self.credit
    }

    /// Current paced clock position (for diagnostics and tests).
    pub fn clock(&self) -> f64 {
        self.clock
    }

    fn advance_clock_and_credit(&mut self, frame: i64, tick: u32) {
        let most = f64::from(self.config.max_credit);
        if !self.started {
            self.clock = frame.max(i64::from(tick)) as f64;
            self.credit = most;
            self.tick = tick;
        }
        if tick > self.tick {
            let ticks = f64::from(tick - self.tick);
            self.clock += ticks * self.config.rate;
            self.credit = (self.credit + ticks * self.config.rate * (1.0 + PACE_SLACK)).min(most);
        }
        self.tick = tick;
    }

    fn exceeds_lead(&self, frame: i64, tick: u32) -> bool {
        let lead_limit = self.clock.max(f64::from(tick)) + f64::from(self.config.client_lead);
        (frame as f64) > lead_limit
    }

    /// Reports whether a command for `frame` is admitted at packet frame `tick`.
    pub fn admit(&mut self, frame: u32, tick: u32) -> bool {
        let f = i64::from(frame);
        self.advance_clock_and_credit(f, tick);
        if self.exceeds_lead(f, tick) {
            self.rejected = self.rejected.saturating_add(1);
            return false;
        }
        let max_step = i64::from(self.config.max_step);
        let cost = if self.started {
            (f - self.last).clamp(1, max_step)
        } else {
            1
        };
        let left = self.credit - cost as f64;
        let reserve =
            (2.0 * max_step as f64).min(self.clock + f64::from(self.config.client_lead) - f as f64);
        if left < 0.0 || ((f + max_step) as f64) < self.clock && left < reserve {
            self.rejected = self.rejected.saturating_add(1);
            return false;
        }
        self.credit = left;
        self.last = f;
        self.started = true;
        true
    }

    /// Like [`Self::admit`], but never drops a button-release edge due to credit exhaustion.
    ///
    /// Future commands strictly past `ClientLead` are still rejected as out-of-window.
    pub fn admit_command(&mut self, command: &Command, tick: u32, prev_buttons: u32) -> bool {
        if self.admit(command.frame, tick) {
            return true;
        }
        let f = i64::from(command.frame);
        if Self::has_button_release(prev_buttons, command.buttons) && !self.exceeds_lead(f, tick) {
            self.rejected = self.rejected.saturating_sub(1);
            self.release_bypasses = self.release_bypasses.saturating_add(1);
            if !self.started || f > self.last {
                self.last = f;
            }
            self.started = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{FIRE, SECONDARY};

    fn default_pace() -> InputPace {
        InputPace::new(InputPaceConfig {
            rate: 1.0,
            max_step: 64,
            max_credit: 96,
            client_lead: DEFAULT_CLIENT_LEAD,
        })
    }

    #[test]
    fn bursts_within_client_lead_succeed_and_future_past_lead_is_rejected() {
        let mut pace = default_pace();
        let tick = 100;
        for offset in 0..=DEFAULT_CLIENT_LEAD {
            assert!(
                pace.admit(tick + offset, tick),
                "frame at lead +{offset} should be admitted"
            );
        }
        assert_eq!(pace.take_rejected(), 0);
        assert!(
            !pace.admit(tick + DEFAULT_CLIENT_LEAD + 1, tick),
            "frame past ClientLead must be rejected"
        );
        assert_eq!(pace.take_rejected(), 1);
    }

    #[test]
    fn sustained_flood_is_bounded_and_refills_with_slack() {
        let mut pace = InputPace::new(InputPaceConfig {
            rate: 1.0,
            max_step: 4,
            max_credit: 8,
            client_lead: 16,
        });
        let mut admitted = 0usize;
        let mut rejected = 0usize;
        for i in 0..30u32 {
            if pace.admit(10 + i, 10) {
                admitted += 1;
            } else {
                rejected += 1;
            }
        }
        assert_eq!(admitted, 8);
        assert_eq!(rejected, 22);
        assert_eq!(pace.take_rejected(), 22);

        // Advancing ticks refills credit at rate * (1 + PACE_SLACK).
        assert!(!pace.admit(18, 10));
        assert!(pace.admit(18, 12));
    }

    #[test]
    fn button_release_event_is_never_dropped_under_credit_exhaustion() {
        let mut pace = InputPace::new(InputPaceConfig {
            rate: 1.0,
            max_step: 4,
            max_credit: 4,
            client_lead: 16,
        });
        // Exhaust all credit with held-fire commands.
        let mut prev_buttons = 0u32;
        for i in 0..4u32 {
            let cmd = Command {
                frame: 50 + i,
                buttons: FIRE | SECONDARY,
                ..Command::default()
            };
            assert!(pace.admit_command(&cmd, 50, prev_buttons));
            prev_buttons = cmd.buttons;
        }
        // A continued held command at zero credit is rejected.
        let flood = Command {
            frame: 54,
            buttons: FIRE | SECONDARY,
            ..Command::default()
        };
        assert!(!pace.admit_command(&flood, 50, prev_buttons));
        assert_eq!(pace.take_rejected(), 1);
        assert_eq!(pace.take_release_bypasses(), 0);

        // Releasing FIRE must bypass credit exhaustion so the button does not stick.
        let release = Command {
            frame: 55,
            buttons: SECONDARY,
            ..Command::default()
        };
        assert!(pace.admit_command(&release, 50, prev_buttons));
        assert_eq!(pace.take_rejected(), 0);
        assert_eq!(pace.take_release_bypasses(), 1);
    }

    #[test]
    fn button_release_far_past_client_lead_is_still_rejected() {
        let mut pace = default_pace();
        assert!(pace.admit(100, 100));
        let future_release = Command {
            frame: 100 + DEFAULT_CLIENT_LEAD + 5,
            buttons: 0,
            ..Command::default()
        };
        assert!(!pace.admit_command(&future_release, 100, FIRE));
        assert_eq!(pace.take_release_bypasses(), 0);
        assert_eq!(pace.take_rejected(), 1);
    }

    #[test]
    fn stall_backlog_preserves_reserve_for_newer_commands() {
        let mut pace = InputPace::new(InputPaceConfig {
            rate: 1.0,
            max_step: 65,
            max_credit: 288,
            client_lead: 16,
        });
        assert!(pace.admit(1, 1));
        // After a long stall, clock is far ahead of an old queued frame.
        // Exhaust enough credit to drop below the reserve floor for old frames.
        for f in 2..200u32 {
            let _ = pace.admit(f, 200);
        }
        let credit_before = pace.credit();
        assert!(credit_before < 2.0 * 65.0);
        // Old frame far behind clock must be rejected to preserve reserve.
        assert!(!pace.admit(20, 200));
    }
}
