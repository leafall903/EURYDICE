//! Server-only hero AI controller, team sense, difficulty tuning, and tactic runner.
//!
//! Provenance: adapted from OpenWatch `internal/game/match/{herobrain,botdecide,
//! botskill,fill,customai}.go`. The server-only AI definition (`m_aiController`) is
//! supplied dynamically from asset/body definitions (zero hardcoded hero/AI GUIDs
//! or raw STU hashes in Rust). Execution reuses EURYDICE's `bevy_ecs` transactional
//! snapshot/rollback contract from `StockBotScript`: any fault latches `faulted`,
//! restores the pre-step ECS components, and zeroes emitted intent.

use std::{
    collections::{BTreeMap, HashMap},
    f64::consts::PI,
};

use bevy_ecs::{component::Component, entity::Entity, world::World as EcsWorld};

use crate::game_clock::TICK_PERIOD;

use super::hero_tactics::{AimTarget, BotClass, ComboStep, HeroTacticsProfile, TacticContext};

pub const SENSE_EVERY_TICKS: u32 = 15;
pub const DECIDE_EVERY_TICKS: u32 = 8;
pub const FIGHT_NEAR: f64 = 25.0;
pub const DIVE_NEAR: f64 = 8.0;
pub const ULT_SPACING_SECS: f64 = 6.0;
pub const ULT_LOSING_ADVANTAGE: f64 = -2.0;
pub const REGROUP_BEHIND: i32 = 2;
pub const FOCUS_BONUS: f64 = 0.15;
pub const DIVER_BONUS: f64 = 0.25;
pub const FLANKER_BONUS: f64 = 0.25;
pub const PLAN_STICK: f64 = 0.15;
pub const COVER_BELOW: f64 = 0.45;
pub const COVER_BACK: f64 = 0.70;
pub const TACTIC_TAP_TICKS: u32 = 3;
pub const AIM_WAIT_TICKS: u32 = 45;
pub const PICTURE_TICKS: usize = 32;
pub const SPEED_TICKS: usize = 6;
pub const FASTEST_TARGET_SPEED: f64 = 30.0;
pub const TARGET_WIDTH: f64 = 0.5;
pub const MAX_PITCH_RAD: f64 = 1.55;
pub const WANDER_SECONDS: f64 = 0.35;

/// Play vs AI / Custom AI difficulty tier (`1..=3`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum AiDifficulty {
    Easy = 1,
    Medium = 2,
    Hard = 3,
}

impl AiDifficulty {
    /// Strict constructor accepting only `1..=3`.
    pub fn from_level(level: u8) -> Option<Self> {
        match level {
            1 => Some(Self::Easy),
            2 => Some(Self::Medium),
            3 => Some(Self::Hard),
            _ => None,
        }
    }

    /// Clamping constructor defaulting `0` to `Medium` (OpenWatch `botSkills[1]`).
    pub fn from_level_or_default(level: u8) -> Self {
        match level {
            1 => Self::Easy,
            3 => Self::Hard,
            _ => Self::Medium,
        }
    }

    pub fn level(self) -> u8 {
        self as u8
    }

    pub fn skill(self) -> &'static BotSkill {
        &BOT_SKILLS[(self.level() - 1) as usize]
    }
}

impl Default for AiDifficulty {
    fn default() -> Self {
        Self::Medium
    }
}

/// Skill tuning parameters for one difficulty tier (matching OpenWatch `botSkills`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotSkill {
    pub reaction: f64,
    pub perception: f64,
    pub turn_rate: f64,
    pub track: f64,
    pub wander: f64,
    pub fire_cone: f64,
    pub anticipate: f64,
    pub lead: f64,
    pub grace: f64,
    pub hold: f64,
    pub margin: f64,
    pub retreat: f64,
    pub recovered: f64,
    pub strafe: f64,
    pub angles: f64,
}

const fn deg(d: f64) -> f64 {
    d * PI / 180.0
}

pub const BOT_SKILLS: [BotSkill; 3] = [
    BotSkill {
        reaction: 0.45,
        perception: 0.20,
        turn_rate: deg(200.0),
        track: 10.0,
        wander: deg(3.0),
        fire_cone: deg(6.0),
        anticipate: 0.2,
        lead: 0.5,
        grace: 0.25,
        hold: 1.5,
        margin: 0.30,
        retreat: 0.0,
        recovered: 0.0,
        strafe: 0.0,
        angles: 0.0,
    },
    BotSkill {
        reaction: 0.28,
        perception: 0.12,
        turn_rate: deg(360.0),
        track: 14.0,
        wander: deg(1.5),
        fire_cone: deg(3.5),
        anticipate: 0.6,
        lead: 0.85,
        grace: 0.6,
        hold: 1.0,
        margin: 0.20,
        retreat: 0.35,
        recovered: 0.65,
        strafe: 1.4,
        angles: 1.0,
    },
    BotSkill {
        reaction: 0.16,
        perception: 0.08,
        turn_rate: deg(600.0),
        track: 24.0,
        wander: deg(1.0),
        fire_cone: deg(2.0),
        anticipate: 0.75,
        lead: 1.0,
        grace: 1.0,
        hold: 0.6,
        margin: 0.12,
        retreat: 0.40,
        recovered: 0.75,
        strafe: 0.9,
        angles: 1.0,
    },
];

/// High-level behavioral plan chosen by `choose_plan`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum BotPlan {
    #[default]
    Objective,
    Fight,
    Retreat,
    Regroup,
    Cover,
    Revive,
}

/// Observation input for [`choose_plan`].
#[derive(Clone, Copy, Debug)]
pub struct PlanContext {
    pub difficulty: AiDifficulty,
    pub was: BotPlan,
    pub health: f64,
    pub has_pack: bool,
    pub has_target: bool,
    pub may_regroup: bool,
    pub may_cover: bool,
    pub has_revive_goal: bool,
    pub team_alive: usize,
    pub team_foes: usize,
}

/// Choose the highest-scoring plan with `PLAN_STICK` hysteresis matching OpenWatch `planRules`.
pub fn choose_plan(ctx: &PlanContext) -> BotPlan {
    let skill = ctx.difficulty.skill();
    let candidates = [
        (BotPlan::Retreat, {
            let limit = if ctx.was == BotPlan::Retreat {
                skill.recovered
            } else {
                skill.retreat
            };
            if skill.retreat > 0.0 && ctx.has_pack && ctx.health < limit {
                1.0
            } else {
                0.0
            }
        }),
        (
            BotPlan::Revive,
            if ctx.has_revive_goal { 0.96 } else { 0.0 },
        ),
        (BotPlan::Cover, {
            let limit = if ctx.was == BotPlan::Cover {
                COVER_BACK
            } else {
                COVER_BELOW
            };
            if ctx.may_cover && ctx.health < limit && ctx.has_target {
                0.8
            } else {
                0.0
            }
        }),
        (BotPlan::Fight, if ctx.has_target { 0.7 } else { 0.0 }),
        (
            BotPlan::Regroup,
            if ctx.may_regroup
                && skill.strafe > 0.0
                && (ctx.team_foes as i32 - ctx.team_alive as i32) >= REGROUP_BEHIND
            {
                0.4
            } else {
                0.0
            },
        ),
        (BotPlan::Objective, 0.1),
    ];

    let mut best = BotPlan::Objective;
    let mut best_score = f64::NEG_INFINITY;
    for (plan, raw_score) in candidates {
        if raw_score <= 0.0 {
            continue;
        }
        let score = if plan == ctx.was {
            raw_score + PLAN_STICK
        } else {
            raw_score
        };
        if score > best_score {
            best = plan;
            best_score = score;
        }
    }
    best
}

/// Observation of one living combatant used to compute [`TeamSense`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TeamActorSample {
    pub entity: u32,
    pub team: u8,
    pub position: [f64; 3],
    pub health_fraction: f64,
    pub class: BotClass,
    pub engaged_target: Option<u32>,
}

/// Shared per-team tactical awareness recomputed every [`SENSE_EVERY_TICKS`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TeamSense {
    pub next_tick: u32,
    pub alive: usize,
    pub foes: usize,
    pub fight: bool,
    pub fight_at: [f64; 3],
    pub strength: f64,
    pub foe_power: f64,
    pub advantage: f64,
    pub focus_target: Option<u32>,
    pub divers: Vec<u32>,
    pub ult_spent: bool,
    pub ult_at: u32,
}

impl TeamSense {
    /// Refresh team awareness if due (or immediately if `force` is true).
    pub fn refresh(
        &mut self,
        team: u8,
        tick: u32,
        free_for_all: bool,
        actors: &[TeamActorSample],
        force: bool,
    ) {
        if free_for_all || (!force && tick < self.next_tick) {
            return;
        }
        self.next_tick = tick.saturating_add(SENSE_EVERY_TICKS);
        self.alive = 0;
        self.foes = 0;
        self.fight = false;
        self.fight_at = [0.0; 3];
        self.strength = 0.0;
        self.foe_power = 0.0;
        self.advantage = 0.0;
        self.focus_target = None;
        self.divers.clear();

        let mut engaged = 0usize;
        let mut sum = [0.0; 3];
        let mut target_counts: BTreeMap<u32, usize> = BTreeMap::new();

        for actor in actors {
            if actor.team != team {
                continue;
            }
            self.alive += 1;
            if let Some(target) = actor.engaged_target {
                engaged += 1;
                sum[0] += actor.position[0];
                sum[1] += actor.position[1];
                sum[2] += actor.position[2];
                *target_counts.entry(target).or_insert(0) += 1;
            }
        }

        if engaged > 0 {
            let denom = engaged as f64;
            self.fight_at = [sum[0] / denom, sum[1] / denom, sum[2] / denom];
            self.fight = true;
        }
        self.focus_target = target_counts
            .into_iter()
            .max_by_key(|&(_, count)| count)
            .map(|(target, _)| target);

        for actor in actors {
            let near = self.fight && planar_dist(actor.position, self.fight_at) <= FIGHT_NEAR;
            if actor.team == team {
                if near {
                    self.strength += actor.health_fraction;
                }
                continue;
            }
            self.foes += 1;
            if near {
                self.foe_power += actor.health_fraction;
            }
            let diving_backline = actors.iter().any(|ally| {
                ally.team == team
                    && ally.class == BotClass::Back
                    && planar_dist(ally.position, actor.position) <= DIVE_NEAR
            });
            if diving_backline {
                self.divers.push(actor.entity);
            }
        }
        self.advantage = self.strength - self.foe_power;
    }

    /// Team ultimate economy check matching OpenWatch `botCtx.ultAllowed`.
    pub fn ult_allowed(
        &self,
        ult_ready: bool,
        has_target: bool,
        difficulty: AiDifficulty,
        free_for_all: bool,
        tick: u32,
    ) -> bool {
        if !ult_ready {
            return false;
        }
        if difficulty.skill().strafe == 0.0 || free_for_all {
            return has_target;
        }
        if !self.fight || self.advantage < ULT_LOSING_ADVANTAGE {
            return false;
        }
        !self.ult_spent
            || f64::from(tick.saturating_sub(self.ult_at)) * TICK_PERIOD.as_secs_f64()
                >= ULT_SPACING_SECS
    }

    /// Target-scoring bonus for focus fire, peeling divers, and flanker backline targets.
    pub fn target_bonus(&self, self_class: BotClass, foe_entity: u32, foe_class: BotClass) -> f64 {
        let mut bonus = 0.0;
        if self.focus_target == Some(foe_entity) {
            bonus += FOCUS_BONUS;
        }
        if self_class != BotClass::Flank && self.divers.contains(&foe_entity) {
            bonus += DIVER_BONUS;
        }
        if self_class == BotClass::Flank && foe_class == BotClass::Back {
            bonus += FLANKER_BONUS;
        }
        bonus
    }
}

/// Deterministic aim history and lagged-prediction state (matching OpenWatch `botMind` picture).
#[derive(Clone, Debug)]
pub struct BotAimState {
    picture: [[f64; 3]; PICTURE_TICKS],
    picture_at: [u32; PICTURE_TICKS],
    picture_len: usize,
    took_tick: u32,
    seen_tick: u32,
    visible: bool,
    rng_state: u64,
    drift: [f64; 2],
}

impl BotAimState {
    pub fn new(seed: u32) -> Self {
        Self {
            picture: [[0.0; 3]; PICTURE_TICKS],
            picture_at: [0; PICTURE_TICKS],
            picture_len: 0,
            took_tick: 0,
            seen_tick: 0,
            visible: false,
            rng_state: u64::from(seed) ^ 0x9e37_79b9_7f4a_7c15,
            drift: [0.0; 2],
        }
    }

    pub fn reset_target(&mut self, tick: u32) {
        self.picture_len = 0;
        self.took_tick = tick;
        self.seen_tick = tick;
        self.visible = false;
    }

    pub fn observe(&mut self, tick: u32, position: [f64; 3]) {
        let slot = self.picture_len % PICTURE_TICKS;
        self.picture[slot] = position;
        self.picture_at[slot] = tick;
        self.picture_len += 1;
        self.seen_tick = tick;
        self.visible = true;
    }

    pub fn mark_occluded(&mut self) {
        self.visible = false;
    }

    pub fn has_reacted(&self, tick: u32, difficulty: AiDifficulty) -> bool {
        f64::from(tick.saturating_sub(self.took_tick)) * TICK_PERIOD.as_secs_f64()
            >= difficulty.skill().reaction
    }

    pub fn in_grace(&self, tick: u32, difficulty: AiDifficulty) -> bool {
        self.picture_len > 0
            && !self.visible
            && f64::from(tick.saturating_sub(self.seen_tick)) * TICK_PERIOD.as_secs_f64()
                < difficulty.skill().grace
    }

    fn sample(&self, back_ticks: u32) -> Option<([f64; 3], u32)> {
        if self.picture_len == 0 {
            return None;
        }
        let held = self.picture_len.min(PICTURE_TICKS);
        let newest_tick = self.picture_at[(self.picture_len - 1) % PICTURE_TICKS];
        let mut chosen = self.picture[(self.picture_len - 1) % PICTURE_TICKS];
        let mut chosen_tick = newest_tick;
        for i in 0..held {
            let idx = (self.picture_len - 1 - i) % PICTURE_TICKS;
            chosen = self.picture[idx];
            chosen_tick = self.picture_at[idx];
            if newest_tick.saturating_sub(chosen_tick) >= back_ticks {
                break;
            }
        }
        Some((chosen, chosen_tick))
    }

    /// Lagged position and velocity estimate ignoring teleports above [`FASTEST_TARGET_SPEED`].
    pub fn believed(&self, difficulty: AiDifficulty) -> Option<([f64; 3], [f64; 3])> {
        let skill = difficulty.skill();
        let back = (skill.perception / TICK_PERIOD.as_secs_f64()).round() as u32;
        let (pos, newer_tick) = self.sample(back)?;
        let mut velocity = [0.0; 3];
        if self.visible {
            if let Some((older, older_tick)) = self.sample(back.saturating_add(SPEED_TICKS as u32))
            {
                if newer_tick > older_tick {
                    let dt = f64::from(newer_tick - older_tick) * TICK_PERIOD.as_secs_f64();
                    let candidate = [
                        (pos[0] - older[0]) / dt,
                        (pos[1] - older[1]) / dt,
                        (pos[2] - older[2]) / dt,
                    ];
                    let speed = (candidate[0] * candidate[0]
                        + candidate[1] * candidate[1]
                        + candidate[2] * candidate[2])
                        .sqrt();
                    if speed <= FASTEST_TARGET_SPEED {
                        velocity = candidate;
                    }
                }
            }
        }
        let anticipate_secs = skill.anticipate * f64::from(back) * TICK_PERIOD.as_secs_f64();
        let predicted = [
            pos[0] + velocity[0] * anticipate_secs,
            pos[1] + velocity[1] * anticipate_secs,
            pos[2] + velocity[2] * anticipate_secs,
        ];
        Some((predicted, velocity))
    }

    /// Deterministic bounded aim drift (xorshift-based, independent of match RNG).
    pub fn step_drift(&mut self, difficulty: AiDifficulty, dt: f64) -> (f64, f64) {
        let skill = difficulty.skill();
        let pull = (dt / WANDER_SECONDS).clamp(0.0, 1.0);
        let kick = skill.wander * (2.0 * pull).sqrt();
        for axis in &mut self.drift {
            self.rng_state ^= self.rng_state << 13;
            self.rng_state ^= self.rng_state >> 7;
            self.rng_state ^= self.rng_state << 17;
            let unit = (self.rng_state as f64 / u64::MAX as f64) * 2.0 - 1.0;
            *axis += -*axis * pull + kick * unit;
        }
        (self.drift[0], self.drift[1])
    }
}

/// Lead a target point by projectile flight time and gravity drop.
pub fn lead_point(
    target: [f64; 3],
    eye: [f64; 3],
    velocity: [f64; 3],
    projectile_speed: f64,
    gravity: f64,
    difficulty: AiDifficulty,
) -> [f64; 3] {
    if projectile_speed <= 0.0 || !projectile_speed.is_finite() {
        return target;
    }
    let dx = target[0] - eye[0];
    let dy = target[1] - eye[1];
    let dz = target[2] - eye[2];
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    let t = (dist / projectile_speed) * difficulty.skill().lead;
    [
        target[0] + velocity[0] * t,
        target[1] + velocity[1] * t + 0.5 * gravity * t * t,
        target[2] + velocity[2] * t,
    ]
}

/// Returns true if `(off_yaw, off_pitch)` falls inside the difficulty cone or target width.
pub fn on_target(
    difficulty: AiDifficulty,
    off_yaw: f64,
    off_pitch: f64,
    pitch: f64,
    dist: f64,
) -> bool {
    let mut cone = difficulty.skill().fire_cone;
    if dist > 0.0 {
        cone = cone.max(TARGET_WIDTH.atan2(dist));
    }
    (off_yaw * pitch.cos()).hypot(off_pitch) <= cone
}

/// Active tactic button press returned by [`TacticRunner::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TacticPress {
    pub buttons: u32,
    pub aim: AimTarget,
    pub ult_spent: bool,
    pub answered_ult: bool,
}

/// Stateful per-bot tactic cooldown, active hold, and combo runner.
#[derive(Clone, Debug, Default)]
pub struct TacticRunner {
    next_decide_tick: u32,
    tactic_ready_at: HashMap<String, u32>,
    press_buttons: u32,
    press_until_tick: u32,
    press_aim: AimTarget,
    active_combo: Vec<ComboStep>,
    combo_step: usize,
    combo_at_tick: u32,
    combo_target: Option<u32>,
}

impl TacticRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear hero-specific cooldowns, active holds, and combos when swapping heroes or respawning.
    pub fn reset(&mut self) {
        self.next_decide_tick = 0;
        self.tactic_ready_at.clear();
        self.press_buttons = 0;
        self.press_until_tick = 0;
        self.press_aim = AimTarget::None;
        self.active_combo.clear();
        self.combo_step = 0;
        self.combo_at_tick = 0;
        self.combo_target = None;
    }

    /// Select and emit the highest-priority tactic button press for `tick`.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        profile: &HeroTacticsProfile,
        difficulty: AiDifficulty,
        team_sense: &mut TeamSense,
        ctx: &TacticContext,
        engaged_target: Option<u32>,
        priority_charge_only: bool,
        tick: u32,
    ) -> TacticPress {
        if tick < self.press_until_tick {
            return TacticPress {
                buttons: self.press_buttons,
                aim: self.press_aim,
                ult_spent: false,
                answered_ult: false,
            };
        }
        self.press_buttons = 0;
        self.press_aim = AimTarget::None;

        if !self.active_combo.is_empty() {
            return self.step_combo(ctx, engaged_target, tick);
        }
        if tick < self.next_decide_tick || profile.tactics.is_empty() {
            return TacticPress {
                buttons: 0,
                aim: AimTarget::None,
                ult_spent: false,
                answered_ult: false,
            };
        }
        self.next_decide_tick = tick.saturating_add(DECIDE_EVERY_TICKS);

        let level = difficulty.level();
        for tactic in &profile.tactics {
            if priority_charge_only && tactic.aim != AimTarget::LowestAlly {
                continue;
            }
            if tactic.button & profile.graph_buttons != 0 {
                continue;
            }
            if tactic.level > level {
                continue;
            }
            let ready_at = self.tactic_ready_at.get(&tactic.name).copied().unwrap_or(0);
            if tick < ready_at {
                continue;
            }
            if tactic.ult
                && !(tactic.answer && ctx.ult_ready)
                && !team_sense.ult_allowed(
                    ctx.ult_ready,
                    ctx.has_target,
                    difficulty,
                    ctx.free_for_all,
                    tick,
                )
            {
                continue;
            }
            if !tactic.when.matches(ctx) {
                continue;
            }
            let cooldown_ticks = (tactic.every_secs / TICK_PERIOD.as_secs_f64()).round() as u32;
            self.tactic_ready_at
                .insert(tactic.name.clone(), tick.saturating_add(cooldown_ticks));
            let hold = tactic.hold_ticks.max(TACTIC_TAP_TICKS);
            self.press_buttons = tactic.button;
            self.press_until_tick = tick.saturating_add(hold);
            self.press_aim = tactic.aim;
            if !tactic.then.is_empty() && level >= tactic.then_level {
                if let Some(target) = engaged_target {
                    self.active_combo = tactic.then.clone();
                    self.combo_step = 0;
                    self.combo_at_tick = tick.saturating_add(tactic.then[0].after_ticks);
                    self.combo_target = Some(target);
                }
            }
            let ult_spent = tactic.ult && !ctx.free_for_all;
            if ult_spent {
                team_sense.ult_spent = true;
                team_sense.ult_at = tick;
            }
            return TacticPress {
                buttons: tactic.button,
                aim: tactic.aim,
                ult_spent,
                answered_ult: tactic.answer,
            };
        }

        TacticPress {
            buttons: 0,
            aim: AimTarget::None,
            ult_spent: false,
            answered_ult: false,
        }
    }

    fn step_combo(
        &mut self,
        ctx: &TacticContext,
        engaged_target: Option<u32>,
        tick: u32,
    ) -> TacticPress {
        if tick < self.combo_at_tick {
            return TacticPress {
                buttons: 0,
                aim: AimTarget::None,
                ult_spent: false,
                answered_ult: false,
            };
        }
        let step = &self.active_combo[self.combo_step];
        let target_lost = engaged_target != self.combo_target || !ctx.visible;
        let out_of_range = step.within > 0.0 && ctx.target_dist > step.within;
        if target_lost || out_of_range {
            self.active_combo.clear();
            self.combo_target = None;
            self.next_decide_tick = tick;
            return TacticPress {
                buttons: 0,
                aim: AimTarget::None,
                ult_spent: false,
                answered_ult: false,
            };
        }
        let button = step.button;
        let hold = step.hold_ticks.max(TACTIC_TAP_TICKS);
        self.press_buttons = button;
        self.press_until_tick = tick.saturating_add(hold);
        self.combo_step += 1;
        if self.combo_step >= self.active_combo.len() {
            self.active_combo.clear();
            self.combo_target = None;
            self.next_decide_tick = self.press_until_tick;
        } else {
            self.combo_at_tick =
                tick.saturating_add(self.active_combo[self.combo_step].after_ticks);
        }
        TacticPress {
            buttons: button,
            aim: AimTarget::None,
            ult_spent: false,
            answered_ult: false,
        }
    }
}

/// Intent emitted by a server-only `m_aiController` for one simulation tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AiControllerIntent {
    pub move_target: Option<[f64; 3]>,
    pub aim_dir: Option<[f64; 3]>,
    pub arrive_radius: f64,
    pub buttons: u32,
    pub hold_fire: bool,
}

impl AiControllerIntent {
    pub fn zeroed() -> Self {
        Self::default()
    }
}

/// ECS component representing server-only AI controller identity and lifecycle.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct AiControllerIdentity {
    pub controller: u32,
    pub pawn: u32,
    pub team: u8,
    /// Asset GUID resolved dynamically from the body's `m_aiController` definition.
    pub ai_definition_guid: u64,
    pub difficulty: AiDifficulty,
}

/// ECS component storing transactional controller state rolled back on any fault.
#[derive(Component, Clone, Debug, Default, PartialEq)]
pub struct AiControllerState {
    pub intent: AiControllerIntent,
    pub engaged_target: Option<u32>,
    pub slot_targets: BTreeMap<u32, u32>,
    pub last_tick: u32,
    pub step_count: u64,
    pub faulted: bool,
}

/// Server-only `m_aiController` runner with `StockBotScript`-style ECS transactional rollback.
pub struct HeroAiController {
    ecs: EcsWorld,
    subject: Entity,
    faulted: bool,
}

impl HeroAiController {
    pub fn new(
        controller: u32,
        pawn: u32,
        team: u8,
        ai_definition_guid: u64,
        difficulty: AiDifficulty,
    ) -> Self {
        let mut ecs = EcsWorld::new();
        let subject = ecs
            .spawn((
                AiControllerIdentity {
                    controller,
                    pawn,
                    team,
                    ai_definition_guid,
                    difficulty,
                },
                AiControllerState::default(),
            ))
            .id();
        Self {
            ecs,
            subject,
            faulted: false,
        }
    }

    pub fn is_faulted(&self) -> bool {
        self.faulted
    }

    pub fn identity(&self) -> Option<&AiControllerIdentity> {
        self.ecs.get::<AiControllerIdentity>(self.subject)
    }

    pub fn state(&self) -> Option<&AiControllerState> {
        self.ecs.get::<AiControllerState>(self.subject)
    }

    pub fn set_difficulty(&mut self, difficulty: AiDifficulty) {
        if let Some(mut identity) = self.ecs.get_mut::<AiControllerIdentity>(self.subject) {
            identity.difficulty = difficulty;
        }
    }

    fn snapshot_rollback(&self) -> Option<(AiControllerIdentity, AiControllerState)> {
        let identity = *self.ecs.get::<AiControllerIdentity>(self.subject)?;
        let state = self.ecs.get::<AiControllerState>(self.subject)?.clone();
        Some((identity, state))
    }

    fn restore_rollback(&mut self, saved: (AiControllerIdentity, AiControllerState)) {
        self.ecs.entity_mut(self.subject).insert(saved);
    }

    /// Execute one controller step transactionally.
    ///
    /// On error, rolls back ECS components to their pre-step snapshot, latches
    /// `faulted = true`, and zeroes the stored intent so no partial state or stuck
    /// buttons survive a faulty AI graph.
    pub fn step_transactional<F>(&mut self, tick: u32, f: F) -> Result<AiControllerIntent, String>
    where
        F: FnOnce(&AiControllerIdentity, &mut AiControllerState) -> Result<(), String>,
    {
        if self.faulted {
            return Ok(AiControllerIntent::zeroed());
        }
        let Some(saved) = self.snapshot_rollback() else {
            self.faulted = true;
            return Err("AI controller ECS components missing".to_owned());
        };
        let identity = saved.0;
        let mut next_state = saved.1.clone();
        let outcome = f(&identity, &mut next_state);
        match outcome {
            Ok(()) => {
                next_state.last_tick = tick;
                next_state.step_count = next_state.step_count.saturating_add(1);
                let intent = next_state.intent;
                self.ecs.entity_mut(self.subject).insert(next_state);
                Ok(intent)
            }
            Err(error) => {
                self.restore_rollback(saved);
                self.faulted = true;
                if let Some(mut state) = self.ecs.get_mut::<AiControllerState>(self.subject) {
                    state.faulted = true;
                    state.intent = AiControllerIntent::zeroed();
                }
                Err(error)
            }
        }
    }

    /// Reset transient controller state for a pawn respawn without leaking stale targets/intent.
    pub fn reset_for_respawn(&mut self, new_pawn: u32, tick: u32) {
        self.faulted = false;
        if let Some(mut identity) = self.ecs.get_mut::<AiControllerIdentity>(self.subject) {
            identity.pawn = new_pawn;
        }
        if let Some(mut state) = self.ecs.get_mut::<AiControllerState>(self.subject) {
            *state = AiControllerState {
                last_tick: tick,
                ..AiControllerState::default()
            };
        }
    }

    /// Clear transient target/slot/intent state on a hero swap while keeping the same pawn.
    pub fn reset_for_hero_swap(&mut self, tick: u32) {
        if let Some(mut state) = self.ecs.get_mut::<AiControllerState>(self.subject) {
            let step_count = state.step_count;
            let faulted = state.faulted;
            *state = AiControllerState {
                last_tick: tick,
                step_count,
                faulted,
                ..AiControllerState::default()
            };
        }
    }
}

/// Custom-game / vs-AI seat entry mirroring OpenWatch `customai.go`'s `AISpec`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct CustomAiSpec {
    pub id: u64,
    pub hero_guid: u64,
    pub team: u8,
    pub difficulty: AiDifficulty,
}

/// Reconciliation delta produced by [`diff_custom_ai_roster`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CustomAiDiff {
    pub remove: Vec<u64>,
    pub update_difficulty: Vec<(u64, AiDifficulty)>,
    pub spawn: Vec<CustomAiSpec>,
}

/// Compute adds/removes/difficulty updates between current and desired AI rosters.
pub fn diff_custom_ai_roster(current: &[CustomAiSpec], desired: &[CustomAiSpec]) -> CustomAiDiff {
    let mut diff = CustomAiDiff::default();
    let desired_by_id: HashMap<u64, CustomAiSpec> = desired
        .iter()
        .copied()
        .filter(|spec| spec.team <= 1)
        .map(|spec| (spec.id, spec))
        .collect();
    let mut kept = HashMap::new();

    for existing in current {
        match desired_by_id.get(&existing.id) {
            Some(want) if want.team == existing.team && want.hero_guid == existing.hero_guid => {
                kept.insert(existing.id, true);
                if want.difficulty != existing.difficulty {
                    diff.update_difficulty.push((existing.id, want.difficulty));
                }
            }
            _ => diff.remove.push(existing.id),
        }
    }

    for spec in desired {
        if spec.team <= 1 && !kept.contains_key(&spec.id) {
            diff.spawn.push(*spec);
        }
    }
    diff
}

fn planar_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - b[0]).hypot(a[2] - b[2])
}
