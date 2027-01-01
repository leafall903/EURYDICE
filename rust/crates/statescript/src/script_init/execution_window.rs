//! Ordered observations for a single VM. This is diagnostic information only.
//! Keep the existing distinct-site coverage independent of the recording window.

use super::{Component, Machine, NodeObservations, Site, VarKey};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionEvent {
    /// A target inspected by the VM. Visiting a site does not imply success.
    Target {
        site: Site,
        client_only: bool,
    },
    /// A receiver with validated bindings, before applying its outputs.
    Receiver {
        site: Site,
        sender: Option<u32>,
    },
    /// A change to a base variable. Values and arbitrary payloads stay private.
    Changed {
        instance: Option<u16>,
        variable: u32,
    },
    Diagnostic(Site),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExecutionSample {
    pub entity: u32,
    pub frame: u32,
    pub now_ms: u64,
    pub event: ExecutionEvent,
}

/// A full buffer remains valid until a further event arrives. Never compare
/// prefixes as complete evidence after an overflow or a halted evaluation.
#[derive(Clone, Debug)]
pub struct ExecutionWindow {
    limit: usize,
    samples: Vec<ExecutionSample>,
    incomplete: bool,
}

impl ExecutionWindow {
    pub fn complete(&self) -> Option<&[ExecutionSample]> {
        (!self.incomplete).then_some(&self.samples)
    }

    pub fn recorded_prefix(&self) -> &[ExecutionSample] {
        &self.samples
    }
}

impl Component {
    /// Arm one component for subsequent work, without resetting site coverage.
    /// A second request cannot replace evidence that has yet to be collected.
    pub fn begin_execution_window(&mut self, limit: usize) -> bool {
        let observations = &mut self.machine.snapshot.node_observations;
        if self.halted
            || observations.window.is_some()
            || !(1..=NodeObservations::SITE_LIMIT).contains(&limit)
        {
            return false;
        }
        observations.window = Some(Box::new(ExecutionWindow {
            limit,
            samples: Vec::new(),
            incomplete: false,
        }));
        true
    }

    pub fn take_execution_window(&mut self) -> Option<ExecutionWindow> {
        let mut window = self.machine.snapshot.node_observations.window.take()?;
        window.incomplete |= self.halted;
        Some(*window)
    }
}

impl Machine {
    #[inline]
    pub(super) fn observe_execution(&mut self, event: ExecutionEvent) {
        let Some(window) = self.snapshot.node_observations.window.as_mut() else {
            return;
        };
        if window.samples.len() == window.limit {
            window.incomplete = true;
            return;
        }
        window.samples.push(ExecutionSample {
            entity: self.snapshot.entity,
            frame: self.frame,
            now_ms: self.now_ms,
            event,
        });
    }

    pub(super) fn observe_changed_variable(&mut self, key: VarKey) {
        let (instance, variable) = match key {
            VarKey::Entity(id) => (None, id),
            VarKey::Instance(owner, id) => (Some(owner), id),
        };
        self.observe_execution(ExecutionEvent::Changed { instance, variable });
    }
}
