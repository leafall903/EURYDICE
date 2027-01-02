//! Opt-in parallel observer frame build helper with serial correctness fallback.
//!
//! # OpenWatch provenance
//! Adapted from `openwatch/internal/game/observers/parallel.go` (`flush`, `fanOut`,
//! `riskOf`, `risky`, `distinct`, `maxHelpers = 3`; OpenWatch Snapshot License 1.0).
//!
//! ## Design comparison (OpenWatch vs EURYDICE)
//! - **Kept from EURYDICE:** exclusive per-room OS thread ownership of simulation
//!   state (`Room`/`World` are never mutated concurrently) and the serial build
//!   order ([`build_frames_serial`]) as the correctness oracle.
//! - **Adopted from OpenWatch:** grouping jobs by owner/body so each group's jobs
//!   stay ordered, classifying graphs with conditional sites / lazy outputs /
//!   unknown dynamic states / cross-entity links as risky, checking distinct entity
//!   keys across groups, bounding worker threads to [`MAX_FANOUT_HELPERS`] (3) via
//!   atomic work-stealing, running risky groups serially after workers join, and
//!   emitting results strictly in original input job order.
//! - **Rejected from OpenWatch:** raw goroutine helper pool and per-replica mutable
//!   shared maps. Scoped threads (`std::thread::scope`) return worker-local vectors
//!   so frame building requires zero locks and zero `unsafe` code.

use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

/// Upper bound on extra worker threads per fan-out (matches OpenWatch `maxHelpers`).
pub(super) const MAX_FANOUT_HELPERS: usize = 3;

/// Minimum number of safe groups required before spawning helper threads.
pub(super) const MIN_PARALLEL_GROUPS: usize = 2;

/// Risk flags describing whether a job's graph snapshot may escape its own body
/// or require mutable access to shared room/simulation state.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct GraphRiskFlags {
    /// Graph evaluates conditional client values during snapshot.
    pub conditional_sites: bool,
    /// Active state computes its output lazily (e.g. probes, casts, dynamic fields).
    pub lazy_output_active: bool,
    /// Unknown, StEC, or dynamic payload state is active or has begun.
    pub unknown_or_dynamic_state: bool,
    /// Script instance parent or above belongs to a different entity.
    pub cross_entity_link: bool,
    /// Frame build requires mutable access to shared room/simulation state.
    pub shared_mutable_state: bool,
}

impl GraphRiskFlags {
    /// Returns flags marking a job as requiring exclusive serial execution.
    pub(super) const fn shared_mutable() -> Self {
        Self {
            conditional_sites: false,
            lazy_output_active: false,
            unknown_or_dynamic_state: false,
            cross_entity_link: false,
            shared_mutable_state: true,
        }
    }

    /// Returns `true` if any flag requires falling back to serial execution.
    pub(super) const fn is_risky(self) -> bool {
        self.conditional_sites
            || self.lazy_output_active
            || self.unknown_or_dynamic_state
            || self.cross_entity_link
            || self.shared_mutable_state
    }
}

/// One observer frame build unit scheduled for a tick.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FanoutJob {
    /// Owner/body group key; jobs with the same `group_id` always run sequentially
    /// on one thread in input order.
    pub group_id: u32,
    /// Entity key checked for uniqueness across groups (`0` skips the check).
    pub entity_id: u32,
    /// Snapshot/graph risk classification for this job.
    pub risk: GraphRiskFlags,
}

/// Configuration controlling opt-in parallel observer frame building.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FanoutConfig {
    /// Opt-in flag; when `false`, always executes via [`build_frames_serial`].
    pub parallel_enabled: bool,
    /// Maximum helper threads to spawn alongside the calling thread.
    pub max_helpers: usize,
}

impl Default for FanoutConfig {
    fn default() -> Self {
        Self {
            parallel_enabled: false,
            max_helpers: MAX_FANOUT_HELPERS,
        }
    }
}

/// Reason why a fan-out invocation stayed on the serial baseline path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FallbackReason {
    Disabled,
    InsufficientSafeGroups,
    DuplicateEntityKey,
    SharedMutableOnly,
}

/// Diagnostic counters describing how a fan-out batch executed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct FanoutStats {
    pub used_parallel: bool,
    pub total_jobs: usize,
    pub safe_groups: usize,
    pub serial_fallback_groups: usize,
    pub workers_spawned: usize,
    pub fallback_reason: Option<FallbackReason>,
}

/// Built frames in input job order together with execution metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FanoutOutput<T> {
    pub frames: Vec<T>,
    pub stats: FanoutStats,
}

/// Serial baseline oracle: builds every job in exact input order on the calling thread.
pub(super) fn build_frames_serial<T, F>(jobs: &[FanoutJob], build: F) -> FanoutOutput<T>
where
    F: Fn(usize, &FanoutJob) -> T,
{
    let frames = jobs
        .iter()
        .enumerate()
        .map(|(index, job)| build(index, job))
        .collect();
    FanoutOutput {
        frames,
        stats: FanoutStats {
            used_parallel: false,
            total_jobs: jobs.len(),
            safe_groups: 0,
            serial_fallback_groups: 0,
            workers_spawned: 0,
            fallback_reason: Some(FallbackReason::Disabled),
        },
    }
}

/// Builds observer frames using bounded parallel workers when safe and enabled,
/// or falls back to [`build_frames_serial`] otherwise.
///
/// Output frames are always returned strictly in original `jobs` index order,
/// guaranteeing byte-identical results to the serial baseline.
pub(super) fn build_frames<T, F>(
    config: FanoutConfig,
    jobs: &[FanoutJob],
    build: F,
) -> FanoutOutput<T>
where
    T: Send,
    F: Fn(usize, &FanoutJob) -> T + Sync,
{
    if !config.parallel_enabled {
        return build_frames_serial(jobs, build);
    }
    if jobs.is_empty() {
        return FanoutOutput {
            frames: Vec::new(),
            stats: FanoutStats {
                used_parallel: false,
                total_jobs: 0,
                safe_groups: 0,
                serial_fallback_groups: 0,
                workers_spawned: 0,
                fallback_reason: Some(FallbackReason::InsufficientSafeGroups),
            },
        };
    }
    if !distinct_entities(jobs) {
        let mut out = build_frames_serial(jobs, build);
        out.stats.fallback_reason = Some(FallbackReason::DuplicateEntityKey);
        return out;
    }

    let (safe_groups, late_groups) = partition_groups(jobs);
    let max_helpers = config.max_helpers.min(MAX_FANOUT_HELPERS);
    if safe_groups.len() < MIN_PARALLEL_GROUPS || max_helpers == 0 {
        let reason = if safe_groups.is_empty() {
            FallbackReason::SharedMutableOnly
        } else {
            FallbackReason::InsufficientSafeGroups
        };
        let mut out = build_frames_serial(jobs, build);
        out.stats.safe_groups = safe_groups.len();
        out.stats.serial_fallback_groups = late_groups.len();
        out.stats.fallback_reason = Some(reason);
        return out;
    }

    let helpers = max_helpers.min(safe_groups.len() - 1);
    let next_group = AtomicUsize::new(0);
    let run_worker = || -> Vec<(usize, T)> {
        let mut produced = Vec::new();
        loop {
            let group_index = next_group.fetch_add(1, Ordering::Relaxed);
            let Some(group) = safe_groups.get(group_index) else {
                break;
            };
            for &job_index in group {
                produced.push((job_index, build(job_index, &jobs[job_index])));
            }
        }
        produced
    };

    let mut slots: Vec<Option<T>> = (0..jobs.len()).map(|_| None).collect();
    thread::scope(|scope| {
        let handles: Vec<_> = (0..helpers).map(|_| scope.spawn(run_worker)).collect();
        let main_results = run_worker();
        for (job_index, frame) in main_results {
            slots[job_index] = Some(frame);
        }
        for handle in handles {
            if let Ok(worker_results) = handle.join() {
                for (job_index, frame) in worker_results {
                    slots[job_index] = Some(frame);
                }
            }
        }
    });

    // Execute risky / shared-mutable groups serially after all helper threads join.
    for group in &late_groups {
        for &job_index in group {
            slots[job_index] = Some(build(job_index, &jobs[job_index]));
        }
    }

    let frames: Vec<T> = slots.into_iter().flatten().collect();
    debug_assert_eq!(frames.len(), jobs.len());
    FanoutOutput {
        frames,
        stats: FanoutStats {
            used_parallel: true,
            total_jobs: jobs.len(),
            safe_groups: safe_groups.len(),
            serial_fallback_groups: late_groups.len(),
            workers_spawned: helpers,
            fallback_reason: None,
        },
    }
}

/// Verifies that no two distinct `group_id`s share the same non-zero `entity_id`.
fn distinct_entities(jobs: &[FanoutJob]) -> bool {
    let mut owners: HashMap<u32, u32> = HashMap::new();
    let mut seen_groups: HashSet<(u32, u32)> = HashSet::new();
    for job in jobs {
        if job.entity_id == 0 {
            continue;
        }
        if !seen_groups.insert((job.group_id, job.entity_id)) {
            continue;
        }
        if let Some(&existing_group) = owners.get(&job.entity_id) {
            if existing_group != job.group_id {
                return false;
            }
        } else {
            owners.insert(job.entity_id, job.group_id);
        }
    }
    true
}

/// Groups job indices by `group_id`, preserving input order within each group,
/// and partitions groups into `(safe_groups, late_groups)`.
fn partition_groups(jobs: &[FanoutJob]) -> (Vec<Vec<usize>>, Vec<Vec<usize>>) {
    let mut by_group: HashMap<u32, (bool, Vec<usize>)> = HashMap::new();
    let mut group_order: Vec<u32> = Vec::new();
    for (index, job) in jobs.iter().enumerate() {
        let entry = by_group.entry(job.group_id).or_insert_with(|| {
            group_order.push(job.group_id);
            (false, Vec::new())
        });
        entry.0 |= job.risk.is_risky();
        entry.1.push(index);
    }

    let mut safe_groups = Vec::new();
    let mut late_groups = Vec::new();
    for group_id in group_order {
        if let Some((is_risky, indices)) = by_group.remove(&group_id) {
            if is_risky {
                late_groups.push(indices);
            } else {
                safe_groups.push(indices);
            }
        }
    }
    (safe_groups, late_groups)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn synthetic_frame(index: usize, job: &FanoutJob) -> Vec<u8> {
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&(index as u32).to_le_bytes());
        out.extend_from_slice(&job.group_id.to_le_bytes());
        out.extend_from_slice(&job.entity_id.to_le_bytes());
        let risk_byte = u8::from(job.risk.conditional_sites)
            | (u8::from(job.risk.lazy_output_active) << 1)
            | (u8::from(job.risk.unknown_or_dynamic_state) << 2)
            | (u8::from(job.risk.cross_entity_link) << 3)
            | (u8::from(job.risk.shared_mutable_state) << 4);
        out.push(risk_byte);
        // Deterministic checksum byte so any reordering or corruption fails comparison.
        let checksum = out
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_mul(31).wrapping_add(b));
        out.push(checksum);
        out
    }

    fn multi_viewer_room_jobs() -> Vec<FanoutJob> {
        let mut jobs = Vec::new();
        for viewer in 1..=6u32 {
            for body in 1..=4u32 {
                jobs.push(FanoutJob {
                    group_id: body,
                    entity_id: 100 + body,
                    risk: if body == 3 && viewer == 2 {
                        GraphRiskFlags {
                            conditional_sites: true,
                            ..GraphRiskFlags::default()
                        }
                    } else {
                        GraphRiskFlags::default()
                    },
                });
            }
        }
        jobs
    }

    #[test]
    fn parallel_fanout_matches_serial_baseline_byte_for_byte() {
        let jobs = multi_viewer_room_jobs();
        let serial = build_frames_serial(&jobs, synthetic_frame);
        let parallel = build_frames(
            FanoutConfig {
                parallel_enabled: true,
                max_helpers: MAX_FANOUT_HELPERS,
            },
            &jobs,
            synthetic_frame,
        );

        assert!(parallel.stats.used_parallel);
        assert_eq!(parallel.stats.safe_groups, 3);
        assert_eq!(parallel.stats.serial_fallback_groups, 1);
        assert_eq!(parallel.stats.workers_spawned, 2);
        assert_eq!(parallel.stats.fallback_reason, None);
        assert_eq!(parallel.frames, serial.frames);
    }

    #[test]
    fn disabled_config_uses_serial_baseline() {
        let jobs = multi_viewer_room_jobs();
        let out = build_frames(FanoutConfig::default(), &jobs, synthetic_frame);
        assert!(!out.stats.used_parallel);
        assert_eq!(out.stats.fallback_reason, Some(FallbackReason::Disabled));
        assert_eq!(out.frames.len(), jobs.len());
    }

    #[test]
    fn shared_mutable_graphs_fall_back_to_serial() {
        let jobs = vec![
            FanoutJob {
                group_id: 1,
                entity_id: 11,
                risk: GraphRiskFlags::shared_mutable(),
            },
            FanoutJob {
                group_id: 2,
                entity_id: 12,
                risk: GraphRiskFlags {
                    cross_entity_link: true,
                    ..GraphRiskFlags::default()
                },
            },
        ];
        let serial = build_frames_serial(&jobs, synthetic_frame);
        let out = build_frames(
            FanoutConfig {
                parallel_enabled: true,
                max_helpers: MAX_FANOUT_HELPERS,
            },
            &jobs,
            synthetic_frame,
        );

        assert!(!out.stats.used_parallel);
        assert_eq!(
            out.stats.fallback_reason,
            Some(FallbackReason::SharedMutableOnly)
        );
        assert_eq!(out.frames, serial.frames);
    }

    #[test]
    fn single_safe_group_falls_back_to_serial() {
        let jobs = vec![
            FanoutJob {
                group_id: 1,
                entity_id: 11,
                risk: GraphRiskFlags::default(),
            },
            FanoutJob {
                group_id: 2,
                entity_id: 12,
                risk: GraphRiskFlags::shared_mutable(),
            },
        ];
        let out = build_frames(
            FanoutConfig {
                parallel_enabled: true,
                max_helpers: MAX_FANOUT_HELPERS,
            },
            &jobs,
            synthetic_frame,
        );

        assert!(!out.stats.used_parallel);
        assert_eq!(out.stats.safe_groups, 1);
        assert_eq!(out.stats.serial_fallback_groups, 1);
        assert_eq!(
            out.stats.fallback_reason,
            Some(FallbackReason::InsufficientSafeGroups)
        );
    }

    #[test]
    fn duplicate_entity_key_across_groups_falls_back_to_serial() {
        let jobs = vec![
            FanoutJob {
                group_id: 1,
                entity_id: 77,
                risk: GraphRiskFlags::default(),
            },
            FanoutJob {
                group_id: 2,
                entity_id: 77,
                risk: GraphRiskFlags::default(),
            },
        ];
        let serial = build_frames_serial(&jobs, synthetic_frame);
        let out = build_frames(
            FanoutConfig {
                parallel_enabled: true,
                max_helpers: MAX_FANOUT_HELPERS,
            },
            &jobs,
            synthetic_frame,
        );

        assert!(!out.stats.used_parallel);
        assert_eq!(
            out.stats.fallback_reason,
            Some(FallbackReason::DuplicateEntityKey)
        );
        assert_eq!(out.frames, serial.frames);
    }

    #[test]
    fn jobs_within_same_group_execute_in_input_order() {
        let jobs = vec![
            FanoutJob {
                group_id: 1,
                entity_id: 101,
                risk: GraphRiskFlags::default(),
            },
            FanoutJob {
                group_id: 2,
                entity_id: 102,
                risk: GraphRiskFlags::default(),
            },
            FanoutJob {
                group_id: 1,
                entity_id: 101,
                risk: GraphRiskFlags::default(),
            },
            FanoutJob {
                group_id: 2,
                entity_id: 102,
                risk: GraphRiskFlags::default(),
            },
            FanoutJob {
                group_id: 1,
                entity_id: 101,
                risk: GraphRiskFlags::default(),
            },
        ];
        let seen = Mutex::new(Vec::<(u32, usize)>::new());
        let out = build_frames(
            FanoutConfig {
                parallel_enabled: true,
                max_helpers: 2,
            },
            &jobs,
            |index, job| {
                if let Ok(mut log) = seen.lock() {
                    log.push((job.group_id, index));
                }
                index
            },
        );
        assert!(out.stats.used_parallel);
        assert_eq!(out.frames, vec![0, 1, 2, 3, 4]);

        let log = seen.lock().unwrap_or_else(|p| p.into_inner());
        let group1: Vec<usize> = log
            .iter()
            .filter(|(g, _)| *g == 1)
            .map(|(_, i)| *i)
            .collect();
        let group2: Vec<usize> = log
            .iter()
            .filter(|(g, _)| *g == 2)
            .map(|(_, i)| *i)
            .collect();
        assert_eq!(group1, vec![0, 2, 4]);
        assert_eq!(group2, vec![1, 3]);
    }
}
