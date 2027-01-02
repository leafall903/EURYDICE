//! Generic STU ConfigVar extraction and reticle-priority selection for
//! health-pack hacking invoked through target aura states (`CMP-H17`).

use bevy_ecs::world::World as EcsWorld;
use serde_json::Value as Json;

use crate::{
    game_clock::TICK_PERIOD,
    game_combat::{RoomSpatialFrame, best_reticle_health_pack_score},
    schema::fields,
    script_expr::{self, EmptyContext},
    script_graph::{Graph, Node},
    script_wire::Value,
};

fn positive_finite_value(value: Value) -> Option<f64> {
    let number = match value {
        Value::Float(f) => f,
        Value::Integer(i) => i as f64,
        _ => return None,
    };
    (number.is_finite() && number > 0.0).then_some(number)
}

/// Evaluates a STU ConfigVar expression into a strictly positive finite float.
///
/// Falls back to resolving a single graph-local `STUStatescriptActionSetVar`
/// setter when the ConfigVar references a variable identifier rather than an
/// inline expression.
pub(super) fn eval_positive_config_var(graph: &Graph, expr: &Json) -> Option<f64> {
    if let Some(value) = script_expr::evaluate(expr, &mut EmptyContext)
        .ok()
        .and_then(positive_finite_value)
    {
        return Some(value);
    }
    if let Some(number) = expr.as_f64().filter(|&n| n.is_finite() && n > 0.0) {
        return Some(number);
    }
    let var_id = expr.get("m_identifier").and_then(Json::as_u64)?;
    graph.nodes.iter().find_map(|setter| {
        if setter.class != "STUStatescriptActionSetVar" {
            return None;
        }
        if setter
            .field("m_out_Var.m_identifier")
            .and_then(Json::as_u64)
            != Some(var_id)
        {
            return None;
        }
        let raw = setter.field("m_value")?;
        script_expr::evaluate(raw, &mut EmptyContext)
            .ok()
            .and_then(positive_finite_value)
    })
}

/// Extracts `(forward, hack_range, duration_ticks)` from a target-aura node
/// using generic STU ConfigVar evaluation for both radius and duration.
pub(super) fn hack_params_for_node(
    graph: &Graph,
    node: &Node,
    forward: [f64; 3],
) -> Option<([f64; 3], f64, u32)> {
    let hack_range = node
        .field("m_radius")
        .or_else(|| node.field(fields::WEAPON_REACH))
        .and_then(|expr| eval_positive_config_var(graph, expr))?;
    let duration_secs = node
        .field("m_duration")
        .or_else(|| node.field("m_timeout"))
        .and_then(|expr| eval_positive_config_var(graph, expr))?;
    let tick_secs = TICK_PERIOD.as_secs_f64();
    if !tick_secs.is_finite() || tick_secs <= 0.0 {
        return None;
    }
    let raw_ticks = (duration_secs / tick_secs).ceil();
    if !raw_ticks.is_finite() || raw_ticks <= 0.0 {
        return None;
    }
    let duration_ticks = if raw_ticks >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        raw_ticks as u32
    };
    Some((forward, hack_range, duration_ticks))
}

/// Returns `true` when the reticle aim ray hits a valid, LOS-clear health pack
/// within `range` that is more closely aligned with the reticle than any
/// candidate in `targets`.
pub(super) fn reticle_prefers_health_pack(
    world: &EcsWorld,
    spatial: Option<&RoomSpatialFrame>,
    position: [f64; 3],
    forward: [f64; 3],
    range: f64,
    targets: &[u32],
) -> bool {
    let Some((pack_ang_err, _pack_proj)) =
        best_reticle_health_pack_score(world, spatial, position, forward, range)
    else {
        return false;
    };
    if targets.is_empty() {
        return true;
    }
    let fwd_len = crate::static_ray::norm(forward);
    if fwd_len <= 1e-6 {
        return false;
    }
    let aim = forward.map(|c| c / fwd_len);
    let Some(frame) = spatial else {
        return true;
    };
    let best_target_ang_err = targets
        .iter()
        .filter_map(|&target| {
            let candidate = frame.candidates().iter().find(|c| c.entity == target)?;
            let delta = std::array::from_fn(|i| candidate.position[i] - position[i]);
            let dist = crate::static_ray::norm(delta);
            if dist <= 1e-6 {
                return Some(0.0);
            }
            let proj: f64 = delta.iter().zip(aim).map(|(a, b)| a * b).sum();
            if proj <= 0.0 {
                return None;
            }
            Some(1.0 - (proj / dist).clamp(-1.0, 1.0))
        })
        .min_by(f64::total_cmp);
    match best_target_ang_err {
        Some(target_ang_err) => pack_ang_err < target_ang_err,
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script_graph::GraphStore;
    use serde_json::json;

    fn test_graph_store(nodes: Json) -> GraphStore {
        let bundle = json!({
            "version": 1,
            "missing": [],
            "entities": {},
            "bodies": {},
            "graphs": [{
                "index": 700,
                "items": 3,
                "states": [0, 1, 2],
                "entries": [],
                "remote": [],
                "sync_vars": [],
                "containers": {},
                "unknown_nodes": [],
                "fields": {},
                "header": {
                    "m_nodesBitCount": 2,
                    "m_statesBitCount": 2,
                    "m_remoteSyncNodesBitCount": 0,
                    "m_syncVarsBitCount": 0
                },
                "nodes": nodes
            }]
        });
        GraphStore::from_json(bundle.to_string().as_bytes()).unwrap()
    }

    fn mul_expr(left: f64, right: f64) -> Json {
        json!({
            "$": "STUConfigVarExpression",
            "m_expression": {
                "m_opcodes": [6, 0, 6, 1, 25, 0],
                "m_dynamicVars": [],
                "m_D99EF254": [left, right]
            }
        })
    }

    #[test]
    fn eval_positive_config_var_handles_float_int_and_expression() {
        let store = test_graph_store(json!([]));
        let graph = store.graph(700).unwrap();
        assert_eq!(
            eval_positive_config_var(graph, &json!({ "$": "STUConfigVarFloat", "m_value": 45.0 })),
            Some(45.0)
        );
        assert_eq!(
            eval_positive_config_var(graph, &json!({ "$": "STUConfigVarInt", "m_value": 60 })),
            Some(60.0)
        );
        assert_eq!(
            eval_positive_config_var(graph, &mul_expr(15.0, 4.0)),
            Some(60.0)
        );
    }

    #[test]
    fn eval_positive_config_var_rejects_non_positive_and_non_finite() {
        let store = test_graph_store(json!([]));
        let graph = store.graph(700).unwrap();
        assert_eq!(
            eval_positive_config_var(graph, &json!({ "$": "STUConfigVarFloat", "m_value": 0.0 })),
            None
        );
        assert_eq!(
            eval_positive_config_var(graph, &json!({ "$": "STUConfigVarFloat", "m_value": -5.0 })),
            None
        );
        assert_eq!(
            eval_positive_config_var(graph, &json!({ "$": "STUConfigVarBool", "m_value": true })),
            None
        );
    }

    #[test]
    fn eval_positive_config_var_resolves_graph_local_set_var() {
        let store = test_graph_store(json!([
            {
                "pos": 0, "uid": 1, "rid": 1, "remote": -1,
                "class": "STUStatescriptActionSetVar", "state": null,
                "server_only": false, "client_only": false,
                "fields": {
                    "m_out_Var": { "m_identifier": 42 },
                    "m_value": { "$": "STUConfigVarFloat", "m_value": 30.0 }
                }
            }
        ]));
        let graph = store.graph(700).unwrap();
        let var_ref = json!({
            "$": "STUConfigVarGetEntityVariable",
            "m_identifier": 42
        });
        assert_eq!(eval_positive_config_var(graph, &var_ref), Some(30.0));
    }

    #[test]
    fn hack_params_for_node_evaluates_config_var_duration_and_radius() {
        let store = test_graph_store(json!([
            {
                "pos": 0, "uid": 1, "rid": 1, "remote": -1,
                "class": "STUStatescriptStateAura", "state": 0,
                "server_only": false, "client_only": false,
                "fields": {
                    "m_radius": mul_expr(5.0, 3.0),
                    "m_duration": mul_expr(20.0, 3.0)
                }
            }
        ]));
        let graph = store.graph(700).unwrap();
        let node = graph.node(0).unwrap();
        let (_, range, ticks) = hack_params_for_node(graph, node, [0.0, 0.0, 1.0]).unwrap();
        assert!((range - 15.0).abs() < 1e-6);
        let expected_ticks = (60.0 / TICK_PERIOD.as_secs_f64()).ceil() as u32;
        assert_eq!(ticks, expected_ticks);
    }

    #[test]
    fn hack_params_for_node_rejects_missing_duration() {
        let store = test_graph_store(json!([
            {
                "pos": 0, "uid": 1, "rid": 1, "remote": -1,
                "class": "STUStatescriptStateAura", "state": 0,
                "server_only": false, "client_only": false,
                "fields": {
                    "m_radius": { "$": "STUConfigVarFloat", "m_value": 15.0 }
                }
            }
        ]));
        let graph = store.graph(700).unwrap();
        let node = graph.node(0).unwrap();
        assert!(hack_params_for_node(graph, node, [0.0, 0.0, 1.0]).is_none());
    }
}
