//! StateScript observation sampling and callback lifecycle.

use std::sync::Arc;

use serde_json::Value as Json;

use crate::{script_expr, script_graph::Node, script_wire::Value};

use super::super::{
    machine::{Event, ObservationInput, ObservedSample, StateKey, UnavailableSample},
    shapes::{configured, field, same, source_key, stored},
    types::{InitFault, Issue, StateKind},
    world::Site,
};
use super::Vm;

pub(in crate::script_init) enum ObservationResult {
    Value(Value),
    Unavailable,
    Invalid,
}

impl<'graph, 'world, 'machine> Vm<'graph, 'world, 'machine> {
    #[inline]
    pub(in crate::script_init) fn observed_server_path(&mut self, id: u16, node: &Node) -> bool {
        self.observe_path(id, node, true)
    }

    /// A plug checks permission before routing. An admitted action or queued
    /// begin will pass through its own dispatch gate later, possibly never.
    #[inline]
    pub(super) fn observed_route_path(&mut self, id: u16, node: &Node) -> bool {
        self.observe_path(id, node, false)
    }

    #[inline]
    #[cfg_attr(
        not(feature = "node-observations"),
        allow(
            clippy::needless_pass_by_ref_mut,
            reason = "Inspector builds record the target"
        )
    )]
    fn observe_path(&mut self, id: u16, node: &Node, _dispatch: bool) -> bool {
        #[cfg(feature = "node-observations")]
        let site = self.site(id, node);
        if self
            .machine
            .node_scopes
            .get(&id)
            .is_some_and(|nodes| !nodes.contains(&node.pos))
        {
            #[cfg(feature = "node-observations")]
            self.machine
                .snapshot
                .node_observations
                .record_scope_skip(site);
            return false;
        }
        let runs_on_server = node.runs_on_server();
        #[cfg(feature = "node-observations")]
        {
            if self.machine.snapshot.node_observations.window.is_some() {
                self.machine
                    .observe_execution(crate::script_init::ExecutionEvent::Target {
                        site,
                        client_only: !runs_on_server,
                    });
            }
            let observations = &mut self.machine.snapshot.node_observations;
            observations.record(site.graph, node.pos, !runs_on_server);
            if !runs_on_server {
                observations.record_client_skip(site);
            } else if _dispatch {
                observations.record_entry(site);
            }
        }
        runs_on_server
    }

    /// Joins and inline state inputs are handled directly in route_link.
    #[cfg(feature = "node-observations")]
    pub(super) fn observe_inline_entry(&mut self, id: u16, node: &Node) {
        let site = self.site(id, node);
        self.machine.snapshot.node_observations.record_entry(site);
    }

    pub(in crate::script_init) fn sample_observed_value(
        &mut self,
        key: StateKey,
    ) -> Result<bool, InitFault> {
        let id = key.instance;
        let frame = self.machine.frame;
        let Some(node) = self.graph(id).state(usize::from(key.raw)) else {
            return Ok(false);
        };
        let Some(state) = self
            .state_mut(key)
            .filter(|state| state.active && !state.ending)
        else {
            return Ok(false);
        };
        let activation = state.activation;
        state.kind = StateKind::Observe {
            sampled_frame: frame,
        };
        let site = self.site(id, node);
        let value = match self.observation_result(site, field(&node.fields, "value")) {
            ObservationResult::Value(value) => value,
            ObservationResult::Unavailable => {
                let has_hook = node
                    .field("on_unavailable")
                    .is_some_and(|plug| !plug.is_null());
                if has_hook
                    && self.state(key).is_some_and(|state| {
                        state.active && !state.ending && state.activation == activation
                    })
                {
                    self.post(
                        id,
                        Event::ObserveSample {
                            raw: key.raw,
                            activation,
                            frame,
                            available: false,
                        },
                    )?;
                    return Ok(true);
                }
                return Ok(false);
            }
            ObservationResult::Invalid => return Ok(false),
        };
        let Some(state) = self
            .state_mut(key)
            .filter(|state| state.active && !state.ending && state.activation == activation)
        else {
            return Ok(false);
        };
        let changed = state.watch_seen.as_ref() != Some(&value);
        let on_sample = node.field("on_sample").is_some_and(|plug| !plug.is_null());
        if !changed && !on_sample {
            return Ok(false);
        }
        let target = match script_expr::lvalue(field(&node.fields, "output")) {
            Ok(Some(target)) => target,
            Ok(None) => {
                self.report(
                    self.site(id, node),
                    Issue::UnsupportedField("observe output"),
                );
                return Ok(false);
            }
            Err(error) => {
                self.report(self.site(id, node), Issue::Expression(error));
                return Ok(false);
            }
        };
        state.watch_seen = Some(value.clone());
        let output = source_key(id, target);
        self.write(output, value)?;
        if changed
            && configured(node, "on_change")
            && self.is_current_observation(key, activation, frame)
        {
            self.run_observation_callback(
                ObservedSample {
                    source: key,
                    activation,
                    frame,
                    input: Some((output, self.machine.value(output, None))),
                },
                node,
                "on_change",
            )?;
        }
        if !self
            .state(key)
            .is_some_and(|state| state.active && !state.ending && state.activation == activation)
        {
            return Ok(false);
        }
        if on_sample {
            self.post(
                id,
                Event::ObserveSample {
                    raw: key.raw,
                    activation,
                    frame,
                    available: true,
                },
            )?;
            return Ok(true);
        }
        self.try_complete(key, node, 0)?;
        Ok(false)
    }

    pub(in crate::script_init) fn deliver_observed_sample(
        &mut self,
        key: StateKey,
        activation: u16,
        frame: u32,
        available: bool,
    ) -> Result<(), InitFault> {
        if !self.is_current_observation(key, activation, frame) {
            return Ok(());
        }
        let activation_is_live = |vm: &Self| {
            vm.state(key).is_some_and(|state| {
                state.active && !state.ending && state.activation == activation
            })
        };
        let Some(node) = self.graph(key.instance).state(usize::from(key.raw)) else {
            return Ok(());
        };
        if available {
            let Some(sample) = self.state(key).and_then(|state| state.watch_seen.clone()) else {
                return Ok(());
            };
            let Ok(Some(output)) = script_expr::lvalue(field(&node.fields, "output")) else {
                return Ok(());
            };
            let output = source_key(key.instance, output);
            // Other ticks and earlier plugs may have reused the output before
            // this callback reached the queue. Publish the sample through the
            // ordinary write path so existing bindings keep their priority.
            let mut visible = same(&self.machine.value(output, None), &sample);
            if !visible && !same(&stored(&self.machine.snapshot, output), &sample) {
                self.write(output, sample.clone())?;
                if !activation_is_live(self) {
                    return Ok(());
                }
                visible = same(&self.machine.value(output, None), &sample);
            }
            if visible {
                self.run_observation_callback(
                    ObservedSample {
                        source: key,
                        activation,
                        frame,
                        input: Some((output, sample)),
                    },
                    node,
                    "on_sample",
                )?;
            } else {
                self.report(self.site(key.instance, node), Issue::ObservationUnavailable);
            }
        } else {
            self.run_observation_callback(
                ObservedSample {
                    source: key,
                    activation,
                    frame,
                    input: None,
                },
                node,
                "on_unavailable",
            )?;
        }
        if activation_is_live(self) {
            self.try_complete(key, node, 0)?;
        }
        Ok(())
    }

    pub(in crate::script_init) fn is_current_observation(
        &self,
        source: StateKey,
        activation: u16,
        frame: u32,
    ) -> bool {
        frame == self.machine.frame
            && self.state(source).is_some_and(|state| {
                state.active
                    && !state.ending
                    && state.activation == activation
                    && state.kind
                        == StateKind::Observe {
                            sampled_frame: frame,
                        }
            })
    }

    pub(in crate::script_init) fn run_observation_callback(
        &mut self,
        sample: ObservedSample,
        node: &Node,
        path: &str,
    ) -> Result<(), InitFault> {
        let source = sample.source;
        self.with_observation_input(
            Some(ObservationInput {
                sample: Arc::new(sample),
                on_unavailable: UnavailableSample::CancelStart,
            }),
            |vm| {
                vm.follow(source.instance, node, path, Some(source), 0)
                    .map(|_| ())
            },
        )
    }

    pub(in crate::script_init) fn with_observation_input(
        &mut self,
        input: Option<ObservationInput>,
        run: impl FnOnce(&mut Self) -> Result<(), InitFault>,
    ) -> Result<(), InitFault> {
        let previous = std::mem::replace(&mut self.observed_input, input);
        let result = run(self);
        self.observed_input = previous;
        result
    }

    pub(in crate::script_init) fn resume_observed(
        &mut self,
        input: ObservationInput,
        run: impl FnOnce(&mut Self) -> Result<(), InitFault>,
    ) -> Result<(), InitFault> {
        if self.observation_input_available(&input.sample) {
            self.with_observation_input(Some(input), run)
        } else if input.on_unavailable == UnavailableSample::ReadCurrent {
            self.with_observation_input(None, run)
        } else {
            Ok(())
        }
    }

    pub(in crate::script_init) fn observation_input_available(
        &mut self,
        sample: &ObservedSample,
    ) -> bool {
        if !self.is_current_observation(sample.source, sample.activation, sample.frame) {
            return false;
        }
        if sample.input.as_ref().is_some_and(|(output, value)| {
            self.machine
                .links
                .get(output)
                .is_some_and(|entries| !entries.is_empty())
                && !same(&self.machine.value(*output, None), value)
        }) {
            let source = sample.source;
            if let Some(node) = self.graph(source.instance).state(usize::from(source.raw)) {
                self.report(
                    self.site(source.instance, node),
                    Issue::ObservationUnavailable,
                );
            }
            return false;
        }
        true
    }

    pub(in crate::script_init) fn observation_value(
        &mut self,
        site: Site,
        value: &Json,
    ) -> Option<Value> {
        match self.observation_result(site, value) {
            ObservationResult::Value(value) => Some(value),
            ObservationResult::Unavailable | ObservationResult::Invalid => None,
        }
    }

    pub(in crate::script_init) fn observation_result(
        &mut self,
        site: Site,
        value: &Json,
    ) -> ObservationResult {
        match self.evaluate_with_context(site, value, None, Value::Null, false) {
            Ok(value) => ObservationResult::Value(value),
            Err(
                script_expr::EvalError::UnavailableEntityPosition(_)
                | script_expr::EvalError::UnavailableEntityDirection(_)
                | script_expr::EvalError::UnavailableBodyEyePosition(_)
                | script_expr::EvalError::UnavailableBodyBone { .. }
                | script_expr::EvalError::UnavailableEntityVariable { .. }
                | script_expr::EvalError::UnavailableSpatialCandidates
                | script_expr::EvalError::UnavailableSpatialVisibility
                | script_expr::EvalError::UnavailableSpatialRayCast
                | script_expr::EvalError::UnavailableRoomEntityFacts,
            ) => {
                // A later sample can succeed as the scene updates.
                self.report(site, Issue::ObservationUnavailable);
                ObservationResult::Unavailable
            }
            Err(error) => {
                self.report(site, Issue::Expression(error));
                ObservationResult::Invalid
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, sync::Arc};

    use serde_json::{Value as Json, json};

    use crate::{
        script_init::{
            Component, EmptyWorld, MAX_INIT_WORK, Root, Snapshot,
            machine::Event,
            tests::{graph, node, plug, store, var},
        },
        script_wire::{Value, Variables},
    };

    fn fixture() -> Json {
        serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../fixtures/behavior/node-observation-reasons-v1.json"
        )))
        .unwrap()
    }

    fn listener(case: &Json) -> Component {
        let input = &case["input"];
        let id = input["graph"].as_u64().unwrap() as u32;
        let scope: Arc<BTreeSet<u16>> =
            Arc::new(serde_json::from_value(input["scope"].clone()).unwrap());
        let positions: Vec<u16> = serde_json::from_value(input["outputs"].clone()).unwrap();
        let links = positions
            .into_iter()
            .map(|pos| (pos, "m_inPlug"))
            .collect::<Vec<_>>();
        let write = |pos, key| {
            node(
                pos,
                "STUStatescriptActionSetVar",
                None,
                json!({"m_out_Var":var(key,true), "m_value":true}),
            )
        };
        let effect = |pos, remote: i32| {
            let mut action = node(
                pos,
                "STUStatescriptActionEffect",
                None,
                json!({"m_BF5B22B7":[input["sync"]]}),
            );
            action["remote"] = json!(remote);
            action
        };
        let mut nodes = vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug":plug(&links,&[])}),
            ),
            write(1, 31),
            write(2, 32),
            write(3, 33),
            effect(4, 0),
            node(5, "UnknownAction", None, json!({})),
            effect(6, 1),
            write(7, 37),
            node(8, "OtherUnknownAction", None, json!({})),
            write(9, 39),
        ];
        nodes[2]["client_only"] = json!(true);
        nodes[3]["server_only"] = json!(true);
        nodes[9]["client_only"] = json!(true);
        let mut g = graph(id, nodes, json!([]), json!([0]));
        g["remote"] = json!([4, 6]);
        let graphs = store(vec![g]);
        assert_eq!(
            json!(graphs.graph(id).unwrap().nodes.len()),
            case["expected"]["static_nodes"]
        );
        let component = Component::start(
            Arc::new(graphs),
            input["entity"].as_u64().unwrap() as u32,
            Variables::new(),
            vec![
                Root::scoped(1, id, Arc::clone(&scope)).into_listener(),
                Root::scoped(2, id, scope).into_listener(),
            ],
            0,
            &mut EmptyWorld,
            MAX_INIT_WORK,
        )
        .unwrap();
        assert_eq!(
            json!(component.snapshot().unwrap().instances.len()),
            case["expected"]["mounted_instances"]
        );
        component
    }

    fn dispatch(vm: &mut Component, instance: u16) {
        vm.machine
            .queues
            .push(instance, 0, Event::Entry(0))
            .unwrap();
        vm.run_now(&mut EmptyWorld).unwrap();
    }

    #[cfg(feature = "node-observations")]
    #[test]
    fn fusion_t05_case_1_separates_scope_side_dispatch_and_first_diagnostic() {
        use crate::script_init::{ExecutionEvent, Site};

        let case = fixture();
        let expected = &case["expected"];
        let mut vm = listener(&case);
        assert!(
            vm.snapshot()
                .unwrap()
                .node_observations()
                .unwrap()
                .entries()
                .next()
                .is_none()
        );
        assert!(vm.begin_execution_window(64));
        dispatch(&mut vm, 1);
        let window = vm.take_execution_window().unwrap();
        let observations = vm.snapshot().unwrap().node_observations().unwrap();
        assert!(!observations.counts_truncated());
        let mut seen = BTreeSet::new();
        let mut rows = |(site, count): (Site, u64)| {
            assert_eq!(json!(site.entity), case["input"]["entity"]);
            assert_eq!(json!(site.graph), case["input"]["graph"]);
            assert_eq!(site.instance, 1);
            let pos = site.node.unwrap();
            seen.insert(pos);
            (pos, count)
        };
        let actual = json!({
            "outside_scope":observations.outside_scope().map(&mut rows).collect::<Vec<_>>(),
            "client_skips":observations.client_skips().map(&mut rows).collect::<Vec<_>>(),
            "entries":observations.entries().map(&mut rows).collect::<Vec<_>>(),
            "diagnostics":observations.diagnostics().map(&mut rows).collect::<Vec<_>>(),
            "first_diagnostic":observations.first_diagnostic().unwrap().node
        });
        let matches = |reference: &Json| {
            actual
                .as_object()
                .unwrap()
                .iter()
                .all(|(key, value)| &reference[key] == value)
        };
        let mut mutation = expected.clone();
        mutation["entries"][1][1] = json!(2);
        assert!(
            !matches(&mutation),
            "the preflight must not count as a second entry"
        );
        assert!(matches(expected), "{actual}");
        assert_eq!(observations.first_diagnostic(), window.first_diagnostic());
        assert_eq!(window.first_client_skip().unwrap().node, Some(2));
        let visits = window.complete().unwrap().iter().filter(|sample| {
            matches!(sample.event, ExecutionEvent::Target { site, .. } if site.node == Some(3))
        }).count();
        assert_eq!(
            visits, 2,
            "the existing window still records both permission checks"
        );
        let graph = case["input"]["graph"].as_u64().unwrap() as u32;
        let missing: Vec<_> = vm
            .graphs
            .graph(graph)
            .unwrap()
            .nodes
            .iter()
            .map(|node| node.pos)
            .filter(|pos| !seen.contains(pos))
            .collect();
        assert_eq!(json!(missing), expected["unobserved"]);
        let mut server = Vec::new();
        let mut dual = Vec::new();
        for (site, _) in observations.entries() {
            let description = vm.describe_observed_node(site).unwrap();
            assert!(!description.client_only);
            if description.server_only {
                server.push(site.node.unwrap());
            } else {
                dual.push(site.node.unwrap());
            }
        }
        assert_eq!(json!(server), expected["server_only"]);
        assert_eq!(json!(dual), expected["dual_side"]);
        // Legacy coverage still excludes both out-of-scope targets.
        assert_eq!(
            observations
                .sites()
                .map(|(_, pos, skip)| (pos, skip))
                .collect::<Vec<_>>(),
            [
                (0, false),
                (2, true),
                (3, false),
                (4, false),
                (5, false),
                (6, false),
                (8, false)
            ]
        );
    }

    #[cfg(feature = "node-observations")]
    #[test]
    fn fusion_t05_case_2_counts_repeats_without_inflating_distinct_graph_sites() {
        let case = fixture();
        let expected = &case["expected"];
        let mut vm = listener(&case);
        for id in [1, 1, 2] {
            dispatch(&mut vm, id);
        }
        let snapshot = vm.snapshot().unwrap();
        let observations = snapshot.node_observations().unwrap();
        let distinct = observations
            .entries()
            .map(|(site, count)| {
                assert_eq!(count, if site.instance == 1 { 2 } else { 1 });
                (site.graph, site.node)
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(json!(distinct.len()), expected["distinct_entries"]);
        assert_eq!(
            json!(observations.entries().count()),
            expected["instance_entries"]
        );
        assert_eq!(
            json!(observations.entries().map(|(_, n)| n).sum::<u64>()),
            expected["total_entries"]
        );
        assert_eq!(observations.client_skips().map(|(_, n)| n).sum::<u64>(), 3);
        assert_eq!(observations.outside_scope().map(|(_, n)| n).sum::<u64>(), 6);
        assert_eq!(observations.diagnostics().map(|(_, n)| n).sum::<u64>(), 6);
        assert_eq!(snapshot.diagnostics.len(), 4);
        assert_eq!(observations.first_diagnostic().unwrap().instance, 1);
    }

    fn check_projection(snapshot: &Snapshot, expected: &Json) {
        assert_eq!(
            snapshot.effective_entity_variables(),
            Variables::from([(33, Value::Bool(true))])
        );
        let actions = snapshot
            .frame_actions
            .iter()
            .map(|action| {
                let call = action.callout;
                assert_eq!(action.values.len(), 1);
                let Value::Bool(value) = action.values[&(0, 33)] else {
                    panic!("expected bool")
                };
                (call.serial, call.instance, call.position, value)
            })
            .collect::<Vec<_>>();
        assert_eq!(json!(actions), expected["actions"]);
        let diagnostics = snapshot
            .diagnostics
            .iter()
            .map(|d| d.site.node.unwrap())
            .collect::<Vec<_>>();
        assert_eq!(json!(diagnostics), expected["diagnostic_order"]);
        assert!(snapshot.tolerated_unknowns.is_empty());
    }

    #[test]
    fn fusion_t05_case_3_preserves_action_order_and_projection() {
        let case = fixture();
        let mut control = listener(&case);
        let mut observed = control.clone();
        #[cfg(feature = "node-observations")]
        assert!(observed.begin_execution_window(1));
        for _ in 0..2 {
            dispatch(&mut control, 1);
            dispatch(&mut observed, 1);
        }
        #[cfg(feature = "node-observations")]
        assert!(
            observed
                .take_execution_window()
                .unwrap()
                .complete()
                .is_none()
        );
        let a = control.snapshot().unwrap();
        let b = observed.snapshot().unwrap();
        check_projection(a, &case["expected"]);
        check_projection(b, &case["expected"]);
        assert_eq!(a.revision, b.revision);
        assert_eq!(a.variables_revision, b.variables_revision);
        assert_eq!(a.frame_actions, b.frame_actions);
        assert_eq!(a.diagnostics, b.diagnostics);
        assert_eq!(
            a.node_observations().is_some(),
            cfg!(feature = "node-observations")
        );
    }

    #[cfg(feature = "node-observations")]
    #[test]
    fn fusion_t05_counts_inline_inputs_and_queued_state_begins_once_each() {
        let entry = node(
            0,
            "STUStatescriptEntry",
            None,
            json!({
                "m_outPlug":plug(&[(1,"m_inPlug"),(1,"m_beginPlug")], &[])
            }),
        );
        let bridge = node(1, "STU_7B9E8909", Some(0), json!({}));
        let graphs = store(vec![graph(42, vec![entry, bridge], json!([1]), json!([0]))]);
        let mut vm = Component::start(
            Arc::new(graphs),
            42,
            Variables::new(),
            vec![Root::listener(1, 42, None)],
            0,
            &mut EmptyWorld,
            MAX_INIT_WORK,
        )
        .unwrap();
        dispatch(&mut vm, 1);
        let snapshot = vm.snapshot().unwrap();
        let state = &snapshot.instances[&1].states[&0];
        assert!(state.active);
        assert_eq!(state.activation, 1);
        let entries = snapshot
            .node_observations()
            .unwrap()
            .entries()
            .map(|(site, count)| (site.node, count))
            .collect::<Vec<_>>();
        assert_eq!(entries, [(Some(0), 1), (Some(1), 2)]);
    }

    #[cfg(feature = "node-observations")]
    #[test]
    fn fusion_t05_counts_have_an_independent_bound_and_retain_the_first_issue() {
        use crate::script_init::{NodeObservations, Site};

        let mut counts = NodeObservations::default();
        let mut site = Site {
            entity: 1,
            instance: 1,
            graph: 42,
            node: Some(0),
        };
        for node in 0..u16::try_from(NodeObservations::SITE_LIMIT).unwrap() {
            site.node = Some(node);
            counts.record_scope_skip(site);
        }
        counts.record_scope_skip(site);
        assert!(!counts.counts_truncated());
        site.instance = 2;
        counts.record_diagnostic(site);
        assert!(counts.counts_truncated());
        assert_eq!(counts.first_diagnostic(), Some(site));
        assert_eq!(counts.outside_scope().count(), NodeObservations::SITE_LIMIT);
        counts.record(42, 0, false);
        assert_eq!(counts.sites().collect::<Vec<_>>(), [(42, 0, false)]);
        assert!(!counts.truncated());
    }
}
