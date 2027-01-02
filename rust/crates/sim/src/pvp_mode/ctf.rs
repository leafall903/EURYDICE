//! Capture the Flag (`0x21`) mode runtime: flag pickup, carry, movement-ability drop, return, capture.

use crate::pvp_rules::{
    CTF_CAPTURES_TO_WIN, CTF_MATCH_SECONDS, CTF_PICKUP_DELAY_SECONDS, CTF_RETURN_SECONDS,
    MatchPhase, SETUP_SECONDS,
};
use crate::room_primitives::{ActorSample, DynamicBarrierRegistry};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FlagState {
    AtBase,
    Carried { carrier: u32 },
    Dropped { pos: [f64; 3], return_at: f64 },
}

#[derive(Clone, Debug)]
pub struct CtfRound {
    pub phase: MatchPhase,
    pub deadline: f64,
    pub match_seconds: f64,
    pub captures_to_win: u8,
    pub scores: [u8; 2],
    pub base_positions: [[f64; 3]; 2],
    pub flags: [FlagState; 2],
    // The public flag state carries a wire. Room possession also pins the
    // actual ECS generation that picked it up, including a dropped pickup.
    carrier_bodies: [Option<bevy_ecs::entity::Entity>; 2],
    pub pickup_radius: f64,
    pub pickup_ready_at: [f64; 2],
    pub winner: Option<u8>,
    pub barriers: DynamicBarrierRegistry,
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - b[0]).hypot(a[2] - b[2]).hypot(a[1] - b[1])
}

impl CtfRound {
    pub fn new(base_positions: [[f64; 3]; 2], barriers: DynamicBarrierRegistry) -> Self {
        Self {
            phase: MatchPhase::Assemble,
            deadline: 0.0,
            match_seconds: CTF_MATCH_SECONDS,
            captures_to_win: CTF_CAPTURES_TO_WIN,
            scores: [0, 0],
            base_positions,
            flags: [FlagState::AtBase, FlagState::AtBase],
            carrier_bodies: [None; 2],
            pickup_radius: 2.5,
            pickup_ready_at: [0.0, 0.0],
            winner: None,
            barriers,
        }
    }

    pub fn start_setup(&mut self, now: f64) {
        let before = self.phase;
        self.phase = MatchPhase::Setup;
        self.deadline = now + SETUP_SECONDS.min(15.0);
        self.flags = [FlagState::AtBase, FlagState::AtBase];
        self.carrier_bodies = [None; 2];
        self.pickup_ready_at = [0.0; 2];
        super::transition_spawn_doors(&mut self.barriers, (before, 0), (self.phase, 0), now);
    }

    pub fn start_active(&mut self, now: f64) {
        let before = self.phase;
        self.phase = MatchPhase::Active;
        self.deadline = now + self.match_seconds;
        super::transition_spawn_doors(&mut self.barriers, (before, 0), (self.phase, 0), now);
    }

    /// Movement abilities (blink, dash, etc.) drop a carried flag on the spot.
    pub fn drop_flag_for_carrier(&mut self, carrier: u32, pos: [f64; 3], now: f64) -> bool {
        for (idx, flag) in self.flags.iter_mut().enumerate() {
            if *flag == (FlagState::Carried { carrier }) {
                *flag = FlagState::Dropped {
                    pos,
                    return_at: now + CTF_RETURN_SECONDS,
                };
                self.pickup_ready_at[idx] = now + CTF_PICKUP_DELAY_SECONDS;
                self.carrier_bodies[idx] = None;
                return true;
            }
        }
        false
    }

    pub fn advance(&mut self, now: f64, actors: &[ActorSample]) {
        self.advance_with_carriers(now, actors, |_| None);
    }

    pub(super) fn advance_with_carriers(
        &mut self,
        now: f64,
        actors: &[ActorSample],
        body: impl Fn(u32) -> Option<bevy_ecs::entity::Entity>,
    ) {
        match self.phase {
            MatchPhase::Waiting | MatchPhase::Complete | MatchPhase::RoundEnd => return,
            MatchPhase::Assemble | MatchPhase::Setup => {
                if now >= self.deadline {
                    self.start_active(now);
                }
                return;
            }
            MatchPhase::Active | MatchPhase::Unlock => {}
        }

        // Pass 1: return dropped flags before checking captures so both teams
        // score symmetrically on the exact tick their own flag returns home.
        for flag_team in 0..2 {
            let enemy_team = 1 - flag_team;
            if let FlagState::Dropped { pos, return_at } = self.flags[flag_team] {
                if now >= return_at
                    || actors.iter().any(|a| {
                        a.alive
                            && a.team == flag_team as u8
                            && dist3(a.position, pos) <= self.pickup_radius
                    })
                {
                    self.flags[flag_team] = FlagState::AtBase;
                } else if now >= self.pickup_ready_at[flag_team] {
                    if let Some(carrier) = actors.iter().find(|a| {
                        a.alive
                            && a.team == enemy_team as u8
                            && dist3(a.position, pos) <= self.pickup_radius
                    }) {
                        self.flags[flag_team] = FlagState::Carried {
                            carrier: carrier.entity,
                        };
                        self.carrier_bodies[flag_team] = body(carrier.entity);
                    }
                }
            }
        }

        // Pass 2: base pickups, carrier drops/disconnects, and captures.
        for flag_team in 0..2 {
            let enemy_team = 1 - flag_team;
            match self.flags[flag_team] {
                FlagState::AtBase => {
                    if now < self.pickup_ready_at[flag_team] {
                        continue;
                    }
                    let base = self.base_positions[flag_team];
                    if let Some(carrier) = actors.iter().find(|a| {
                        a.alive
                            && a.team == enemy_team as u8
                            && dist3(a.position, base) <= self.pickup_radius
                    }) {
                        self.flags[flag_team] = FlagState::Carried {
                            carrier: carrier.entity,
                        };
                        self.carrier_bodies[flag_team] = body(carrier.entity);
                    }
                }
                FlagState::Dropped { .. } => {}
                FlagState::Carried { carrier } => {
                    let Some(actor) = actors.iter().find(|a| {
                        a.entity == carrier
                            && a.team == enemy_team as u8
                            && body(carrier) == self.carrier_bodies[flag_team]
                    }) else {
                        self.flags[flag_team] = FlagState::AtBase;
                        self.carrier_bodies[flag_team] = None;
                        continue;
                    };
                    if !actor.alive {
                        self.drop_flag_for_carrier(carrier, actor.position, now);
                        continue;
                    }
                    let own_base = self.base_positions[enemy_team];
                    if self.flags[enemy_team] == FlagState::AtBase
                        && dist3(actor.position, own_base) <= self.pickup_radius
                    {
                        self.scores[enemy_team] = self.scores[enemy_team].saturating_add(1);
                        self.flags[flag_team] = FlagState::AtBase;
                        self.carrier_bodies[flag_team] = None;
                        if self.scores[enemy_team] >= self.captures_to_win
                            || self.phase == MatchPhase::Unlock
                        {
                            self.phase = MatchPhase::Complete;
                            self.winner = Some(enemy_team as u8);
                            return;
                        }
                    }
                }
            }
        }

        if self.phase == MatchPhase::Active && now >= self.deadline {
            match self.scores[0].cmp(&self.scores[1]) {
                std::cmp::Ordering::Greater => {
                    self.phase = MatchPhase::Complete;
                    self.winner = Some(0);
                }
                std::cmp::Ordering::Less => {
                    self.phase = MatchPhase::Complete;
                    self.winner = Some(1);
                }
                std::cmp::Ordering::Equal => {
                    self.phase = MatchPhase::Unlock;
                    self.deadline = now + 120.0;
                }
            }
        } else if self.phase == MatchPhase::Unlock && now >= self.deadline {
            self.phase = MatchPhase::Complete;
            self.winner = None;
        }
    }
}
