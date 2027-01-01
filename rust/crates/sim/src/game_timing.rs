//! Worker-local cumulative timing for opt-in diagnostics.

use std::time::Duration;

use serde::Serialize;

const UPPER_US: [u64; 20] = [
    25, 50, 100, 150, 250, 500, 750, 1_000, 2_000, 4_000, 6_000, 8_000, 12_000, 16_000, 24_000,
    32_000, 48_000, 64_000, 128_000, 256_000,
];

#[derive(Clone, Default, Serialize)]
pub struct DurationBins {
    pub samples: u64,
    pub counts: [u64; UPPER_US.len() + 1],
    max_us: u64,
}

impl DurationBins {
    pub fn record(&mut self, duration: Duration) {
        let micros = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        let bin = UPPER_US.partition_point(|&upper| micros >= upper);
        self.samples = self.samples.saturating_add(1);
        self.counts[bin] = self.counts[bin].saturating_add(1);
        self.max_us = self.max_us.max(micros);
    }
}

/// One resident's cumulative counters, copied only on an explicit diagnostic
/// request. All histograms use the worker's exclusive microsecond boundaries.
/// No payload, connection, account, or per-frame history is retained.
#[derive(Clone, Default, Serialize)]
pub struct RoomTiming {
    /// From dispatch into the resident channel to dequeue (Receive only).
    pub queue_wait_us: DurationBins,
    pub receive_us: DurationBins,
    /// Nonempty input turns only. Depth counts work items, not pose steps.
    pub input_us: DurationBins,
    pub input_steps: u64,
    pub peak_pending_items: usize,
    pub turns_with_backlog: u64,
    /// From the start of the first budget-limited turn to the first empty tail.
    pub recovery_us: DurationBins,
    #[serde(skip)]
    backlog_since: Option<Duration>,
    /// Bots through finish_simulation, excluding input and per-peer delivery.
    pub simulation_us: DurationBins,
    /// One sample per successful peer frame, including selection and transport.
    pub peer_frame_us: DurationBins,
    pub schedule_lateness_us: DurationBins,
    pub missed_ticks: u64,
}

impl RoomTiming {
    pub fn record_input_turn(
        &mut self,
        start: Duration,
        elapsed: Duration,
        pending: usize,
        used: usize,
        backlog: bool,
    ) {
        if pending > 0 {
            self.input_us.record(elapsed);
            self.peak_pending_items = self.peak_pending_items.max(pending);
            self.input_steps = self.input_steps.saturating_add(used as u64);
        }
        if backlog {
            self.turns_with_backlog = self.turns_with_backlog.saturating_add(1);
            self.backlog_since.get_or_insert(start);
        } else if let Some(began) = self.backlog_since.take() {
            self.recovery_us
                .record(start.saturating_sub(began).saturating_add(elapsed));
        }
    }

    pub fn record_schedule(&mut self, lateness: Duration, missed: u64) {
        self.schedule_lateness_us.record(lateness);
        self.missed_ticks = self.missed_ticks.saturating_add(missed);
    }
}

#[derive(Clone, Default, Serialize)]
pub struct InputBudget {
    pub turns: u64,
    pub used: u64,
    pub peer_limit_hits: u64,
    pub turn_limit_hits: u64,
    pub turns_with_backlog: u64,
}

#[derive(Clone, Default, Serialize)]
struct WorkerTurnTiming {
    requests_us: DurationBins,
    receive_us: DurationBins,
    input_us: DurationBins,
    poll_lateness_us: DurationBins,
}

#[derive(Clone, Serialize)]
pub struct WorkerTiming {
    pub bin_upper_exclusive_us: &'static [u64],
    pub tick_duration_us: DurationBins,
    pub schedule_lateness_us: DurationBins,
    pub missed_ticks: u64,
    pub input_budget: InputBudget,
    turn_work: WorkerTurnTiming,
}

impl WorkerTiming {
    pub fn new() -> Self {
        Self {
            bin_upper_exclusive_us: &UPPER_US,
            tick_duration_us: DurationBins::default(),
            schedule_lateness_us: DurationBins::default(),
            missed_ticks: 0,
            input_budget: InputBudget::default(),
            turn_work: WorkerTurnTiming::default(),
        }
    }

    pub fn record_tick(&mut self, duration: Duration, lateness: Duration, missed: u64) {
        self.tick_duration_us.record(duration);
        self.schedule_lateness_us.record(lateness);
        self.missed_ticks = self.missed_ticks.saturating_add(missed);
    }

    #[cfg(test)]
    pub fn record_turn_work(
        &mut self,
        requests: Option<Duration>,
        receive: Option<Duration>,
        input: Option<Duration>,
    ) {
        if let Some(duration) = requests {
            self.turn_work.requests_us.record(duration);
        }
        if let Some(duration) = receive {
            self.turn_work.receive_us.record(duration);
        }
        if let Some(duration) = input {
            self.turn_work.input_us.record(duration);
        }
    }

    #[cfg(test)]
    pub fn record_poll_lateness(&mut self, duration: Duration) {
        if !duration.is_zero() {
            self.turn_work.poll_lateness_us.record(duration);
        }
    }

    pub fn record_input(
        &mut self,
        used: usize,
        peer_limit_hits: u64,
        turn_limit_hit: bool,
        backlog: bool,
    ) {
        if used == 0 && !backlog {
            return;
        }
        let input = &mut self.input_budget;
        input.turns = input.turns.saturating_add(1);
        input.used = input.used.saturating_add(used as u64);
        input.peer_limit_hits = input.peer_limit_hits.saturating_add(peer_limit_hits);
        input.turn_limit_hits = input
            .turn_limit_hits
            .saturating_add(u64::from(turn_limit_hit));
        input.turns_with_backlog = input.turns_with_backlog.saturating_add(u64::from(backlog));
    }
}

impl Default for WorkerTiming {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resident_recovery_covers_a_whole_backlog_and_keeps_fixed_bins() {
        let mut room = RoomTiming::default();
        let us = Duration::from_micros;
        for index in 0..1024 {
            let start = us(index * 1000);
            room.record_input_turn(start, us(5), 33, 16, true);
            room.record_input_turn(start + us(100), us(10), 17, 16, true);
            room.record_input_turn(start + us(200), us(50), 1, 1, false);
            room.record_input_turn(start + us(300), us(50), 0, 0, false);
        }
        assert_eq!(room.input_steps, 33 * 1024);
        assert_eq!(room.turns_with_backlog, 2 * 1024);
        assert_eq!(room.peak_pending_items, 33);
        assert_eq!(room.input_us.samples, 3 * 1024);
        assert_eq!(room.recovery_us.samples, 1024);
        assert_eq!(room.recovery_us.max_us, 250);
        assert_eq!(room.recovery_us.counts[5], 1024);
        assert!(room.backlog_since.is_none());
        assert!(!std::mem::needs_drop::<RoomTiming>());
    }

    #[test]
    fn boundary_samples_enter_the_next_bin_and_the_last_bin_is_open() {
        let mut bins = DurationBins::default();
        for duration in [
            Duration::ZERO,
            Duration::from_nanos(24_999),
            Duration::from_micros(25),
            Duration::from_micros(255_999),
            Duration::from_micros(256_000),
            Duration::MAX,
        ] {
            bins.record(duration);
        }
        assert_eq!(bins.samples, 6);
        assert_eq!(&bins.counts[..2], &[2, 1]);
        assert_eq!(&bins.counts[UPPER_US.len() - 1..], &[1, 2]);
        assert_eq!(bins.counts.into_iter().sum::<u64>(), 6);
        assert_eq!(bins.max_us, u64::MAX);
    }

    #[test]
    fn snapshots_are_cumulative_and_produce_independent_interval_deltas() {
        let mut timing = WorkerTiming::new();
        timing.record_tick(Duration::from_micros(149), Duration::from_micros(400), 0);
        timing.record_input(0, 0, false, false);
        let before = timing.clone();
        timing.record_tick(Duration::from_micros(50), Duration::from_millis(16), 2);
        timing.record_tick(Duration::from_micros(500), Duration::from_millis(1), 0);
        timing.record_turn_work(
            Some(Duration::from_micros(25)),
            None,
            Some(Duration::from_millis(17)),
        );
        timing.record_poll_lateness(Duration::ZERO);
        timing.record_poll_lateness(Duration::from_millis(32));
        timing.record_input(64, 4, true, true);
        timing.record_input(7, 0, false, false);

        assert_eq!(before.input_budget.turns, 0);
        assert_eq!(timing.input_budget.turns - before.input_budget.turns, 2);
        assert_eq!(timing.input_budget.used - before.input_budget.used, 71);
        assert_eq!(timing.input_budget.peer_limit_hits, 4);
        assert_eq!(timing.input_budget.turn_limit_hits, 1);
        assert_eq!(timing.input_budget.turns_with_backlog, 1);
        assert_eq!(timing.missed_ticks - before.missed_ticks, 2);
        assert_eq!(
            timing.tick_duration_us.samples - before.tick_duration_us.samples,
            2
        );
        assert_eq!(
            timing.tick_duration_us.counts[2] - before.tick_duration_us.counts[2],
            1
        );
        assert_eq!(timing.schedule_lateness_us.counts[14], 1);
        assert_eq!(timing.schedule_lateness_us.max_us, 16_000);
        assert_eq!(before.turn_work.requests_us.samples, 0);
        assert_eq!(timing.turn_work.requests_us.counts[1], 1);
        assert_eq!(timing.turn_work.receive_us.samples, 0);
        assert_eq!(timing.turn_work.input_us.counts[14], 1);
        assert_eq!(timing.turn_work.poll_lateness_us.samples, 1);
        assert_eq!(timing.turn_work.poll_lateness_us.counts[16], 1);
    }
}
