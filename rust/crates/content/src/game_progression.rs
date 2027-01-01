//! Pure career progression records shared between lobby account persistence and match simulation.

use std::collections::BTreeMap;

pub const XP_PER_LEVEL: u64 = 20_000;

/// Per-hero combat & time deltas accumulated during a match (split cleanly on hero switches).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeroCareerDelta {
    pub time_played_secs: f64,
    pub eliminations: u64,
    pub deaths: u64,
    pub hero_damage: f64,
    pub all_damage: f64,
    pub barrier_damage: f64,
    pub damage_taken: f64,
    pub healing: f64,
    pub self_healing: f64,
    pub damage_blocked: f64,
    pub objective_kills: u64,
    pub objective_time_secs: f64,
    pub final_blows: u64,
    pub solo_kills: u64,
    pub critical_hits: u64,
    pub critical_hit_kills: u64,
    pub defensive_assists: u64,
    pub offensive_assists: u64,
    pub environmental_kills: u64,
    pub melee_final_blows: u64,
    pub turrets_destroyed: u64,
    pub shots_fired: u64,
    pub shots_hit: u64,
    pub time_on_fire_secs: f64,
    pub kill_streak_best: u64,
    pub multikill_best: u64,
    pub multikills: u64,
    pub most_elims_in_life: u64,
    pub most_hero_damage_in_life: f64,
    /// Additional hero-specific retail `062` stat counters (e.g. resurrections, hooks, traps).
    pub custom_stats: BTreeMap<u64, f64>,
}

impl HeroCareerDelta {
    pub fn weapon_accuracy(&self) -> f64 {
        if self.shots_fired == 0 {
            0.0
        } else {
            (self.shots_hit as f64 / self.shots_fired as f64).clamp(0.0, 1.0)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.time_played_secs <= 0.0
            && self.eliminations == 0
            && self.deaths == 0
            && self.hero_damage <= 0.0
            && self.all_damage <= 0.0
            && self.healing <= 0.0
            && self.damage_blocked <= 0.0
            && self.damage_taken <= 0.0
            && self.shots_fired == 0
            && self.custom_stats.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MatchXpBreakdown {
    pub time_played_xp: u64,
    pub match_finish_xp: u64,
    pub win_bonus_xp: u64,
    pub medal_bonus_xp: u64,
    pub consecutive_match_xp: u64,
    pub total_xp: u64,
}

/// The room binds its immutable roster identity before handing a report to the recorder.
/// A retired routing ID can be reused, so it alone is not a match incarnation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CareerParticipant {
    pub match_id: [u64; 2],
    pub instance: u64,
    /// Synthetic and guest rosters may only have a match-local owner.
    pub account: Option<[u64; 2]>,
    pub owner: u32,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CareerEventKey {
    pub participant: CareerParticipant,
    pub interval: u64,
    pub completed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CareerMatchRecord {
    /// Unbound only for a local scoreboard snapshot, before room delivery.
    pub participant: Option<CareerParticipant>,
    /// Zero-based participation interval. A hero switch does not start a new one.
    pub interval: u64,
    pub mode_name: String,
    pub mode_guid: u64,
    /// `true` when the match completed normally (awards games played/won, medals, XP);
    /// `false` on mid-match or training-room departure (persists per-hero time & combat stats only).
    pub completed: bool,
    pub won: bool,
    pub card_awarded: bool,
    pub duration_secs: f64,
    pub eliminations: u64,
    pub deaths: u64,
    pub hero_damage: u64,
    pub all_damage: u64,
    pub barrier_damage: u64,
    pub damage_taken: u64,
    pub healing: u64,
    pub self_healing: u64,
    pub damage_blocked: u64,
    pub objective_kills: u64,
    pub objective_time_secs: u64,
    pub final_blows: u64,
    pub solo_kills: u64,
    pub critical_hits: u64,
    pub critical_hit_kills: u64,
    pub defensive_assists: u64,
    pub offensive_assists: u64,
    pub environmental_kills: u64,
    pub melee_final_blows: u64,
    pub turrets_destroyed: u64,
    pub shots_fired: u64,
    pub shots_hit: u64,
    pub time_on_fire_secs: f64,
    pub kill_streak_best: u64,
    pub multikill_best: u64,
    pub multikills: u64,
    pub most_elims_in_life: u64,
    pub most_hero_damage_in_life: u64,
    pub gold_medals: u32,
    pub silver_medals: u32,
    pub bronze_medals: u32,
    pub per_hero: BTreeMap<u64, HeroCareerDelta>,
    pub xp: MatchXpBreakdown,
}

impl CareerMatchRecord {
    pub fn event_key(&self) -> Option<CareerEventKey> {
        Some(CareerEventKey {
            participant: self.participant?,
            interval: self.interval,
            completed: self.completed,
        })
    }

    /// Subtract only cumulative counters. The lifetime consumer takes a maximum
    /// for bests, and match awards belong solely to the final report.
    pub fn subtract_prior_participation(&mut self, prior: &Self) {
        macro_rules! subtract_counts {
            ($now:ident, $before:ident, $($field:ident),+ $(,)?) => {
                $($now.$field = $now.$field.saturating_sub($before.$field);)+
            };
        }
        macro_rules! subtract_common {
            ($now:ident, $before:ident) => {
                subtract_counts!(
                    $now,
                    $before,
                    eliminations,
                    deaths,
                    objective_kills,
                    final_blows,
                    solo_kills,
                    critical_hits,
                    critical_hit_kills,
                    defensive_assists,
                    offensive_assists,
                    environmental_kills,
                    melee_final_blows,
                    turrets_destroyed,
                    shots_fired,
                    shots_hit,
                    multikills,
                );
                $now.time_on_fire_secs =
                    ($now.time_on_fire_secs - $before.time_on_fire_secs).max(0.0);
            };
        }
        subtract_common!(self, prior);
        subtract_counts!(
            self,
            prior,
            hero_damage,
            all_damage,
            barrier_damage,
            damage_taken,
            healing,
            self_healing,
            damage_blocked,
            objective_time_secs,
        );
        self.per_hero.retain(|guid, current| {
            let Some(previous) = prior.per_hero.get(guid) else {
                return true;
            };
            subtract_common!(current, previous);
            current.time_played_secs =
                (current.time_played_secs - previous.time_played_secs).max(0.0);
            current.hero_damage = (current.hero_damage - previous.hero_damage).max(0.0);
            current.all_damage = (current.all_damage - previous.all_damage).max(0.0);
            current.barrier_damage = (current.barrier_damage - previous.barrier_damage).max(0.0);
            current.damage_taken = (current.damage_taken - previous.damage_taken).max(0.0);
            current.healing = (current.healing - previous.healing).max(0.0);
            current.self_healing = (current.self_healing - previous.self_healing).max(0.0);
            current.damage_blocked = (current.damage_blocked - previous.damage_blocked).max(0.0);
            current.objective_time_secs =
                (current.objective_time_secs - previous.objective_time_secs).max(0.0);
            current.custom_stats.retain(|stat, value| {
                if let Some(old) = previous.custom_stats.get(stat) {
                    *value = (*value - old).max(0.0);
                }
                *value > 0.0
            });
            !current.is_empty()
        });
    }
}
