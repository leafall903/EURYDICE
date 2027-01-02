//! Team Deathmatch (`0x1D`) and Free-For-All Deathmatch (`0x1E`) mode runtime.

use std::collections::BTreeMap;

use crate::game_combat::{BotState, PlayerBodyState, RoomSimulation};
use crate::pvp_rules::{
    DEATHMATCH_SCORE_TO_WIN_FFA, DEATHMATCH_SCORE_TO_WIN_TDM, DEATHMATCH_SECONDS, MatchPhase,
    SETUP_SECONDS,
};
use crate::room_primitives::{ActorSample, DynamicBarrierRegistry};

/// Capture the body at the lethal transition, before the next room step can
/// reuse its wire. The score belongs to the controller across normal respawns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Participant {
    wire: u32,
    entity: bevy_ecs::entity::Entity,
    owner: u32,
    team: u8,
}

impl Participant {
    fn sample(room: &RoomSimulation, wire: u32, ffa: bool) -> Option<Self> {
        if !crate::script_expr::valid_entity(wire) {
            return None;
        }
        let entity = room.actor_entity_for_wire(wire)?;
        let (owner, team) = if let Some(player) = room.world.get::<PlayerBodyState>(entity) {
            if player.id.entity != wire || room.player_body_by_owner(player.owner)?.id != player.id
            {
                return None;
            }
            (player.owner, player.team)
        } else {
            let bot = &room.world.get::<BotState>(entity)?.bot;
            if bot.entity != wire {
                return None;
            }
            (wire, bot.spawn.team)
        };
        (team != super::SPECTATOR_TEAM && (ffa || team < 2)).then_some(Self {
            wire,
            entity,
            owner,
            team,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingDeath {
    victim: Participant,
    killer: Option<Participant>,
}

impl super::PvpObjectiveRuntime {
    pub(crate) fn stage_death(room: &mut RoomSimulation, source: u32, target: u32) {
        let Some(Self::Deathmatch(round)) = room.pvp_objective() else {
            return;
        };
        if round.phase != MatchPhase::Active {
            return;
        }
        let Some(victim) = Participant::sample(room, target, round.ffa) else {
            return;
        };
        // A source-free boundary death uses zero. An unresolvable attacker
        // must never turn into a suicide penalty for the victim.
        let killer = if source == 0 {
            None
        } else {
            let Some(actor) = Participant::sample(room, source, round.ffa) else {
                return;
            };
            Some(actor)
        };
        if let Some(Self::Deathmatch(round)) = room.pvp_objective_mut() {
            round.pending.push(PendingDeath { victim, killer });
        }
    }
}

#[derive(Clone, Debug)]
pub struct DeathmatchRound {
    pub ffa: bool,
    pub phase: MatchPhase,
    pub deadline: f64,
    pub match_seconds: f64,
    pub score_to_win: i32,
    pub suicide_penalty: bool,
    pub solo_skirmish: bool,
    pub team_scores: [i32; 2],
    /// Player controller wires (or a bot's own wire), never a transient player body.
    pub player_scores: BTreeMap<u32, i32>,
    pub player_order: Vec<u32>,
    pending: Vec<PendingDeath>,
    pub winner: Option<u8>,
    /// Winning controller wire (or bot wire) in Free-For-All mode.
    /// Provenance: OpenWatch `modeEnd.ffaWinner` (`internal/game/match/modeend.go`).
    pub ffa_winner: Option<u32>,
    pub barriers: DynamicBarrierRegistry,
}

impl DeathmatchRound {
    pub fn new_tdm(barriers: DynamicBarrierRegistry) -> Self {
        Self {
            ffa: false,
            phase: MatchPhase::Assemble,
            deadline: 0.0,
            match_seconds: DEATHMATCH_SECONDS,
            score_to_win: DEATHMATCH_SCORE_TO_WIN_TDM,
            suicide_penalty: true,
            solo_skirmish: false,
            team_scores: [0, 0],
            player_scores: BTreeMap::new(),
            player_order: Vec::new(),
            pending: Vec::new(),
            winner: None,
            ffa_winner: None,
            barriers,
        }
    }

    pub fn new_ffa(barriers: DynamicBarrierRegistry, solo_skirmish: bool) -> Self {
        Self {
            ffa: true,
            phase: MatchPhase::Assemble,
            deadline: 0.0,
            match_seconds: DEATHMATCH_SECONDS,
            score_to_win: DEATHMATCH_SCORE_TO_WIN_FFA,
            suicide_penalty: true,
            solo_skirmish,
            team_scores: [0, 0],
            player_scores: BTreeMap::new(),
            player_order: Vec::new(),
            pending: Vec::new(),
            winner: None,
            ffa_winner: None,
            barriers,
        }
    }

    pub fn start_setup(&mut self, now: f64) {
        let before = self.phase;
        self.pending.clear();
        self.phase = MatchPhase::Setup;
        self.deadline = now + SETUP_SECONDS.min(10.0);
        super::transition_spawn_doors(&mut self.barriers, (before, 0), (self.phase, 0), now);
    }

    pub fn start_active(&mut self, now: f64) {
        let before = self.phase;
        self.phase = MatchPhase::Active;
        self.deadline = now + self.match_seconds;
        super::transition_spawn_doors(&mut self.barriers, (before, 0), (self.phase, 0), now);
    }

    pub(super) fn settle_deaths(&mut self, room: &RoomSimulation) {
        for PendingDeath { victim, killer } in std::mem::take(&mut self.pending) {
            let current =
                |actor: Participant| Participant::sample(room, actor.wire, self.ffa) == Some(actor);
            if current(victim) && killer.is_none_or(current) {
                self.record_kill(
                    killer.map(|actor| actor.owner),
                    killer.map(|actor| actor.team),
                    victim.owner,
                    victim.team,
                );
            }
        }
    }

    pub fn record_kill(
        &mut self,
        killer_wire: Option<u32>,
        killer_team: Option<u8>,
        victim_wire: u32,
        victim_team: u8,
    ) {
        if self.phase != MatchPhase::Active {
            return;
        }
        let is_suicide = killer_wire.is_none_or(|k| k == victim_wire);
        if self.ffa {
            if is_suicide {
                if self.suicide_penalty {
                    let score = self.player_scores.entry(victim_wire).or_insert(0);
                    *score = (*score - 1).max(0);
                }
            } else if let Some(killer) = killer_wire {
                if !self.player_order.contains(&killer) {
                    self.player_order.push(killer);
                }
                let score = self.player_scores.entry(killer).or_insert(0);
                *score += 1;
                if *score >= self.score_to_win {
                    self.phase = MatchPhase::Complete;
                    self.ffa_winner = Some(killer);
                    self.winner = Some(0);
                }
            }
            return;
        }
        if is_suicide || killer_team == Some(victim_team) {
            if self.suicide_penalty && usize::from(victim_team) < 2 {
                self.team_scores[usize::from(victim_team)] =
                    (self.team_scores[usize::from(victim_team)] - 1).max(0);
            }
        } else if let Some(kt) = killer_team.filter(|&t| t < 2) {
            self.team_scores[usize::from(kt)] += 1;
            if self.team_scores[usize::from(kt)] >= self.score_to_win {
                self.phase = MatchPhase::Complete;
                self.winner = Some(kt);
            }
        }
    }

    /// Top-4 FFA placements sorted by descending score, then earliest arrival.
    pub fn ffa_top_placements(&self, limit: usize) -> Vec<(u32, i32)> {
        let mut entries: Vec<(u32, i32)> =
            self.player_scores.iter().map(|(&w, &s)| (w, s)).collect();
        entries.sort_by(|(wa, sa), (wb, sb)| {
            sb.cmp(sa).then_with(|| {
                let ia = self
                    .player_order
                    .iter()
                    .position(|w| w == wa)
                    .unwrap_or(usize::MAX);
                let ib = self
                    .player_order
                    .iter()
                    .position(|w| w == wb)
                    .unwrap_or(usize::MAX);
                ia.cmp(&ib)
            })
        });
        entries.truncate(limit);
        entries
    }

    pub fn advance(&mut self, now: f64, _actors: &[ActorSample]) {
        match self.phase {
            MatchPhase::Waiting | MatchPhase::Complete | MatchPhase::RoundEnd => {}
            MatchPhase::Assemble | MatchPhase::Setup => {
                if now >= self.deadline {
                    self.start_active(now);
                }
            }
            MatchPhase::Active | MatchPhase::Unlock => {
                if now >= self.deadline {
                    self.phase = MatchPhase::Complete;
                    if !self.ffa {
                        self.winner = match self.team_scores[0].cmp(&self.team_scores[1]) {
                            std::cmp::Ordering::Greater => Some(0),
                            std::cmp::Ordering::Less => Some(1),
                            std::cmp::Ordering::Equal => None,
                        };
                    } else if let Some((winner_wire, _)) =
                        self.ffa_top_placements(1).first().copied()
                    {
                        self.ffa_winner = Some(winner_wire);
                        self.winner = Some(0);
                    }
                }
            }
        }
    }
}
