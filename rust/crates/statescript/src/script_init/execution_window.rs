//! Ordered observations for a single VM. This is diagnostic information only.
//! Keep the existing distinct-site coverage independent of the recording window.

use std::collections::BTreeMap;

use super::{
    Component, InitFault, Issue, Json, Machine, NodeObservations, Site, UnknownsPolicy, VarKey,
};

/// Authored shape only. Never copy variable values, asset references or message payloads.
#[derive(Debug, Eq, PartialEq)]
pub struct ObservedNode<'a> {
    pub class: &'a str,
    pub client_only: bool,
    pub server_only: bool,
    pub fields: BTreeMap<&'a str, &'static str>,
}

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
    first: FirstDispatches,
}

// Fixed-size first occurrences survive a full sample buffer. They do not
// consume event slots and cannot make an incomplete sequence complete.
#[derive(Clone, Debug, Default)]
struct FirstDispatches {
    diagnostic: Option<Site>,
    client_skip: Option<Site>,
    forward: Option<Site>,
    unsupported: Option<(Site, UnknownsPolicy)>,
    budget_stop: Option<(Site, &'static str)>,
}

impl ExecutionWindow {
    pub fn complete(&self) -> Option<&[ExecutionSample]> {
        (!self.incomplete).then_some(&self.samples)
    }

    pub fn recorded_prefix(&self) -> &[ExecutionSample] {
        &self.samples
    }

    pub fn first_diagnostic(&self) -> Option<Site> {
        self.first.diagnostic
    }

    pub fn first_client_skip(&self) -> Option<Site> {
        self.first.client_skip
    }

    /// An explicit forward was attempted. Its destination may still fail.
    pub fn first_declared_forward(&self) -> Option<Site> {
        self.first.forward
    }

    /// Unknown actions may continue under Tolerate. This never counts as an
    /// authored forward, nor does a visit alone imply missing semantics.
    pub fn first_unsupported_action(&self) -> Option<(Site, UnknownsPolicy)> {
        self.first.unsupported
    }

    /// Innermost action dispatch that returned a work or plug-depth fault.
    /// Faults outside a dispatch are not attributed to the last visited node.
    pub fn first_dispatch_limit(&self) -> Option<(Site, &'static str)> {
        self.first.budget_stop
    }
}

impl Component {
    /// Resolve a site from this component's window against its original graph,
    /// even if the instance has since retired or the VM has halted.
    pub fn describe_observed_node(&self, site: Site) -> Option<ObservedNode<'_>> {
        let node = self.graphs.graph(site.graph)?.node(site.node?)?;
        let fields = node
            .fields
            .as_object()?
            .iter()
            .map(|(key, value)| {
                let kind = match value {
                    Json::Null => "null",
                    Json::Bool(_) => "bool",
                    Json::Number(_) => "number",
                    Json::String(_) => "string",
                    Json::Array(_) => "array",
                    Json::Object(_) => "object",
                };
                (key.as_str(), kind)
            })
            .collect();
        Some(ObservedNode {
            class: &node.class,
            client_only: !node.runs_on_server(),
            server_only: node.server_only,
            fields,
        })
    }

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
            first: FirstDispatches::default(),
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
    pub(super) fn observe_declared_forward(&mut self, site: Site) {
        if let Some(window) = self.snapshot.node_observations.window.as_mut() {
            window.first.forward.get_or_insert(site);
        }
    }

    pub(super) fn observe_dispatch_issue(
        &mut self,
        site: Site,
        issue: &Issue,
        handling: UnknownsPolicy,
    ) {
        if !matches!(issue, Issue::UnsupportedAction(_)) {
            return;
        }
        if let Some(window) = self.snapshot.node_observations.window.as_mut() {
            window.first.unsupported.get_or_insert((site, handling));
        }
    }

    pub(super) fn observe_dispatch_fault(&mut self, site: Site, fault: &InitFault) {
        let operation = match fault {
            InitFault::WorkBudget { operation, .. } => *operation,
            InitFault::PlugDepth => "plug depth",
            _ => return,
        };
        if let Some(window) = self.snapshot.node_observations.window.as_mut() {
            window.first.budget_stop.get_or_insert((site, operation));
        }
    }

    #[inline]
    pub(super) fn observe_execution(&mut self, event: ExecutionEvent) {
        let Some(window) = self.snapshot.node_observations.window.as_mut() else {
            return;
        };
        match event {
            ExecutionEvent::Diagnostic(site) => {
                window.first.diagnostic.get_or_insert(site);
            }
            ExecutionEvent::Target {
                site,
                client_only: true,
            } => {
                window.first.client_skip.get_or_insert(site);
            }
            _ => {}
        }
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
