//! Per-resident measurements. Histograms live on the owning thread, with no
//! extra worker lock or retained event stream. Only pressure reports are pushed.

use super::*;

impl ResidentRoom {
    pub(super) fn dispatch_receive(
        &mut self,
        received: Received,
        now: Duration,
        queued_at: Option<Instant>,
    ) {
        let dequeued = queued_at.map(|_| Instant::now());
        self.handle_receive(received, now);
        if let (Some(timing), Some(queued), Some(start)) = (&mut self.timing, queued_at, dequeued) {
            timing
                .queue_wait_us
                .record(start.saturating_duration_since(queued));
            timing.receive_us.record(start.elapsed());
        }
    }

    // Retirement or a world reset can drop the tail between two turns. Close
    // that episode on the first empty observation, even without an input step.
    pub(super) fn observe_input_depth(&mut self, now: Duration) -> usize {
        let Some(timing) = &mut self.timing else {
            return 0;
        };
        let depth = self
            .room
            .members
            .values()
            .filter_map(|member| member.peer.as_ref())
            .map(|peer| peer.world.pending_input_items())
            .sum();
        if depth == 0 {
            timing.record_input_turn(now, Duration::ZERO, 0, 0, false);
        }
        depth
    }

    pub(super) fn scheduled_tick(&mut self, now: Duration, lateness: Duration, missed: u64) {
        // Keep the worker's existing active-world sampling rule. The room also
        // records stalls during loading and drain, including its first tick.
        let sample = self.tables.timing.is_some() && !self.clock.draining() && self.world_started();
        let began = sample.then(Instant::now);
        self.tick(now, missed);
        if let (Some(timing_lock), Some(began)) = (&self.tables.timing, began) {
            if let Ok(mut timing) = timing_lock.lock() {
                timing.record_tick(began.elapsed(), lateness, missed);
            }
        }
        let Some(timing) = &mut self.timing else {
            return;
        };
        timing.record_schedule(lateness, missed);
        if missed > 0
            && self
                .last_pressure_report
                .is_none_or(|last| now.saturating_sub(last) >= Duration::from_secs(1))
        {
            self.last_pressure_report = Some(now);
            orpheus_core::log_debug!(
                "room",
                "match={:016x}{:016x} tick={} late_us={} missed={} missed_total={} peak_pending_items={} backlog_turns={}",
                self.id[0],
                self.id[1],
                self.clock.frame(),
                lateness.as_micros(),
                missed,
                timing.missed_ticks,
                timing.peak_pending_items,
                timing.turns_with_backlog
            );
        }
    }
}
