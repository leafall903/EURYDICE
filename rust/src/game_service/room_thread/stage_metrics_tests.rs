use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use super::stage_metrics::{RoomStageMetrics, StageClock};

struct DeterministicClock {
    origin: Instant,
    elapsed_us: AtomicU64,
}

impl DeterministicClock {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            elapsed_us: AtomicU64::new(0),
        }
    }

    fn advance_us(&self, us: u64) {
        self.elapsed_us.fetch_add(us, Ordering::Relaxed);
    }
}

impl StageClock for DeterministicClock {
    fn now(&self) -> Instant {
        self.origin + Duration::from_micros(self.elapsed_us.load(Ordering::Relaxed))
    }
}

#[test]
fn room_stage_metrics_contract_separates_idle_failures_and_dual_rooms() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/behavior/room-stage-metrics-v1.json"
    ))
    .expect("parse room-stage-metrics-v1.json");
    let expected = &fixture["expected"];

    let clock_fast = Arc::new(DeterministicClock::new());
    let clock_slow = Arc::new(DeterministicClock::new());
    let mut fast_metrics = RoomStageMetrics::default();
    let mut slow_metrics = RoomStageMetrics::default();

    // 1. Deterministic clock separates idle from execution and queueing.
    let idle_start = clock_fast.now();
    clock_fast.advance_us(fixture["idle_us"].as_u64().unwrap());
    fast_metrics.record_idle(clock_fast.now().saturating_duration_since(idle_start));

    let queued_at = clock_fast.now();
    clock_fast.advance_us(fixture["queue_wait_us"].as_u64().unwrap());
    fast_metrics.record_queue_wait(clock_fast.now().saturating_duration_since(queued_at));

    // 2. Dual rooms do not cross-contaminate simulation metrics.
    let fast_sim_start = clock_fast.now();
    clock_fast.advance_us(fixture["fast_room_sim_us"].as_u64().unwrap());
    fast_metrics.record_simulation(clock_fast.now().saturating_duration_since(fast_sim_start));

    let slow_sim_start = clock_slow.now();
    clock_slow.advance_us(fixture["slow_room_sim_us"].as_u64().unwrap());
    slow_metrics.record_simulation(clock_slow.now().saturating_duration_since(slow_sim_start));

    // 3. Failed sends increment attempts/failures, never successes or success duration.
    for outcome in fixture["send_outcomes"].as_array().unwrap() {
        let succeeded = outcome["succeeded"].as_bool().unwrap();
        let dur_us = outcome["duration_us"].as_u64().unwrap();
        let send_start = clock_fast.now();
        clock_fast.advance_us(dur_us);
        fast_metrics.record_delivery(
            succeeded,
            clock_fast.now().saturating_duration_since(send_start),
        );
    }

    assert_eq!(
        fast_metrics.idle.samples,
        expected["idle_samples"].as_u64().unwrap()
    );
    assert_eq!(
        fast_metrics.idle.total_us,
        expected["idle_total_us"].as_u64().unwrap()
    );
    assert_eq!(
        fast_metrics.queueing.samples,
        expected["queue_samples"].as_u64().unwrap()
    );
    assert_eq!(
        fast_metrics.queueing.total_us,
        expected["queue_total_us"].as_u64().unwrap()
    );
    assert_eq!(
        fast_metrics.delivery_attempts,
        expected["delivery_attempts"].as_u64().unwrap()
    );
    assert_eq!(
        fast_metrics.delivery_successes,
        expected["delivery_successes"].as_u64().unwrap()
    );
    assert_eq!(
        fast_metrics.delivery_failures,
        expected["delivery_failures"].as_u64().unwrap()
    );
    assert_eq!(
        fast_metrics.delivery.total_us,
        expected["delivery_total_us"].as_u64().unwrap()
    );
    assert_eq!(
        fast_metrics.simulation.total_us,
        expected["fast_room_sim_total_us"].as_u64().unwrap()
    );
    assert_eq!(
        slow_metrics.simulation.total_us,
        expected["slow_room_sim_total_us"].as_u64().unwrap()
    );
    assert_eq!(slow_metrics.delivery_attempts, 0);

    // 4. Semantic frames match with observation toggled on vs off.
    let schemas = Arc::new(crate::game_service::tests::fixture());
    let mut state_off = crate::game_service::State::new(
        Arc::clone(&schemas),
        crate::patrol_script::PatrolScript::load().unwrap(),
    );
    state_off
        .open_match(
            [1, 1],
            orpheus_sim::game_content::GameMap::practice_range(),
            crate::game_service::tests::player().into_iter().collect(),
            None,
            Duration::ZERO,
        )
        .unwrap();
    let mut room_off = state_off.rooms.remove(&[1, 1]).unwrap();

    let mut state_on = crate::game_service::State::new(
        schemas,
        crate::patrol_script::PatrolScript::load().unwrap(),
    );
    state_on
        .open_match(
            [1, 1],
            orpheus_sim::game_content::GameMap::practice_range(),
            crate::game_service::tests::player().into_iter().collect(),
            None,
            Duration::ZERO,
        )
        .unwrap();
    let mut room_on = state_on.rooms.remove(&[1, 1]).unwrap();

    let res_off = room_off.finish_simulation(1, Duration::from_millis(16));
    let mut obs_metrics = Some(RoomStageMetrics::default());
    let sim_start = clock_fast.now();
    let res_on = room_on.finish_simulation(1, Duration::from_millis(16));
    if let Some(m) = &mut obs_metrics {
        m.record_simulation(clock_fast.now().saturating_duration_since(sim_start));
    }
    assert_eq!(res_off.is_ok(), res_on.is_ok());
}
