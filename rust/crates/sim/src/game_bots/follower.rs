//! Ally, follow, and pocket/bodyguard tracking across respawns and hero swaps.
//!
//! Provenance: adapted from OpenWatch `internal/game/match/botpocket.go` and
//! `internal/game/match/botdrive.go` (follow/roam/leash rules; server-side
//! design keyed by owner entity + optional generation so retired or reused
//! entity IDs never leak follower state).

use super::hero_tactics::{AttackStyle, HEAL_BELOW};

/// Distance (m) from its owner where a following bot stops.
pub const FOLLOW_ARRIVE: f64 = 2.5;
/// Distance (m) from its charge within which a pocket bot stands or fights.
pub const CHARGE_LEASH: f64 = 8.0;
/// Share of a pocket charge's max health below which the bot prioritizes healing them.
pub const CHARGE_HEAL_BELOW: f64 = 0.99;
/// Distance (m) from the payload or live objective where a bot stops.
pub const DRIVE_ARRIVE: f64 = 3.0;
/// Maximum distance (m) at which a roaming support seeks a hurt teammate.
pub const FOLLOW_REACH: f64 = 40.0;
/// Distance (m) kept behind a visible hurt teammate when healing.
pub const FOLLOW_BEHIND: f64 = 4.0;

/// Operating mode of an ally/follower bot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum FollowerMode {
    /// Walks after its owner (living or downed, for revives).
    Follow,
    /// Bodyguard leashed to its owner within [`CHARGE_LEASH`], healing them below [`CHARGE_HEAL_BELOW`].
    Pocket,
    /// Autonomous ally prioritizing downed teammates, hurt allies (support), objective, or nearest foe.
    Roam,
}

/// Identity of the player/entity a follower tracks, guarded by optional generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct OwnerRef {
    pub entity: u32,
    pub generation: Option<u32>,
}

impl OwnerRef {
    pub fn matches(self, entity: u32, generation: Option<u32>) -> bool {
        if self.entity != entity {
            return false;
        }
        match (self.generation, generation) {
            (Some(expected), Some(actual)) => expected == actual,
            (None, _) | (_, None) => true,
        }
    }
}

/// Point-in-time snapshot of the tracked charge/owner entity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChargeSnapshot {
    pub entity: u32,
    pub generation: Option<u32>,
    pub position: [f64; 3],
    pub alive: bool,
    pub health_fraction: f64,
}

/// Point-in-time snapshot of a candidate ally (downed or hurt) for roam mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AllySnapshot {
    pub entity: u32,
    pub position: [f64; 3],
    pub alive: bool,
    pub downed: bool,
    pub health_fraction: f64,
    pub visible: bool,
}

/// Resolved movement/priority decision produced by [`FollowerTracker::evaluate_goal`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FollowerGoal {
    pub target: Option<[f64; 3]>,
    pub arrive_radius: f64,
    /// True when the bot must drop fights/shields and return to its charge or downed ally.
    pub priority_return: bool,
    /// True when the bot should heal its charge before unrelated targets.
    pub priority_heal_charge: bool,
    /// True when the goal represents the mode objective.
    pub posted_objective: bool,
    /// True when a pocket bot with a shield attack should lower its shield to keep pace.
    pub lower_shield: bool,
}

/// Tracks a bot's follow/pocket/roam relationship cleanly across respawns and hero swaps.
#[derive(Clone, Debug, PartialEq)]
pub struct FollowerTracker {
    mode: FollowerMode,
    owner: Option<OwnerRef>,
    leashed_back: bool,
    last_saw_foe: Option<[f64; 3]>,
    repath_due_tick: u32,
}

impl FollowerTracker {
    pub fn new(mode: FollowerMode, owner: Option<OwnerRef>) -> Self {
        Self {
            mode,
            owner,
            leashed_back: false,
            last_saw_foe: None,
            repath_due_tick: 0,
        }
    }

    pub fn mode(&self) -> FollowerMode {
        self.mode
    }

    pub fn owner(&self) -> Option<OwnerRef> {
        self.owner
    }

    pub fn is_leashed_back(&self) -> bool {
        self.leashed_back
    }

    pub fn last_saw_foe(&self) -> Option<[f64; 3]> {
        self.last_saw_foe
    }

    pub fn record_foe_seen(&mut self, position: [f64; 3]) {
        self.last_saw_foe = Some(position);
    }

    pub fn repath_due_tick(&self) -> u32 {
        self.repath_due_tick
    }

    pub fn set_repath_due_tick(&mut self, tick: u32) {
        self.repath_due_tick = tick;
    }

    /// Clear transient movement/combat state on bot respawn while preserving the owner binding.
    pub fn on_bot_respawn(&mut self) {
        self.leashed_back = false;
        self.last_saw_foe = None;
        self.repath_due_tick = 0;
    }

    /// Clear transient combat/leash state on bot hero swap without leaking old hero state.
    pub fn on_bot_hero_swap(&mut self) {
        self.leashed_back = false;
        self.last_saw_foe = None;
        self.repath_due_tick = 0;
    }

    /// Detach the tracked owner when that entity is retired so reused IDs never leak state.
    pub fn on_owner_retired(&mut self, entity: u32, generation: Option<u32>) -> bool {
        if self
            .owner
            .is_some_and(|owner| owner.matches(entity, generation))
        {
            self.owner = None;
            self.leashed_back = false;
            self.repath_due_tick = 0;
            true
        } else {
            false
        }
    }

    /// Returns the live charge only if the snapshot matches this tracker's owner identity.
    pub fn verified_charge<'a>(
        &self,
        candidate: Option<&'a ChargeSnapshot>,
    ) -> Option<&'a ChargeSnapshot> {
        let owner = self.owner?;
        let charge = candidate?;
        if owner.matches(charge.entity, charge.generation) && charge.alive {
            Some(charge)
        } else {
            None
        }
    }

    /// Evaluate the current follower goal and leash state for one tick.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_goal(
        &mut self,
        self_pos: [f64; 3],
        charge_candidate: Option<&ChargeSnapshot>,
        attack_style: AttackStyle,
        is_support: bool,
        allies: &[AllySnapshot],
        objective: Option<[f64; 3]>,
        nearest_foe: Option<[f64; 3]>,
    ) -> FollowerGoal {
        match self.mode {
            FollowerMode::Follow => {
                self.leashed_back = false;
                let Some(owner) = self.owner else {
                    return FollowerGoal::default();
                };
                let Some(charge) =
                    charge_candidate.filter(|c| owner.matches(c.entity, c.generation))
                else {
                    return FollowerGoal::default();
                };
                // Follow walks to its owner whether living or downed (for revives).
                FollowerGoal {
                    target: Some(charge.position),
                    arrive_radius: FOLLOW_ARRIVE,
                    priority_return: false,
                    priority_heal_charge: false,
                    posted_objective: false,
                    lower_shield: false,
                }
            }
            FollowerMode::Pocket => {
                let Some(charge) = self.verified_charge(charge_candidate) else {
                    self.leashed_back = false;
                    return FollowerGoal::default();
                };
                let dist = planar_dist(self_pos, charge.position);
                let leaving = dist > CHARGE_LEASH;
                self.leashed_back = leaving;
                let priority_heal_charge = charge.health_fraction < CHARGE_HEAL_BELOW;
                let lower_shield = leaving && attack_style == AttackStyle::MeleeShield;
                FollowerGoal {
                    target: Some(charge.position),
                    arrive_radius: FOLLOW_ARRIVE,
                    priority_return: leaving,
                    priority_heal_charge,
                    posted_objective: false,
                    lower_shield,
                }
            }
            FollowerMode::Roam => {
                self.leashed_back = false;
                let mut best_down: Option<(f64, [f64; 3])> = None;
                let mut best_hurt: Option<(f64, [f64; 3], bool)> = None;
                let mut worst_health = HEAL_BELOW;

                for ally in allies {
                    let dist = planar_dist(self_pos, ally.position);
                    if !ally.alive {
                        if ally.downed && best_down.is_none_or(|(best_d, _)| dist < best_d) {
                            best_down = Some((dist, ally.position));
                        }
                    } else if is_support
                        && dist <= FOLLOW_REACH
                        && ally.health_fraction < worst_health
                    {
                        worst_health = ally.health_fraction;
                        best_hurt = Some((dist, ally.position, ally.visible));
                    }
                }

                if let Some((_, pos)) = best_down {
                    return FollowerGoal {
                        target: Some(pos),
                        arrive_radius: FOLLOW_ARRIVE,
                        priority_return: true,
                        priority_heal_charge: false,
                        posted_objective: false,
                        lower_shield: false,
                    };
                }
                if let Some((_, pos, visible)) = best_hurt {
                    return FollowerGoal {
                        target: Some(pos),
                        arrive_radius: if visible {
                            FOLLOW_BEHIND
                        } else {
                            FOLLOW_ARRIVE
                        },
                        priority_return: true,
                        priority_heal_charge: false,
                        posted_objective: false,
                        lower_shield: false,
                    };
                }
                if let Some(obj) = objective {
                    return FollowerGoal {
                        target: Some(obj),
                        arrive_radius: DRIVE_ARRIVE,
                        priority_return: false,
                        priority_heal_charge: false,
                        posted_objective: true,
                        lower_shield: false,
                    };
                }
                if !is_support {
                    if let Some(foe) = nearest_foe {
                        return FollowerGoal {
                            target: Some(foe),
                            arrive_radius: FOLLOW_ARRIVE,
                            priority_return: false,
                            priority_heal_charge: false,
                            posted_objective: false,
                            lower_shield: false,
                        };
                    }
                }
                if let Some(charge) = self.verified_charge(charge_candidate) {
                    return FollowerGoal {
                        target: Some(charge.position),
                        arrive_radius: FOLLOW_ARRIVE,
                        priority_return: false,
                        priority_heal_charge: false,
                        posted_objective: false,
                        lower_shield: false,
                    };
                }
                FollowerGoal::default()
            }
        }
    }
}

fn planar_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - b[0]).hypot(a[2] - b[2])
}
