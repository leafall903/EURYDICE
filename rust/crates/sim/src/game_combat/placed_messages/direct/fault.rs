//! The VM host returns a boolean for sends. Preserve the first enqueue failure
//! until the caller can return an InitFault, including when that caller fails too.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Recipient {
    pub(super) wire: u32,
    pub(super) actor: Entity,
}

impl Recipient {
    pub(super) fn report_binding(self, from: u32, error: &dyn std::fmt::Display) {
        orpheus_core::log_warn!(
            "placement",
            "ENTITY phase=bind receiver={:08X} actor={} generation={} sender={from:08X} recovery=reject_mount error={error}",
            self.wire,
            self.actor.index(),
            self.actor.generation()
        );
    }

    fn team(self, world: &World) -> Option<i8> {
        world
            .get_resource::<RoomPlacementTeams>()?
            .0
            .get(&self.wire)
            .copied()
    }
}

#[derive(Default)]
pub(in crate::game_combat::placed_messages) struct Faults {
    pending: Option<(Recipient, u32, InitFault)>,
    peer_sends: u64,
    first: Option<Report>,
}

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Startup,
    Advance,
    Enqueue { sender: u32 },
}

#[derive(Debug, PartialEq, Eq)]
struct Report {
    frame: u32,
    recipient: Recipient,
    phase: Phase,
    writes: Option<Writes>,
}

#[derive(Debug, PartialEq, Eq)]
struct Writes {
    // On enqueue failure this is the running sender, not the failed recipient.
    by: Recipient,
    team_before: Option<i8>,
    team_after: Option<i8>,
    peer_sends: u64,
    mode_sends: usize,
}

impl Report {
    fn recovery(&self) -> &'static str {
        if self.frame == 0 {
            return "reject_mount";
        }
        // The peer VM owns accepted events. Team state is keyed by wire and
        // may also be read by a specialized attachment on this placement.
        // A quiet activation still leaves ownership and retirement unproven.
        match &self.writes {
            Some(w) if w.peer_sends > 0 || w.mode_sends > 0 => "published",
            Some(w) if w.team_before != w.team_after => "shared_team_changed",
            _ => "unproven",
        }
    }
}

impl Faults {
    pub(super) fn sent(&mut self) {
        self.peer_sends = self.peer_sends.wrapping_add(1);
    }

    pub(in crate::game_combat::placed_messages) fn peer_sends(&self) -> u64 {
        self.peer_sends
    }

    pub(in crate::game_combat::placed_messages) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn defer(&mut self, to: Recipient, sender: u32, error: InitFault) {
        self.pending.get_or_insert((to, sender, error));
    }

    fn record(&mut self, report: Report, error: InitFault) -> InitFault {
        if self.first.is_none() {
            orpheus_core::log_warn!(
                "placement",
                "ENTITY frame={} phase={:?} receiver={:08X} actor={} generation={} writes={:?} recovery={} error={error}",
                report.frame,
                report.phase,
                report.recipient.wire,
                report.recipient.actor.index(),
                report.recipient.actor.generation(),
                report.writes,
                report.recovery()
            );
            self.first = Some(report);
        }
        error
    }

    // Publications from the mode can fail outside a direct activation. In
    // this case the receiver frame is the first frame observing the failure.
    pub(in crate::game_combat::placed_messages) fn take_inbound(
        &mut self,
        frame: u32,
    ) -> Option<InitFault> {
        let (recipient, sender, error) = self.pending.take()?;
        Some(self.record(
            Report {
                frame,
                recipient,
                phase: Phase::Enqueue { sender },
                writes: None,
            },
            error,
        ))
    }
}

pub(super) struct Attempt {
    by: Recipient,
    frame: u32,
    team_before: Option<i8>,
    peer_sends: u64,
    mode_sends: usize,
}

fn mode_inbox(world: &World) -> usize {
    world
        .get_resource::<RoomStartupScripts>()
        .map_or(0, |r| r.mode_inbox.len())
}

impl Attempt {
    pub(super) fn begin(world: &World, by: Recipient, frame: u32) -> Self {
        Self {
            by,
            frame,
            team_before: by.team(world),
            peer_sends: world.resource::<Receivers>().direct_faults.peer_sends,
            mode_sends: mode_inbox(world),
        }
    }

    pub(super) fn finish<T>(
        self,
        world: &mut World,
        result: Result<T, InitFault>,
    ) -> Result<T, InitFault> {
        let pending = world
            .resource_mut::<Receivers>()
            .direct_faults
            .pending
            .take();
        let (recipient, phase, fault, secondary) = match (pending, result) {
            (None, Ok(value)) => return Ok(value),
            (Some((to, sender, fault)), result) => {
                (to, Phase::Enqueue { sender }, fault, result.err())
            }
            (None, Err(fault)) => {
                let phase = if self.frame == 0 {
                    Phase::Startup
                } else {
                    Phase::Advance
                };
                (self.by, phase, fault, None)
            }
        };
        let writes = Writes {
            by: self.by,
            team_before: self.team_before,
            team_after: self.by.team(world),
            peer_sends: world
                .resource::<Receivers>()
                .direct_faults
                .peer_sends
                .wrapping_sub(self.peer_sends),
            mode_sends: mode_inbox(world).saturating_sub(self.mode_sends),
        };
        let report = Report {
            frame: self.frame,
            recipient,
            phase,
            writes: Some(writes),
        };
        let first = world
            .resource_mut::<Receivers>()
            .direct_faults
            .record(report, fault);
        if let Some(secondary) = secondary {
            orpheus_core::log_warn!(
                "placement",
                "ENTITY sender={:08X} also failed after enqueue: {secondary}",
                self.by.wire
            );
        }
        Err(first)
    }
}

#[cfg(test)]
mod tests;
