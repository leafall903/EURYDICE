//! Project the authored capacity and contact chases from the objective clock.

use std::{collections::BTreeSet, sync::OnceLock};

use orpheus_statescript::compile::{CompiledActionClass, CompiledStateClass};
use serde_json::Value as Json;

use super::{
    Graph, OVERTIME_CAPACITY, OVERTIME_REMAINING, OvertimeFuse, ProjectedSnapshot, StatePayload,
    Value, Variables, bindings, invalid, io, rate_chase,
};
use crate::{
    pvp_mode::cart_progress::push_block::linked,
    schema::fields,
    script_expr::{self, Scope, Variable},
    script_graph::Node,
};

// The room owns these bindings for the lifetime of its mounted objective.
// No viewer, time or activation data belongs here. Minimal room simulations
// that never request presentation don't need observer bindings.
#[derive(Default)]
pub(in crate::pvp_mode) struct Bindings {
    states: OnceLock<io::Result<(Vec<u16>, bindings::Countdown)>>,
    decay: OnceLock<io::Result<Option<Decay>>>,
}

fn output(node: &Node) -> io::Result<Option<Variable>> {
    script_expr::lvalue(&node.fields["m_out_Var"]).map_err(invalid)
}

fn references_output(node: &Node, ids: &[u32]) -> bool {
    let mut candidates = BTreeSet::new();
    bindings::collect_dynamic_ids(&node.fields["m_out_Var"], &mut candidates);
    ids.iter().any(|id| candidates.contains(id))
}

// Contact decay also writes the remaining time. Only the observer chase
// targeting literal zero represents the burn after contact ends.
pub(super) fn countdown(root: &Graph) -> io::Result<bindings::Countdown> {
    let remaining = Variable {
        scope: Scope::Entity,
        id: OVERTIME_REMAINING,
    };
    let mut found: Option<(u16, bindings::Countdown)> = None;
    for node in root.nodes.iter().filter(|node| {
        node.compiled().state_class == CompiledStateClass::ChaseVar
            && node.runs_on_server()
            && root.remote_positions().contains(&node.pos)
            && matches!(
                node.fields["m_destination"]["$"].as_str(),
                Some("STUConfigVarInt" | "STUConfigVarFloat")
            )
            && node.fields["m_destination"]["m_value"].as_f64() == Some(0.0)
            && references_output(node, &[OVERTIME_REMAINING])
    }) {
        let error = |reason: &str| {
            invalid(format!(
                "overtime countdown graph {} node {}: {reason}",
                root.index, node.pos
            ))
        };
        if output(node).map_err(|err| error(&err.to_string()))? != Some(remaining) {
            continue;
        }
        let state = node
            .state
            .filter(|&raw| {
                root.state(usize::from(raw))
                    .is_some_and(|n| n.pos == node.pos)
            })
            .ok_or_else(|| error("inconsistent state slot"))?;
        if let Some((other_pos, other)) = found {
            return Err(error(&format!(
                "ambiguous overtime countdown state {state} and node {other_pos} state {}",
                other.state
            )));
        }
        found = Some((
            node.pos,
            bindings::Countdown {
                state,
                // Retail durations are absent/null or a typed STU configuration.
                by_rate: node
                    .field(fields::EFFECT_FIELD_5BEFF040)
                    .is_none_or(Json::is_null),
            },
        ));
    }
    found.map(|(_, bound)| bound).ok_or_else(|| {
        let writers: BTreeSet<_> = root.nodes.iter().filter(|node| {
            node.compiled().state_class == CompiledStateClass::ChaseVar
                && references_output(node, &[OVERTIME_REMAINING])
        }).map(|node| node.pos).collect();
        invalid(format!(
            "graph {} missing overtime countdown for {remaining:?} to zero, output nodes {writers:?}",
            root.index
        ))
    })
}

// Index only direct or expression destinations mentioning an input of this
// branch. Invalid destinations elsewhere are left to their own VM scope.
fn initializers<'a>(
    graph: &'a Graph,
    requested: &[Variable],
) -> io::Result<Vec<(Variable, &'a Json)>> {
    let ids: Vec<_> = requested.iter().map(|var| var.id).collect();
    let mut writers = Vec::new();
    for node in graph.nodes.iter().filter(|node| {
        node.runs_on_server()
            && node.compiled().action_class == CompiledActionClass::SetVar
            && references_output(node, &ids)
    }) {
        let Some(var) = output(node)?.filter(|var| requested.contains(var)) else {
            continue;
        };
        if writers.iter().any(|(key, _)| *key == var) {
            return Err(invalid(format!(
                "ambiguous overtime initializer for {var:?}"
            )));
        }
        let value = node
            .field("m_value")
            .ok_or_else(|| invalid("missing overtime initializer value"))?;
        writers.push((var, value));
    }
    Ok(writers)
}

fn operands(expression: &Json) -> io::Result<impl Iterator<Item = io::Result<Variable>> + '_> {
    let operands = expression["m_expression"]["m_dynamicVars"]
        .as_array()
        .ok_or_else(|| invalid("missing overtime expression operands"))?;
    Ok(operands.iter().map(|operand| {
        script_expr::dynamic(operand)
            .map_err(invalid)?
            .ok_or_else(|| invalid("missing overtime input variable"))
    }))
}

struct Inputs<'a> {
    values: &'a [(Variable, Value)],
    clock: Option<(Variable, f64)>,
    missing: Option<Variable>,
}

impl script_expr::Context for Inputs<'_> {
    fn variable(&mut self, var: Variable) -> Value {
        if let Some((_, elapsed)) = self.clock.filter(|(clock, _)| *clock == var) {
            return Value::Float(elapsed);
        }
        if let Some((_, value)) = self.values.iter().find(|(key, _)| *key == var) {
            return value.clone();
        }
        self.missing = Some(var);
        Value::Null
    }
}

impl Inputs<'_> {
    fn evaluate(&mut self, config: &Json) -> io::Result<Value> {
        let value = script_expr::evaluate(config, self).map_err(invalid)?;
        if let Some(var) = self.missing.take() {
            return Err(invalid(format!("unresolved overtime operand {var:?}")));
        }
        Ok(value)
    }
}

struct Branch {
    gate: u16,
    raw: u16,
    live: Vec<Variable>,
}

impl Branch {
    fn bind((gate, chase): (&Node, &Node), rate: Variable) -> io::Result<Self> {
        if script_expr::dynamic(&chase.fields[fields::EFFECT_FIELD_9B0385B4]).map_err(invalid)?
            != Some(rate)
        {
            return Err(invalid("inconsistent overtime decay rates"));
        }
        Ok(Self {
            gate: gate.pos,
            raw: chase
                .state
                .ok_or_else(|| invalid("missing overtime chase state"))?,
            live: operands(&chase.fields["m_destination"])?
                .chain(std::iter::once(Ok(rate)))
                .collect::<io::Result<_>>()?,
        })
    }

    fn sample(&self, root: &Graph, inputs: &mut Inputs<'_>) -> io::Result<Option<f64>> {
        let gate = root
            .node(self.gate)
            .ok_or_else(|| invalid("missing overtime gate"))?;
        if inputs.evaluate(&gate.fields["m_condition"])? != Value::Bool(true) {
            return Ok(None);
        }
        let chase = root
            .state(usize::from(self.raw))
            .ok_or_else(|| invalid("missing overtime chase"))?;
        let current =
            script_expr::to_float(&inputs.evaluate(&chase.fields[fields::EFFECT_FIELD_EB0FC261])?);
        let target = script_expr::to_float(&inputs.evaluate(&chase.fields["m_destination"])?);
        Ok((current > target).then_some(current))
    }
}

struct Decay {
    clock: Variable,
    constants: Vec<(Variable, Value)>,
    capacity: Branch,
    held: Option<Branch>,
}

impl Decay {
    fn bind(root: &Graph) -> io::Result<Option<Self>> {
        let mut capacity = None;
        let mut held = None;
        for gate in root.nodes.iter().filter(|node| {
            node.compiled().state_class == CompiledStateClass::BooleanSwitch
                && node.runs_on_server()
        }) {
            let Some(chase) =
                linked(root, gate, "m_trueSubgraphPlug", "m_beginPlug").filter(|node| {
                    node.compiled().state_class == CompiledStateClass::ChaseVar
                        && references_output(node, &[OVERTIME_CAPACITY, OVERTIME_REMAINING])
                        && root.remote_positions().contains(&node.pos)
                        && node
                            .field(fields::EFFECT_FIELD_5BEFF040)
                            .is_none_or(Json::is_null)
                        && node
                            .field(fields::EFFECT_FIELD_9B0385B4)
                            .is_some_and(|v| !v.is_null())
                })
            else {
                continue;
            };
            let target = match output(chase)? {
                Some(Variable {
                    scope: Scope::Instance,
                    id: OVERTIME_CAPACITY,
                }) => &mut capacity,
                Some(Variable {
                    scope: Scope::Entity,
                    id: OVERTIME_REMAINING,
                }) => &mut held,
                _ => continue,
            };
            if target.replace((gate, chase)).is_some() {
                return Err(invalid("ambiguous overtime decay switch"));
            }
        }
        let Some((gate, chase)) = capacity else {
            return if held.is_none() {
                Ok(None)
            } else {
                Err(invalid("missing capacity chase for held overtime"))
            };
        };
        let rate = script_expr::dynamic(&chase.fields[fields::EFFECT_FIELD_9B0385B4])
            .map_err(invalid)?
            .ok_or_else(|| invalid("missing overtime decay rate"))?;

        // The capacity switch is started by the elapsed chase. Control links
        // from its begin event and timed modes use its lifetime subgraph.
        let mut clocks = root.nodes.iter().filter(|node| {
            node.compiled().state_class == CompiledStateClass::ChaseVar
                && node.runs_on_server()
                && ["m_onBeginPlug", "m_subgraphPlug"].iter().any(|plug| {
                    node.links(plug)
                        .any(|(pos, edge)| pos == Some(gate.pos) && edge == "m_beginPlug")
                })
        });
        let clock = clocks
            .next()
            .filter(|_| clocks.next().is_none())
            .map(output)
            .transpose()?
            .flatten()
            .ok_or_else(|| invalid("missing unique overtime elapsed chase"))?;

        let constants = bind_constants(root, gate, rate, clock)?;
        Ok(Some(Self {
            clock,
            constants,
            capacity: Branch::bind((gate, chase), rate)?,
            held: held.map(|pair| Branch::bind(pair, rate)).transpose()?,
        }))
    }
}

// The retail decay rate depends on authored scalar inputs. The elapsed
// clock is deliberately absent while evaluating these once per binding.
fn bind_constants(
    root: &Graph,
    gate: &Node,
    rate: Variable,
    clock: Variable,
) -> io::Result<Vec<(Variable, Value)>> {
    let rates = initializers(root, &[rate])?;
    let (_, formula) = rates
        .first()
        .ok_or_else(|| invalid("missing overtime decay formula"))?;
    let mut requested = Vec::new();
    for var in operands(&gate.fields["m_condition"])?.chain(operands(formula)?) {
        let var = var?;
        if var != clock && !requested.contains(&var) {
            requested.push(var);
        }
    }
    let writers = initializers(root, &requested)?;
    let mut values = Vec::new();
    for var in requested.into_iter().chain([rate]) {
        let config = writers
            .iter()
            .chain(&rates)
            .find(|(key, _)| *key == var)
            .ok_or_else(|| invalid(format!("missing overtime initializer for {var:?}")))?
            .1;
        let value = Inputs {
            values: &values,
            clock: None,
            missing: None,
        }
        .evaluate(config)?;
        values.push((var, value));
    }
    Ok(values)
}

pub(super) fn project(
    (root, previous): (&Graph, Option<&ProjectedSnapshot>),
    fuse: &OvertimeFuse,
    now: f64,
    bindings: &Bindings,
    entity: &mut Variables,
    instance: &mut Variables,
    states: &mut Vec<(u16, StatePayload)>,
) -> io::Result<()> {
    let (active, countdown) = bindings
        .states
        .get_or_init(|| bindings::collect_overtime_states(root))
        .as_ref()
        .map_err(invalid)?;
    super::project_overtime(
        fuse,
        now,
        entity,
        instance,
        states,
        active,
        (*countdown, previous),
    );
    let Some(start) = fuse.started else {
        return Ok(());
    };
    let Some(decay) = bindings
        .decay
        .get_or_init(|| Decay::bind(root))
        .as_ref()
        .map_err(invalid)?
    else {
        return Ok(());
    };
    let mut inputs = Inputs {
        values: &decay.constants,
        clock: Some((decay.clock, now - start)),
        missing: None,
    };
    let held_epoch = fuse.touch_started.map(|time| time.max(start));
    for (branch, epoch) in [
        (Some(&decay.capacity), Some(start)),
        (decay.held.as_ref(), held_epoch),
    ] {
        let (Some(branch), Some(epoch)) = (branch, epoch) else {
            continue;
        };
        let Some(current) = branch.sample(root, &mut inputs)? else {
            continue;
        };
        // Only the destination and rate remain live on the observer. The
        // server already evaluated the initial value for this viewer.
        for &var in &branch.live {
            let value = decay
                .constants
                .iter()
                .find(|(key, _)| *key == var)
                .ok_or_else(|| invalid("missing overtime chase input"))?
                .1
                .clone();
            match var.scope {
                Scope::Entity => entity.insert(var.id, value),
                Scope::Instance => instance.insert(var.id, value),
            };
        }
        states.push((branch.raw, rate_chase(previous, branch.raw, epoch, current)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script_graph::GraphStore;
    use serde_json::json;

    fn countdown_graph(fields: &[Json], reverse: bool) -> GraphStore {
        let mut nodes: Vec<_> = fields
            .iter()
            .enumerate()
            .map(|(slot, fields)| {
                let mut fields = fields.clone();
                fields["m_2BBEEAB8"] = json!(1);
                json!({
                    "pos":slot, "rid":slot, "uid":slot+1, "state":slot, "remote":slot,
                    "client_only":false, "server_only":false,
                    "class":"STUStatescriptStateChaseVar", "fields":fields
                })
            })
            .collect();
        // A non-remote writer and a plain active state cannot supply the burn.
        let mut hidden = nodes[3].clone();
        hidden["pos"] = json!(4);
        hidden["rid"] = json!(4);
        hidden["uid"] = json!(5);
        hidden["state"] = json!(4);
        hidden["remote"] = json!(-1);
        nodes.push(hidden);
        nodes.push(json!({
            "pos":5, "rid":5, "uid":6, "state":5, "remote":4,
            "client_only":false, "server_only":false,
            "class":"STUStatescriptStateStack",
            "fields":{"m_2BBEEAB8":1, "m_out_Var":fields[3]["m_out_Var"]}
        }));
        if reverse {
            nodes.reverse();
        }
        let bundle = json!({
            "version":1, "bodies":{}, "missing":[],
            "graphs":[{
                "index":1, "fields":{}, "items":nodes.len(), "containers":{},
                "unknown_nodes":[], "nodes":nodes, "states":[0,1,2,3,4,5], "entries":[],
                "remote":[0,1,2,3,5], "sync_vars":[],
                "header":{"m_nodesBitCount":4, "m_statesBitCount":3,
                          "m_remoteSyncNodesBitCount":3, "m_syncVarsBitCount":0}
            }]
        });
        GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap()
    }

    #[test]
    fn overtime_burn_requires_one_remote_entity_writer_to_zero() {
        let case: Json = serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/objective-overtime-chases-v1.json"
        ))
        .unwrap();
        let fields = case["input"]["countdown_fields"].as_array().unwrap();
        let burn = case["expected"]["countdown_state"].as_u64().unwrap() as u16;
        let remaining = case["expected"]["countdown_at_one_second"]
            .as_f64()
            .unwrap();
        for reverse in [false, true] {
            let store = countdown_graph(fields, reverse);
            let root = store.graph(1).unwrap();
            let mount = Bindings::default();
            let mut fuse = OvertimeFuse::default();
            let sample = |fuse: &OvertimeFuse, now| {
                let mut states = Vec::new();
                project(
                    (root, None),
                    fuse,
                    now,
                    &mount,
                    &mut Variables::new(),
                    &mut Variables::new(),
                    &mut states,
                )
                .unwrap();
                states
            };
            fuse.advance(0.0, true, Some((0.0, 0.0)));
            assert_eq!(sample(&fuse, 0.0), vec![super::super::plain(5)]);
            fuse.advance(1.0, false, None);
            let projected = sample(&fuse, 1.0);
            assert_eq!(projected.len(), 2);
            assert_eq!(projected[1].0, burn);
            assert_eq!(projected[1].1["cur"], Value::Float(remaining));
            assert!(projected[1].1.contains_key("chase_epoch"));
            fuse.advance(2.0, true, None);
            assert_eq!(sample(&fuse, 2.0), vec![super::super::plain(5)]);
        }
        let mut timed = fields.clone();
        let out = &mut timed[usize::from(burn)];
        out["m_destination"] = json!({"$":"STUConfigVarFloat", "m_value":0.0});
        out["m_out_Var"] = json!({
            "$":"STUConfigVarExpression",
            "m_expression":{"m_dynamicVars":[fields[usize::from(burn)]["m_out_Var"]], "m_opcodes":[8,0,0]}
        });
        out[fields::EFFECT_FIELD_5BEFF040] = json!({"$":"STUConfigVarFloat", "m_value":5.0});
        let store = countdown_graph(&timed, true);
        let (_, bound) = bindings::collect_overtime_states(store.graph(1).unwrap()).unwrap();
        assert_eq!(bound.state, burn);
        assert!(!bound.by_rate);

        let mut rows = fields.clone();
        rows[0] = fields[usize::from(burn)].clone();
        let store = countdown_graph(&rows, false);
        let error = bindings::collect_overtime_states(store.graph(1).unwrap()).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("ambiguous overtime countdown"));
        assert!(
            message.contains("graph 1") && message.contains("node 0") && message.contains("node 3")
        );
        let mut rows = fields.clone();
        rows[usize::from(burn)]["m_destination"] = json!({"$":"STUConfigVarBool","m_value":0});
        let store = countdown_graph(&rows, false);
        let error = bindings::collect_overtime_states(store.graph(1).unwrap()).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("graph 1 missing overtime countdown"));
        assert!(message.contains("output nodes {1, 2, 3, 4}"));
    }

    #[test]
    fn control_burn_retires_at_zero_before_the_overtime_stack_for_existing_and_late_viewers() {
        use crate::{
            pvp_mode::{
                CapturePointSpec, ControlRound, ControlStageSpec,
                objective_registration::MODE_ROOT_INSTANCE,
            },
            room_primitives::{ActorSample, DynamicBarrierRegistry, ObbTrigger, ObbZone},
            world::GAME_MODE_ENTITY,
        };
        let case: Json = serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/objective-overtime-chases-v1.json"
        ))
        .unwrap();
        let input = &case["input"];
        let expected = &case["expected"];
        let store = countdown_graph(input["countdown_fields"].as_array().unwrap(), true);
        let root = store.graph(1).unwrap();
        let mount = Bindings::default();
        let burn = expected["countdown_state"].as_u64().unwrap() as u16;
        let position = [0.0; 3];
        let point = CapturePointSpec {
            placeable: 20,
            position,
            zone: ObbZone::new(vec![ObbTrigger::from_raw([
                0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 2.0, 2.0, 2.0,
            ])]),
            round_seconds: 0.0,
            capture_seconds: 8.0,
            segments: 3,
        };
        let mut round = ControlRound::new(
            vec![ControlStageSpec { point }],
            vec![0],
            2,
            1.0,
            1.0,
            None,
            DynamicBarrierRegistry::default(),
        );
        round.start_setup(0.0);
        let start =
            crate::pvp_mode::CONTROL_SETUP_SECONDS + crate::pvp_mode::CONTROL_UNLOCK_SECONDS;
        round.advance(start, &[]);
        round.owner = 0;
        round.scores[0] = 99.0;
        round.advance(
            start,
            &[
                ActorSample::living(101, 0, position),
                ActorSample::living(102, 1, position),
            ],
        );
        assert!(round.overtime);
        let mut existing = None;
        for (index, offset) in input["control_burn_offsets"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
        {
            let now = start + offset.as_f64().unwrap();
            round.advance(now, &[]);
            let active = expected["control_active"][index].as_bool().unwrap();
            assert_eq!(round.overtime, active);
            let sample = |previous: Option<&ProjectedSnapshot>, key: &str| {
                let mut entity = Variables::new();
                let mut instance = Variables::new();
                let mut states = Vec::new();
                project(
                    (root, previous),
                    &round.fuse,
                    now,
                    &mount,
                    &mut entity,
                    &mut instance,
                    &mut states,
                )
                .unwrap();
                assert_eq!(entity[&super::super::OVERTIME_ACTIVE], Value::Bool(active));
                assert_eq!(
                    entity[&OVERTIME_REMAINING],
                    Value::Float(expected["control_burn_remaining"][index].as_f64().unwrap())
                );
                let mut view = ProjectedSnapshot::scene(GAME_MODE_ENTITY, entity);
                view.mount(MODE_ROOT_INSTANCE, root, None, instance, states)
                    .unwrap();
                assert_eq!(view.state_payload(MODE_ROOT_INSTANCE, 5).is_some(), active);
                let seed = view
                    .state_payload(MODE_ROOT_INSTANCE, burn)
                    .map(|p| p["cur"].clone());
                assert_eq!(seed, expected[key][index].as_f64().map(Value::Float));
                view
            };
            existing = Some(sample(existing.as_ref(), "control_existing_seed"));
            sample(None, "control_late_seed");
        }
        assert_eq!(round.round_winner, Some(0));
    }

    fn writers(outputs: &[Json]) -> GraphStore {
        let nodes: Vec<_> = outputs
            .iter()
            .enumerate()
            .map(|(pos, out)| {
                json!({
                    "pos": pos, "class": "STUStatescriptActionSetVar", "rid": pos, "uid": pos + 1,
                    "state": null, "remote": -1, "client_only": false, "server_only": true,
                    "fields": {
                        "m_out_Var": out,
                        "m_value": {"$": "STUConfigVarInt", "m_value": pos}
                    }
                })
            })
            .collect();
        let bundle = json!({
            "version": 1, "bodies": {}, "missing": [],
            "graphs": [{
                "index": 1, "fields": {}, "items": nodes.len(), "containers": {},
                "unknown_nodes": [], "nodes": nodes, "states": [], "entries": [],
                "remote": [], "sync_vars": [],
                "header": {
                    "m_nodesBitCount": 4, "m_statesBitCount": 1,
                    "m_remoteSyncNodesBitCount": 0, "m_syncVarsBitCount": 0
                }
            }]
        });
        GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap()
    }

    #[test]
    fn overtime_initializer_scopes_lvalue_errors_and_rejects_duplicate_writers() {
        let contract: Json = serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/objective-overtime-chases-v1.json"
        ))
        .unwrap();
        let outputs = contract["input"]["initializer_outputs"].as_array().unwrap();
        let var = Variable {
            scope: Scope::Instance,
            id: contract["expected"]["bound_instance_variable"]
                .as_u64()
                .unwrap() as u32,
        };
        assert!(script_expr::lvalue(&outputs[0]).is_err());
        let store = writers(&outputs[..2]);
        let graph = store.graph(1).unwrap();
        let bound = initializers(graph, &[var]).unwrap();
        assert_eq!(bound.len(), 1);
        assert_eq!(bound[0].0, var);
        assert_eq!(bound[0].1["m_value"], 1);
        let invalid = script_expr::dynamic(&outputs[0]["m_expression"]["m_dynamicVars"][0])
            .unwrap()
            .unwrap();
        assert!(initializers(graph, &[invalid]).is_err());
        let store = writers(outputs);
        let error = initializers(store.graph(1).unwrap(), &[var]).unwrap_err();
        assert!(error.to_string().contains("ambiguous overtime initializer"));
    }

    #[test]
    #[ignore = "tier:t3a-runtime: requires the prepared 104319 objective maps, graphs and collision"]
    fn prepared_overtime_bindings_survive_hud_refresh_and_end_with_the_room() {
        use crate::{
            game_clock::FIRST_TICK,
            pvp_mode::{MODE_ASSAULT, MODE_CONTROL, START_IMMEDIATELY},
            scene_assets::PreparedScene,
        };
        use std::{sync::Arc, time::Duration};

        let runtime = crate::test_support::runtime::shared_runtime_104319();
        let maps = runtime.maps();
        let assets = runtime.scene_assets();
        let bindings = |scene: &PreparedScene| {
            let sim = scene.simulation();
            sim.timed_objectives()
                .map(|view| Arc::clone(&view.overtime))
                .or_else(|| sim.control_hud().map(|hud| Arc::clone(&hud.overtime)))
                .unwrap()
        };
        for (id, name) in [(MODE_ASSAULT, "Assault"), (MODE_CONTROL, "Control")] {
            let map = maps
                .map_catalog()
                .into_iter()
                .filter_map(|row| maps.game_map(row.guid, id, name, false, &[6, 6]))
                .find(|map| map.mode_guid == id && map.capture_course.is_some())
                .unwrap();
            let mut scene = assets.prepare_custom(map, 0, START_IMMEDIATELY).unwrap();
            let mount = bindings(&scene);
            let (graphs, _) = scene.objective_presentation().unwrap();
            let root = super::super::mode_root(graphs, id).unwrap();
            let mut fuse = OvertimeFuse::default();
            let project_view = |fuse: &OvertimeFuse| {
                project(
                    (root, None),
                    fuse,
                    0.0,
                    &mount,
                    &mut Variables::new(),
                    &mut Variables::new(),
                    &mut Vec::new(),
                )
                .unwrap();
            };
            project_view(&fuse);
            assert!(mount.states.get().is_some());
            assert!(mount.decay.get().is_none());
            fuse.advance(0.0, true, Some((0.0, 0.0)));
            project_view(&fuse);
            assert!(matches!(mount.decay.get(), Some(Ok(Some(_)))));
            for second in [0, 30, 75, 90] {
                let now = Duration::from_secs(second);
                scene.advance_custom_mode(now, [1, 1]).unwrap();
                scene
                    .simulation_mut()
                    .pvp_objective_mut()
                    .unwrap()
                    .advance(now.as_secs_f64(), &[]);
                scene
                    .simulation_mut()
                    .sync_timed_objective(FIRST_TICK + now.as_millis() as u32, now)
                    .unwrap();
                scene.advance_custom_mode(now, [1, 1]).unwrap();
                scene.simulation_mut().sync_control_hud(now).unwrap();
                assert!(Arc::ptr_eq(&mount, &bindings(&scene)));
            }
            let weak = Arc::downgrade(&mount);
            drop(mount);
            drop(scene);
            assert!(weak.upgrade().is_none());
        }
    }
}
