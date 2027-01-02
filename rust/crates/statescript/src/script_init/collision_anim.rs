//! Collision-animation stack tracking and `Invisible`/`Hidden` visibility gating.
//!
//! Adapted from OpenWatch Team (2026), `internal/game/mapobjs/runner.go`
//! (`SwitchedOff`, `collisionStack`, `noteCollision`, `CollisionClip`,
//! `LicenseRef-OpenWatch-Snapshot-1.0`). Retains EURYDICE's keyed state
//! identity (`instance`, `raw`) so destroyed instances and exited top layers
//! never leave stale solid bodies or stale collision clips behind.

use std::collections::BTreeSet;

/// A single active collision-animation push owned by a StateScript state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CollisionPush {
    pub instance: u16,
    pub state: u16,
    pub begun: u64,
    pub start_ms: u64,
    pub alias: u64,
}

/// Active collision-animation clip reported to physics and ray queries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CollisionClip {
    pub alias: u64,
    pub elapsed_s: f64,
}

/// Per-component collision-animation push stack and visibility gate state.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CollisionAnimationState {
    pushes: Vec<CollisionPush>,
    active_alias: u64,
    active_start_ms: u64,
    hidden_by_action: bool,
    invisible_hiding_states: BTreeSet<(u16, u16)>,
}

impl CollisionAnimationState {
    /// Update the persistent hidden flag set by `STUStatescriptActionSetGameHideState`.
    pub fn set_hidden_by_action(&mut self, hidden: bool) {
        self.hidden_by_action = hidden;
    }

    /// Track an active server-side `STUStatescriptStateInvisible` state whose
    /// `m_hideModel` flag makes the entity non-solid while active.
    pub fn set_invisible_hiding_state(&mut self, instance: u16, state: u16, active: bool) {
        if active {
            self.invisible_hiding_states.insert((instance, state));
        } else {
            self.invisible_hiding_states.remove(&(instance, state));
        }
    }

    /// Push a collision-animation alias onto the stack, restarting playback
    /// only when the alias differs from the one currently playing.
    pub fn push(&mut self, entry: CollisionPush) {
        if entry.alias == 0 {
            return;
        }
        self.pushes.retain(|existing| {
            existing.instance != entry.instance || existing.state != entry.state
        });
        self.pushes.push(entry);
        if entry.alias != self.active_alias {
            self.active_alias = entry.alias;
            self.active_start_ms = entry.start_ms;
        }
    }

    /// Synchronize the stack to the currently active pushes in begin order.
    ///
    /// Ended pushes leave first: if the top entry changes to another alias,
    /// the clip restarts at `now_ms`; if the stack empties, playback stops.
    /// New pushes then append in begin order, restarting only on alias change.
    pub fn sync_pushes(&mut self, active_in_begin_order: &[CollisionPush], now_ms: u64) {
        let mut last_kept_begun = 0_u64;
        self.pushes.retain(|existing| {
            let keep = active_in_begin_order.iter().any(|candidate| {
                candidate.instance == existing.instance
                    && candidate.state == existing.state
                    && candidate.begun == existing.begun
            });
            if keep {
                last_kept_begun = existing.begun;
            }
            keep
        });
        let top = self.top_alias();
        if top != self.active_alias {
            self.active_alias = top;
            self.active_start_ms = if top == 0 { 0 } else { now_ms };
        }
        for candidate in active_in_begin_order {
            if candidate.alias == 0 || candidate.begun <= last_kept_begun {
                continue;
            }
            self.pushes.push(*candidate);
            last_kept_begun = candidate.begun;
            if candidate.alias != self.active_alias {
                self.active_alias = candidate.alias;
                self.active_start_ms = candidate.start_ms;
            }
        }
    }

    /// Remove a state's collision-animation push and invisible-hiding vote on exit.
    ///
    /// Removing the top entry switches playback back to the previous layer
    /// (restarting at `now_ms` if the alias changes) or stops playback when
    /// the stack empties.
    pub fn pop_state(&mut self, instance: u16, state: u16, now_ms: u64) {
        self.invisible_hiding_states.remove(&(instance, state));
        let before_len = self.pushes.len();
        self.pushes
            .retain(|entry| entry.instance != instance || entry.state != state);
        if self.pushes.len() != before_len {
            self.reconcile_top(now_ms);
        }
    }

    /// Remove every push and invisible-hiding vote owned by a destroyed instance.
    pub fn clear_instance(&mut self, instance: u16, now_ms: u64) {
        self.invisible_hiding_states
            .retain(|(owner, _)| *owner != instance);
        let before_len = self.pushes.len();
        self.pushes.retain(|entry| entry.instance != instance);
        if self.pushes.len() != before_len {
            self.reconcile_top(now_ms);
        }
    }

    /// Whether `Hidden` or an active server `Invisible` state switches off solidity.
    pub fn is_switched_off(&self) -> bool {
        self.hidden_by_action || !self.invisible_hiding_states.is_empty()
    }

    /// Active collision clip gated by `is_switched_off()`.
    ///
    /// Returns `None` while the entity is switched off or no alias is pushed,
    /// preventing stale solid bodies or rays during overlapping animations.
    pub fn active_clip(&self, now_ms: u64) -> Option<CollisionClip> {
        if self.is_switched_off() || self.active_alias == 0 {
            return None;
        }
        Some(CollisionClip {
            alias: self.active_alias,
            elapsed_s: now_ms.saturating_sub(self.active_start_ms) as f64 / 1000.0,
        })
    }

    fn top_alias(&self) -> u64 {
        self.pushes.last().map_or(0, |entry| entry.alias)
    }

    fn reconcile_top(&mut self, now_ms: u64) {
        let top = self.top_alias();
        if top != self.active_alias {
            self.active_alias = top;
            self.active_start_ms = if top == 0 { 0 } else { now_ms };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(instance: u16, state: u16, begun: u64, start_ms: u64, alias: u64) -> CollisionPush {
        CollisionPush {
            instance,
            state,
            begun,
            start_ms,
            alias,
        }
    }

    #[test]
    fn stack_pops_top_to_fallback_and_stops_when_empty() {
        let mut anim = CollisionAnimationState::default();
        let a = push(1, 0, 1, 100, 0xA);
        let b = push(1, 1, 2, 200, 0xB);
        anim.sync_pushes(&[a], 100);
        assert_eq!(
            anim.active_clip(116),
            Some(CollisionClip {
                alias: 0xA,
                elapsed_s: 0.016
            })
        );
        anim.sync_pushes(&[a, b], 200);
        assert_eq!(
            anim.active_clip(250),
            Some(CollisionClip {
                alias: 0xB,
                elapsed_s: 0.05
            })
        );
        anim.pop_state(1, 1, 300);
        assert_eq!(
            anim.active_clip(300),
            Some(CollisionClip {
                alias: 0xA,
                elapsed_s: 0.0
            })
        );
        anim.pop_state(1, 0, 400);
        assert_eq!(anim.active_clip(400), None);
    }

    #[test]
    fn same_alias_push_and_lower_pop_preserve_start_time() {
        let mut anim = CollisionAnimationState::default();
        let a1 = push(1, 0, 1, 100, 0xA);
        let a2 = push(1, 1, 2, 200, 0xA);
        anim.sync_pushes(&[a1], 100);
        anim.sync_pushes(&[a1, a2], 200);
        assert_eq!(
            anim.active_clip(250),
            Some(CollisionClip {
                alias: 0xA,
                elapsed_s: 0.15
            })
        );
        anim.pop_state(1, 0, 300);
        assert_eq!(
            anim.active_clip(300),
            Some(CollisionClip {
                alias: 0xA,
                elapsed_s: 0.2
            })
        );
    }

    #[test]
    fn invisible_and_hidden_gate_clip_and_clear_stale_top_exit() {
        let mut anim = CollisionAnimationState::default();
        anim.push(push(1, 0, 1, 100, 0xA));
        anim.push(push(1, 1, 2, 200, 0xB));
        assert!(!anim.is_switched_off());
        assert_eq!(anim.active_clip(200).map(|c| c.alias), Some(0xB));

        // Overlapping hidden action and invisible state must both clear.
        anim.set_hidden_by_action(true);
        anim.set_invisible_hiding_state(1, 9, true);
        assert!(anim.is_switched_off());
        assert_eq!(anim.active_clip(250), None);

        // Top layer exits while hidden; revealing must not resurrect stale 0xB.
        anim.pop_state(1, 1, 260);
        anim.set_hidden_by_action(false);
        assert!(anim.is_switched_off());
        assert_eq!(anim.active_clip(270), None);

        anim.set_invisible_hiding_state(1, 9, false);
        assert!(!anim.is_switched_off());
        assert_eq!(
            anim.active_clip(270),
            Some(CollisionClip {
                alias: 0xA,
                elapsed_s: 0.01
            })
        );
    }

    #[test]
    fn clear_instance_drops_pushes_and_invisible_votes() {
        let mut anim = CollisionAnimationState::default();
        anim.push(push(1, 0, 1, 100, 0xA));
        anim.push(push(2, 0, 2, 200, 0xB));
        anim.set_invisible_hiding_state(2, 5, true);
        assert!(anim.is_switched_off());
        assert_eq!(anim.active_clip(250), None);

        anim.clear_instance(2, 300);
        assert!(!anim.is_switched_off());
        assert_eq!(
            anim.active_clip(300),
            Some(CollisionClip {
                alias: 0xA,
                elapsed_s: 0.0
            })
        );
    }
}
