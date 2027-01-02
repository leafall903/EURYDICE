//! Generic data-driven PvE spawning runtime: ecology/family alive-cost caps,
//! regular/post-fill cooldowns, black-door arrivals, and vehicle spline movement.
//!
//! Adapted in design from OpenWatch snapshot `internal/game/match/pve_spawning.go`
//! and `internal/game/match/retribution35.go` (`LicenseRef-OpenWatch-Snapshot-1.0`).
//! Keeps zero hardcoded GUIDs, wave tables, or display-name branches.

use std::collections::BTreeMap;

use super::director::rulesets_satisfied;

/// Default vehicle spline pacing constants matching OpenWatch `retribution35.go`.
pub const DEFAULT_VEHICLE_BRAKE_ACCEL: f64 = 10.0;
pub const DEFAULT_VEHICLE_MIN_SPEED: f64 = 2.0;
pub const DEFAULT_VEHICLE_HOLD_S: f64 = 1.0;

/// Minimum cooldown floor (s) between allocation attempts.
pub const MIN_SPAWN_COOLDOWN_S: f64 = 0.1;

/// One actor inside a spawn performance (`STUAISpawnPerformance.m_actors`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerformanceActorSpec {
    pub roster_id: u64,
    pub cost: u32,
    pub spawn_delay_s: f64,
}

/// Authored spawn performance (`STUAISpawnPerformance`).
#[derive(Clone, Debug, PartialEq)]
pub struct SpawnPerformanceSpec {
    pub id: u64,
    pub one_shot: bool,
    pub delay_before_reuse_s: f64,
    pub actors: Vec<PerformanceActorSpec>,
}

/// Active spawn family declared by a mode script (`DeclareSpawnFamily`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpawnFamilyState {
    pub family_id: u64,
    /// Zero means uncapped.
    pub max_alive_cost: u32,
}

/// Living spawned unit tracked by the PvE spawning service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpawnMember {
    pub body_entity: u32,
    pub family_id: u64,
    pub cost: u32,
    pub fountain_entity: u32,
}

/// Regular and post-fill cooldown ranges for a spawn job.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpawnCooldownConfig {
    pub min_s: f64,
    pub max_s: f64,
    pub min_post_fill_s: f64,
    pub max_post_fill_s: f64,
}

impl SpawnCooldownConfig {
    pub const fn fixed(regular_s: f64, post_fill_s: f64) -> Self {
        Self {
            min_s: regular_s,
            max_s: regular_s,
            min_post_fill_s: post_fill_s,
            max_post_fill_s: post_fill_s,
        }
    }

    pub fn sample(self, post_fill: bool, roll_0_1: f64) -> f64 {
        let (lo, hi) = if post_fill {
            (self.min_post_fill_s, self.max_post_fill_s)
        } else {
            (self.min_s, self.max_s)
        };
        let lo = lo.max(0.0);
        let hi = hi.max(lo);
        let t = roll_0_1.clamp(0.0, 1.0);
        (lo + (hi - lo) * t).max(MIN_SPAWN_COOLDOWN_S)
    }
}

impl Default for SpawnCooldownConfig {
    fn default() -> Self {
        Self::fixed(MIN_SPAWN_COOLDOWN_S, MIN_SPAWN_COOLDOWN_S)
    }
}

/// Active spawn request job registered by a mission script.
#[derive(Clone, Debug, PartialEq)]
pub struct SpawnJob {
    pub id: u64,
    pub family_id: u64,
    pub allocation_limit: u32,
    pub allocations: u32,
    pub fuel: u32,
    pub spent: u32,
    pub max_active_cost: u32,
    pub punch_through: bool,
    pub use_encounter_cost_toward_budget: bool,
    pub cooldown: SpawnCooldownConfig,
    pub next_ready_s: f64,
    pub filled: bool,
    pub units: Vec<SpawnMember>,
}

impl SpawnJob {
    pub fn is_ready(&self, now_s: f64) -> bool {
        now_s >= self.next_ready_s
    }

    pub fn alive_cost(&self) -> u32 {
        self.units.iter().map(|u| u.cost).sum()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AllocationOutcome {
    pub allocated: bool,
    pub budget_filled: bool,
    pub cost_spent: u32,
}

/// Queued black-door actor awaiting its `ready_at_s` arrival time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlackDoorArrival {
    pub job_id: u64,
    pub placeable_index: usize,
    pub family_id: u64,
    pub roster_id: u64,
    pub performance_id: u64,
    pub cost: u32,
    pub ready_at_s: f64,
    pub start: [f64; 3],
    pub end: [f64; 3],
    pub yaw: f64,
    pub stay_open: bool,
    pub alarm_hold_s: f64,
}

/// Cubic polynomial spline segment: `at + b*t + c_quad*t^2 + c*t^3`
/// matching `STUWaypointInstanceData` (`m_coeffD + m_coeffC*t + m_coeffB*t^2 + m_coeffA*t^3`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicSplineSegment {
    pub at: [f64; 3],
    pub b: [f64; 3],
    pub a: [f64; 3],
    pub c: [f64; 3],
}

impl CubicSplineSegment {
    pub fn position(&self, t: f64) -> [f64; 3] {
        let t2 = t * t;
        let t3 = t2 * t;
        [
            self.at[0] + self.b[0] * t + self.a[0] * t2 + self.c[0] * t3,
            self.at[1] + self.b[1] * t + self.a[1] * t2 + self.c[1] * t3,
            self.at[2] + self.b[2] * t + self.a[2] * t2 + self.c[2] * t3,
        ]
    }

    pub fn tangent(&self, t: f64) -> [f64; 3] {
        let t2 = t * t;
        [
            self.b[0] + 2.0 * self.a[0] * t + 3.0 * self.c[0] * t2,
            self.b[1] + 2.0 * self.a[1] * t + 3.0 * self.c[1] * t2,
            self.b[2] + 2.0 * self.a[2] * t + 3.0 * self.c[2] * t2,
        ]
    }

    pub fn linear(start: [f64; 3], end: [f64; 3]) -> Self {
        Self {
            at: start,
            b: [end[0] - start[0], end[1] - start[1], end[2] - start[2]],
            a: [0.0; 3],
            c: [0.0; 3],
        }
    }

    pub fn arc_length(&self, steps: usize) -> f64 {
        let n = steps.max(1);
        let mut prev = self.position(0.0);
        let mut total = 0.0;
        for i in 1..=n {
            let cur = self.position(i as f64 / n as f64);
            total += dist3(prev, cur);
            prev = cur;
        }
        total
    }
}

/// Chained cubic spline path for approach/retreat vehicle movement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SplineWay {
    segments: Vec<CubicSplineSegment>,
    segment_lengths: Vec<f64>,
    total_length: f64,
}

impl SplineWay {
    pub fn from_segments(segments: Vec<CubicSplineSegment>) -> Self {
        let segment_lengths: Vec<f64> = segments.iter().map(|s| s.arc_length(16)).collect();
        let total_length = segment_lengths.iter().sum();
        Self {
            segments,
            segment_lengths,
            total_length,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    pub const fn total_length(&self) -> f64 {
        self.total_length
    }

    pub fn sample_at_distance(&self, along: f64) -> ([f64; 3], [f64; 3]) {
        if self.segments.is_empty() {
            return ([0.0; 3], [0.0, 0.0, 1.0]);
        }
        let mut remaining = along.clamp(0.0, self.total_length);
        for (segment, &seg_len) in self.segments.iter().zip(self.segment_lengths.iter()) {
            if remaining <= seg_len || seg_len <= 0.0 {
                let t = if seg_len > 0.0 {
                    (remaining / seg_len).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                return (segment.position(t), segment.tangent(t));
            }
            remaining -= seg_len;
        }
        let last = &self.segments[self.segments.len() - 1];
        (last.position(1.0), last.tangent(1.0))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VehicleLeg {
    Idle,
    Approach,
    Hold,
    Retreat,
    Complete,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehicleStepOutput {
    pub position: [f64; 3],
    pub yaw: f64,
    pub velocity: [f64; 3],
    pub current_speed: f64,
    pub acceleration: f64,
    pub turn_rate: f64,
    pub distance_remaining: f64,
    pub on_approach_or_dropoff: bool,
    pub near_destination: bool,
    pub finished_approach: bool,
    pub finished_retreat: bool,
}

/// Server-authoritative spline mover for dropships, gunships, and boats.
#[derive(Clone, Debug, PartialEq)]
pub struct VehicleSplineMover {
    pub entity: u32,
    pub approach: SplineWay,
    pub retreat: SplineWay,
    pub speed: f64,
    pub brake_accel: f64,
    pub min_speed: f64,
    pub hold_s: f64,
    pub near_distance: f64,
    pub along: f64,
    pub current_speed: f64,
    pub velocity: [f64; 3],
    pub position: [f64; 3],
    pub yaw: f64,
    pub leg: VehicleLeg,
    hold_elapsed_s: f64,
    near_emitted: bool,
}

impl VehicleSplineMover {
    pub fn new(entity: u32, approach: SplineWay, retreat: SplineWay, speed: f64) -> Self {
        let (position, dir) = approach.sample_at_distance(0.0);
        let yaw = if dir[0] != 0.0 || dir[2] != 0.0 {
            dir[0].atan2(dir[2])
        } else {
            0.0
        };
        Self {
            entity,
            approach,
            retreat,
            speed: speed.max(DEFAULT_VEHICLE_MIN_SPEED),
            brake_accel: DEFAULT_VEHICLE_BRAKE_ACCEL,
            min_speed: DEFAULT_VEHICLE_MIN_SPEED,
            hold_s: DEFAULT_VEHICLE_HOLD_S,
            near_distance: 0.0,
            along: 0.0,
            current_speed: 0.0,
            velocity: [0.0; 3],
            position,
            yaw,
            leg: VehicleLeg::Idle,
            hold_elapsed_s: 0.0,
            near_emitted: false,
        }
    }

    pub fn start_approach(&mut self) {
        if self.approach.is_empty() {
            return;
        }
        self.leg = VehicleLeg::Approach;
        self.along = 0.0;
        self.current_speed = 0.0;
        self.near_emitted = false;
        let (pos, dir) = self.approach.sample_at_distance(0.0);
        self.position = pos;
        if dir[0] != 0.0 || dir[2] != 0.0 {
            self.yaw = dir[0].atan2(dir[2]);
        }
    }

    pub fn start_retreat(&mut self) {
        if self.retreat.is_empty() {
            self.leg = VehicleLeg::Complete;
            return;
        }
        self.leg = VehicleLeg::Retreat;
        self.along = 0.0;
        self.current_speed = 0.0;
        self.near_emitted = false;
    }

    pub fn step(&mut self, dt_s: f64) -> VehicleStepOutput {
        let dt = dt_s.max(1e-6);
        let mut near_destination = false;
        let mut finished_approach = false;
        let mut finished_retreat = false;
        let mut acceleration = 0.0;
        let mut turn_rate = 0.0;
        let mut distance_remaining = 0.0;

        match self.leg {
            VehicleLeg::Idle | VehicleLeg::Complete => {
                self.velocity = [0.0; 3];
                self.current_speed = 0.0;
            }
            VehicleLeg::Hold => {
                self.velocity = [0.0; 3];
                self.current_speed = 0.0;
                self.hold_elapsed_s += dt;
                if self.hold_elapsed_s >= self.hold_s {
                    self.start_retreat();
                }
            }
            VehicleLeg::Approach | VehicleLeg::Retreat => {
                let is_approach = self.leg == VehicleLeg::Approach;
                let way = if is_approach {
                    &self.approach
                } else {
                    &self.retreat
                };
                let length = way.total_length();
                let room = if is_approach {
                    (length - self.along).max(0.0)
                } else {
                    self.along.max(0.0)
                };
                let pace = self
                    .speed
                    .min(self.min_speed.max((2.0 * self.brake_accel * room).sqrt()));
                self.along = (self.along + dt * pace).min(length);
                let (pos, dir) = way.sample_at_distance(self.along);
                let next_yaw = if dir[0] != 0.0 || dir[2] != 0.0 {
                    dir[0].atan2(dir[2])
                } else {
                    self.yaw
                };
                acceleration = (pace - self.current_speed) / dt;
                turn_rate = wrap_angle_pi(next_yaw - self.yaw) / dt;
                self.velocity = [
                    (pos[0] - self.position[0]) / dt,
                    (pos[1] - self.position[1]) / dt,
                    (pos[2] - self.position[2]) / dt,
                ];
                self.position = pos;
                self.yaw = next_yaw;
                self.current_speed = pace;
                distance_remaining = (length - self.along).max(0.0);

                if !self.near_emitted && distance_remaining <= self.near_distance {
                    self.near_emitted = true;
                    near_destination = true;
                }
                if self.along >= length {
                    if is_approach {
                        finished_approach = true;
                        self.leg = VehicleLeg::Hold;
                        self.hold_elapsed_s = 0.0;
                    } else {
                        finished_retreat = true;
                        self.leg = VehicleLeg::Complete;
                    }
                }
            }
        }

        VehicleStepOutput {
            position: self.position,
            yaw: self.yaw,
            velocity: self.velocity,
            current_speed: self.current_speed,
            acceleration,
            turn_rate,
            distance_remaining,
            on_approach_or_dropoff: self.leg == VehicleLeg::Approach,
            near_destination,
            finished_approach,
            finished_retreat,
        }
    }
}

/// Runtime state for the PvE spawning service shared by all Archives missions.
#[derive(Clone, Debug, Default)]
pub struct PveSpawningRuntime {
    pub enabled: bool,
    pub active_rulesets: Vec<u64>,
    families: BTreeMap<u64, SpawnFamilyState>,
    units: Vec<SpawnMember>,
    jobs: BTreeMap<u64, SpawnJob>,
    performed: BTreeMap<(usize, u64), f64>,
    black_door_arrivals: Vec<BlackDoorArrival>,
    vehicles: Vec<VehicleSplineMover>,
    last_job_id: u64,
}

impl PveSpawningRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enable(&mut self) {
        self.enabled = true;
    }

    pub fn add_ruleset(&mut self, ruleset_id: u64) {
        if !self.active_rulesets.contains(&ruleset_id) {
            self.active_rulesets.push(ruleset_id);
        }
    }

    pub fn has_all_rulesets(&self, required: &[u64]) -> bool {
        rulesets_satisfied(required, &self.active_rulesets)
    }

    pub fn declare_family(&mut self, family_id: u64, max_alive_cost: u32) {
        self.families.insert(
            family_id,
            SpawnFamilyState {
                family_id,
                max_alive_cost,
            },
        );
    }

    pub fn remove_family(&mut self, family_id: u64) {
        self.families.remove(&family_id);
    }

    pub fn active_cost_for_family(&self, family_id: u64) -> u32 {
        self.units
            .iter()
            .filter(|u| u.family_id == family_id)
            .map(|u| u.cost)
            .sum()
    }

    pub fn living_unit_count(&self) -> usize {
        self.units.len()
    }

    pub fn register_job(&mut self, mut job: SpawnJob) -> u64 {
        self.last_job_id += 1;
        job.id = self.last_job_id;
        let id = job.id;
        self.jobs.insert(id, job);
        id
    }

    pub fn job(&self, job_id: u64) -> Option<&SpawnJob> {
        self.jobs.get(&job_id)
    }

    pub fn remove_job(&mut self, job_id: u64) -> Option<SpawnJob> {
        self.jobs.remove(&job_id)
    }

    /// Compute the remaining budget allowed for `job_id`, enforcing family
    /// `max_alive_cost` (unless `punch_through`), job `max_active_cost`, and `fuel`.
    pub fn available_budget(&self, job_id: u64) -> Option<u32> {
        let job = self.jobs.get(&job_id)?;
        let mut budget = u32::MAX;
        if let Some(family) = self.families.get(&job.family_id) {
            if family.max_alive_cost > 0 {
                let active = self.active_cost_for_family(job.family_id);
                if active >= family.max_alive_cost {
                    return Some(0);
                }
                if !job.punch_through {
                    budget = budget.min(family.max_alive_cost - active);
                }
            }
        }
        if job.use_encounter_cost_toward_budget {
            if job.max_active_cost > 0 {
                let alive = job.alive_cost();
                if alive >= job.max_active_cost {
                    return Some(0);
                }
                budget = budget.min(job.max_active_cost - alive);
            }
            if job.fuel > 0 {
                if job.spent >= job.fuel {
                    return Some(0);
                }
                budget = budget.min(job.fuel - job.spent);
            }
        }
        Some(budget)
    }

    /// Record spawned units for a job, update spent cost and allocation count,
    /// and schedule the regular cooldown (or report `budget_filled`).
    pub fn record_allocation(
        &mut self,
        job_id: u64,
        spawned: Vec<SpawnMember>,
        now_s: f64,
        roll_0_1: f64,
    ) -> AllocationOutcome {
        if spawned.is_empty() {
            return AllocationOutcome {
                allocated: false,
                budget_filled: false,
                cost_spent: 0,
            };
        }
        let Some(job) = self.jobs.get_mut(&job_id) else {
            return AllocationOutcome {
                allocated: false,
                budget_filled: false,
                cost_spent: 0,
            };
        };
        let cost_spent: u32 = spawned.iter().map(|u| u.cost).sum();
        self.units.extend(spawned.iter().copied());
        job.units.extend(spawned);
        job.allocations += 1;
        if job.use_encounter_cost_toward_budget {
            job.spent = job.spent.saturating_add(cost_spent);
        }
        job.filled = false;
        job.next_ready_s = now_s + job.cooldown.sample(false, roll_0_1);
        let budget_filled = (job.allocation_limit > 0 && job.allocations >= job.allocation_limit)
            || (job.fuel > 0 && job.spent >= job.fuel);
        AllocationOutcome {
            allocated: true,
            budget_filled,
            cost_spent,
        }
    }

    /// Hold a job on its post-fill cooldown once per fill cycle.
    pub fn mark_job_filled(&mut self, job_id: u64, now_s: f64, roll_0_1: f64) {
        if let Some(job) = self.jobs.get_mut(&job_id) {
            if job.filled {
                return;
            }
            job.filled = true;
            let until = now_s + job.cooldown.sample(true, roll_0_1);
            job.next_ready_s = job.next_ready_s.max(until);
        }
    }

    /// Enforce `m_oneShotPerformance` and `m_delayBeforeReuse` per spawner/performance.
    pub fn can_play_performance(
        &mut self,
        placeable_index: usize,
        perf: &SpawnPerformanceSpec,
        now_s: f64,
    ) -> bool {
        let key = (placeable_index, perf.id);
        if let Some(&last_s) = self.performed.get(&key) {
            if perf.one_shot || now_s < last_s + perf.delay_before_reuse_s.max(0.0) {
                return false;
            }
        }
        self.performed.insert(key, now_s);
        true
    }

    /// Queue a black-door performance's actors if spawning is enabled and the
    /// performance passes one-shot/reuse cooldown gating.
    #[allow(clippy::too_many_arguments)]
    pub fn queue_black_door_performance(
        &mut self,
        placeable_index: usize,
        family_id: u64,
        perf: &SpawnPerformanceSpec,
        start: [f64; 3],
        end: [f64; 3],
        yaw: f64,
        stay_open: bool,
        alarm_hold_s: f64,
        now_s: f64,
    ) -> Option<u64> {
        if !self.enabled || !self.can_play_performance(placeable_index, perf, now_s) {
            return None;
        }
        self.last_job_id += 1;
        let job_id = self.last_job_id;
        for actor in &perf.actors {
            self.black_door_arrivals.push(BlackDoorArrival {
                job_id,
                placeable_index,
                family_id,
                roster_id: actor.roster_id,
                performance_id: perf.id,
                cost: actor.cost,
                ready_at_s: now_s + actor.spawn_delay_s.max(0.0),
                start,
                end,
                yaw,
                stay_open,
                alarm_hold_s,
            });
        }
        Some(job_id)
    }

    pub fn pending_black_door_count(&self) -> usize {
        self.black_door_arrivals.len()
    }

    pub fn drain_ready_black_door_arrivals(&mut self, now_s: f64) -> Vec<BlackDoorArrival> {
        let mut ready = Vec::new();
        let mut pending = Vec::with_capacity(self.black_door_arrivals.len());
        for arrival in self.black_door_arrivals.drain(..) {
            if now_s >= arrival.ready_at_s {
                ready.push(arrival);
            } else {
                pending.push(arrival);
            }
        }
        self.black_door_arrivals = pending;
        ready
    }

    pub fn add_vehicle(&mut self, vehicle: VehicleSplineMover) {
        self.vehicles.push(vehicle);
    }

    pub fn vehicle_count(&self) -> usize {
        self.vehicles.len()
    }

    pub fn step_vehicles(&mut self, dt_s: f64) -> Vec<(u32, VehicleStepOutput)> {
        let mut outputs = Vec::with_capacity(self.vehicles.len());
        let mut kept = Vec::with_capacity(self.vehicles.len());
        for mut vehicle in self.vehicles.drain(..) {
            let out = vehicle.step(dt_s);
            outputs.push((vehicle.entity, out));
            if vehicle.leg != VehicleLeg::Complete {
                kept.push(vehicle);
            }
        }
        self.vehicles = kept;
        outputs
    }

    pub fn prune_dead(&mut self, is_alive: impl Fn(u32) -> bool) {
        self.units.retain(|u| is_alive(u.body_entity));
        for job in self.jobs.values_mut() {
            job.units.retain(|u| is_alive(u.body_entity));
        }
    }
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn wrap_angle_pi(angle: f64) -> f64 {
    let tau = std::f64::consts::TAU;
    let mut wrapped = (angle + std::f64::consts::PI).rem_euclid(tau) - std::f64::consts::PI;
    if wrapped <= -std::f64::consts::PI {
        wrapped += tau;
    }
    wrapped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_and_job_caps_with_punch_through_and_cooldowns() {
        let mut sp = PveSpawningRuntime::new();
        sp.enable();
        sp.declare_family(1, 100);
        let job_id = sp.register_job(SpawnJob {
            id: 0,
            family_id: 1,
            allocation_limit: 2,
            allocations: 0,
            fuel: 120,
            spent: 0,
            max_active_cost: 90,
            punch_through: false,
            use_encounter_cost_toward_budget: true,
            cooldown: SpawnCooldownConfig::fixed(1.0, 3.0),
            next_ready_s: 0.0,
            filled: false,
            units: vec![],
        });

        assert_eq!(sp.available_budget(job_id), Some(90));
        let out = sp.record_allocation(
            job_id,
            vec![SpawnMember {
                body_entity: 10,
                family_id: 1,
                cost: 60,
                fountain_entity: 1,
            }],
            5.0,
            0.5,
        );
        assert!(out.allocated && !out.budget_filled);
        assert_eq!(sp.active_cost_for_family(1), 60);
        assert_eq!(sp.available_budget(job_id), Some(30));
        assert!(!sp.job(job_id).unwrap().is_ready(5.5));
        assert!(sp.job(job_id).unwrap().is_ready(6.0));

        // Post-fill cooldown runs once per fill cycle.
        sp.mark_job_filled(job_id, 6.0, 0.5);
        assert!(!sp.job(job_id).unwrap().is_ready(8.5));
        assert!(sp.job(job_id).unwrap().is_ready(9.0));

        // Second allocation hits allocation_limit = 2 -> budget_filled.
        let out2 = sp.record_allocation(
            job_id,
            vec![SpawnMember {
                body_entity: 11,
                family_id: 1,
                cost: 30,
                fountain_entity: 1,
            }],
            9.0,
            0.5,
        );
        assert!(out2.allocated && out2.budget_filled);
        assert_eq!(sp.available_budget(job_id), Some(0));

        // Pruning dead units frees family budget.
        sp.prune_dead(|id| id == 11);
        assert_eq!(sp.active_cost_for_family(1), 30);
    }

    #[test]
    fn black_door_one_shot_reuse_delay_and_arrival_timing() {
        let mut sp = PveSpawningRuntime::new();
        let one_shot = SpawnPerformanceSpec {
            id: 0x482a,
            one_shot: true,
            delay_before_reuse_s: 0.0,
            actors: vec![PerformanceActorSpec {
                roster_id: 1,
                cost: 20,
                spawn_delay_s: 0.5,
            }],
        };
        // Disabled runtime rejects queuing.
        assert!(
            sp.queue_black_door_performance(
                1, 1, &one_shot, [0.0; 3], [1.0; 3], 0.0, false, 2.0, 0.0
            )
            .is_none()
        );
        sp.enable();
        assert!(
            sp.queue_black_door_performance(
                1, 1, &one_shot, [0.0; 3], [1.0; 3], 0.0, false, 2.0, 10.0
            )
            .is_some()
        );
        // One-shot cannot play twice on the same placeable.
        assert!(
            sp.queue_black_door_performance(
                1, 1, &one_shot, [0.0; 3], [1.0; 3], 0.0, false, 2.0, 99.0
            )
            .is_none()
        );
        assert!(sp.drain_ready_black_door_arrivals(10.2).is_empty());
        let ready = sp.drain_ready_black_door_arrivals(10.6);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].roster_id, 1);

        let reusable = SpawnPerformanceSpec {
            id: 0x5000,
            one_shot: false,
            delay_before_reuse_s: 8.0,
            actors: vec![PerformanceActorSpec {
                roster_id: 2,
                cost: 10,
                spawn_delay_s: 0.0,
            }],
        };
        assert!(sp.can_play_performance(2, &reusable, 10.0));
        assert!(!sp.can_play_performance(2, &reusable, 17.9));
        assert!(sp.can_play_performance(2, &reusable, 18.0));
    }

    #[test]
    fn vehicle_spline_mover_approaches_holds_and_retreats() {
        let approach = SplineWay::from_segments(vec![CubicSplineSegment::linear(
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 20.0],
        )]);
        let retreat = SplineWay::from_segments(vec![CubicSplineSegment::linear(
            [0.0, 0.0, 20.0],
            [0.0, 0.0, 40.0],
        )]);
        let mut mover = VehicleSplineMover::new(900, approach, retreat, 20.0);
        mover.hold_s = 0.2;
        mover.near_distance = 5.0;
        mover.start_approach();

        let mut sp = PveSpawningRuntime::new();
        sp.add_vehicle(mover);

        let mut saw_near = false;
        let mut saw_arrived = false;
        let mut saw_retreated = false;
        for _ in 0..80 {
            for (_, out) in sp.step_vehicles(0.1) {
                saw_near |= out.near_destination;
                saw_arrived |= out.finished_approach;
                saw_retreated |= out.finished_retreat;
            }
            if sp.vehicle_count() == 0 {
                break;
            }
        }
        assert!(saw_near);
        assert!(saw_arrived);
        assert!(saw_retreated);
        assert_eq!(sp.vehicle_count(), 0);
    }
}
