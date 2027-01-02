use std::io;

use crate::{
    room_primitives::MAP_ENTITY_BIT,
    script_codecs::StatePayload,
    script_graph::{Graph, GraphStore},
    script_snapshot_wire::ProjectedSnapshot,
    script_wire::{Value, Variables},
};

use super::{invalid, plain, practice_console_graph, practice_pedestal_graph};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TargetConsoleStates {
    pub(crate) graph: u32,
    pub(crate) track_sub: Option<u16>,
    pub(crate) effect: u16,
    pub(crate) sync_vars: u16,
    pub(crate) prompt_ux: u16,
    pub(crate) suppress_h: u16,
    pub(crate) picker_ux: u16,
    pub(crate) picker_lock: u16,
}

fn config_mentions_class(value: &serde_json::Value, class: &str) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            if map.get("$").and_then(serde_json::Value::as_str) == Some(class) {
                return true;
            }
            map.values().any(|v| config_mentions_class(v, class))
        }
        serde_json::Value::Array(items) => items.iter().any(|v| config_mentions_class(v, class)),
        _ => false,
    }
}

pub(crate) fn target_console_states(
    graphs: &GraphStore,
) -> io::Result<(&Graph, TargetConsoleStates)> {
    let graph = practice_console_graph(graphs)?;
    let mut track_sub = None;
    let mut effect = None;
    let mut sync_vars = None;
    let mut prompt_ux = None;
    let mut suppress_h = None;
    let mut picker_ux = None;
    let mut picker_lock = None;
    let remote = graph.remote_positions();
    for raw in 0..graph.states.len() {
        let Some(node) = graph.state(raw) else {
            continue;
        };
        let Ok(index) = u16::try_from(raw) else {
            continue;
        };
        if !remote.contains(&node.pos) {
            continue;
        }
        match node.class.as_str() {
            crate::schema::classes::PRACTICE_CONSOLE_STATE if track_sub.is_none() => {
                if node
                    .field(crate::schema::fields::PRESENTER_BINDING_VAR)
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|list| {
                        list.iter().any(|entry| {
                            entry
                                .get(crate::schema::fields::HEALTH_POOL_DESCRIPTOR)
                                .and_then(serde_json::Value::as_str)
                                .and_then(orpheus_core::parse_guid)
                                .is_some_and(|guid| (guid & 0xFFFF_FFFF) == 375)
                        })
                    })
                {
                    track_sub = Some(index);
                }
            }
            crate::schema::classes::PRESENTER_EFFECT_STATE if effect.is_none() => {
                effect = Some(index)
            }
            crate::schema::classes::MODE_ASSET_DESCRIPTOR if sync_vars.is_none() => {
                sync_vars = Some(index)
            }
            crate::schema::classes::OBJECTIVE_OVERLAY_STATE => {
                let Some(children) = crate::schema::node_field_chain(
                    node,
                    &[
                        crate::schema::fields::SUBGRAPH_PLUG_WRAPPER,
                        crate::schema::fields::SUBGRAPH_PLUG_GRAPH,
                    ],
                )
                .and_then(serde_json::Value::as_array) else {
                    continue;
                };
                let child_nodes: Vec<_> = children
                    .iter()
                    .filter_map(serde_json::Value::as_u64)
                    .filter_map(|child| graph.state(child as usize))
                    .collect();
                let sends_msg = |msg: u64| {
                    child_nodes.iter().any(|child| {
                        child.class == crate::schema::classes::PRESENTER_BINDING_STATE
                            && child.literal_game_message_id() == Some(msg)
                    })
                };
                if sends_msg(crate::game_parameters::OPEN_TARGET_HERO) {
                    suppress_h = Some(index);
                } else if sends_msg(crate::game_parameters::CLOSE_TARGET_HERO) {
                    picker_lock = Some(index);
                } else if child_nodes
                    .iter()
                    .any(|child| child.class == "STUStatescriptStateUXPresenter")
                {
                    let has_controller_guard = child_nodes.iter().any(|child| {
                        child.class == "STUStatescriptStateBooleanSwitch"
                            && child.field("m_condition").is_some_and(|cond| {
                                config_mentions_class(
                                    cond,
                                    crate::schema::classes::PRACTICE_PICKER_STATE,
                                )
                            })
                    });
                    let has_body_guard = child_nodes.iter().any(|child| {
                        child.class == "STUStatescriptStateBooleanSwitch"
                            && child.field("m_condition").is_some_and(|cond| {
                                config_mentions_class(
                                    cond,
                                    crate::schema::classes::NATIVE_ENTITY_STATE_QUERY,
                                )
                            })
                    });
                    if has_controller_guard {
                        picker_ux = Some(index);
                    } else if has_body_guard {
                        prompt_ux = Some(index);
                    }
                }
            }
            _ => {}
        }
    }
    let states = TargetConsoleStates {
        graph: graph.index,
        track_sub,
        effect: effect
            .ok_or_else(|| invalid("practice target console graph lacks effect state"))?,
        sync_vars: sync_vars
            .ok_or_else(|| invalid("practice target console graph lacks sync-vars state"))?,
        prompt_ux: prompt_ux
            .ok_or_else(|| invalid("practice target console graph lacks prompt UX state"))?,
        suppress_h: suppress_h
            .ok_or_else(|| invalid("practice target console graph lacks H-suppress state"))?,
        picker_ux: picker_ux
            .ok_or_else(|| invalid("practice target console graph lacks picker UX state"))?,
        picker_lock: picker_lock
            .ok_or_else(|| invalid("practice target console graph lacks picker lock state"))?,
    };
    Ok((graph, states))
}

pub(crate) fn practice_target_console(
    graphs: &GraphStore,
    placeable: u32,
    target_hero: Option<u64>,
    picker_body: u32,
    near_console: bool,
) -> io::Result<ProjectedSnapshot> {
    let (graph, console_states) = target_console_states(graphs)?;
    let picker_open = near_console && picker_body != 0;
    let effective_picker_body = if picker_open { picker_body } else { 0 };
    let vars = Variables::from([
        (25456, Value::Entity(effective_picker_body)),
        (940, Value::Asset(target_hero.unwrap_or(0))),
    ]);
    let mut out = ProjectedSnapshot::scene(MAP_ENTITY_BIT | placeable, vars.clone());
    let mut states: Vec<(u16, StatePayload)> = Vec::with_capacity(5);
    if let Some(track) = console_states.track_sub {
        states.push(plain(track));
    }
    states.push(plain(console_states.effect));
    states.push(plain(console_states.sync_vars));
    if near_console {
        if picker_open {
            states.push(plain(console_states.picker_ux));
            states.push(plain(console_states.picker_lock));
        } else {
            states.push(plain(console_states.prompt_ux));
            states.push(plain(console_states.suppress_h));
        }
    }
    out.mount(1, graph, None, vars, states).map_err(invalid)?;
    Ok(out)
}

pub(crate) fn practice_target_pedestal(
    graphs: &GraphStore,
    placeable: u32,
) -> io::Result<ProjectedSnapshot> {
    let graph = practice_pedestal_graph(graphs)?;
    let remote = graph.remote_positions();
    let stack_state = (0..graph.states.len())
        .find_map(|raw| {
            let node = graph.state(raw)?;
            (remote.contains(&node.pos) && node.class == "STUStatescriptStateStack")
                .then(|| u16::try_from(raw).ok())
                .flatten()
        })
        .ok_or_else(|| invalid("practice target pedestal graph lacks stack state"))?;
    let mut out = ProjectedSnapshot::scene(MAP_ENTITY_BIT | placeable, Variables::new());
    out.mount(1, graph, None, Variables::new(), [plain(stack_state)])
        .map_err(invalid)?;
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::game_parameters::{CLOSE_TARGET_HERO, OPEN_TARGET_HERO};
    use crate::schema::{classes, fields};
    use serde_json::json;

    pub(crate) fn synthetic_console_graphs() -> GraphStore {
        let node = |pos: u16,
                    class: &str,
                    state: Option<u16>,
                    remote: i32,
                    mut node_fields: serde_json::Value| {
            if state.is_some() {
                if let Some(obj) = node_fields.as_object_mut() {
                    obj.entry(fields::OWNER_WIRE_PARAM_B).or_insert(json!(true));
                }
            }
            json!({
                "pos": pos,
                "class": class,
                "uid": u32::from(pos) + 1,
                "rid": pos + 1,
                "remote": remote,
                "state": state,
                "client_only": false,
                "server_only": false,
                "fields": node_fields,
            })
        };
        let overlay = |pos: u16, state: u16, children: Vec<u64>| {
            node(
                pos,
                classes::OBJECTIVE_OVERLAY_STATE,
                Some(state),
                pos as i32,
                json!({
                    fields::SUBGRAPH_PLUG_WRAPPER: {
                        fields::SUBGRAPH_PLUG_GRAPH: children
                    }
                }),
            )
        };
        let msg_child = |pos: u16, state: u16, msg_id: u64| {
            node(
                pos,
                classes::PRESENTER_BINDING_STATE,
                Some(state),
                -1,
                json!({
                    "m_gameMessage": {
                        "$": "STUConfigVarGameMessage",
                        "m_gameMessage": format!("0x{msg_id:016X}"),
                    }
                }),
            )
        };
        let nodes = vec![
            node(
                0,
                classes::PRACTICE_CONSOLE_STATE,
                Some(0),
                0,
                json!({
                    fields::PRESENTER_BINDING_VAR: [{
                        fields::HEALTH_POOL_DESCRIPTOR: "0x0000000000000177"
                    }]
                }),
            ),
            node(1, classes::PRESENTER_EFFECT_STATE, Some(1), 1, json!({})),
            node(2, classes::MODE_ASSET_DESCRIPTOR, Some(2), 2, json!({})),
            overlay(3, 3, vec![7, 8]),
            overlay(4, 4, vec![9]),
            overlay(5, 5, vec![10, 11]),
            overlay(6, 6, vec![12]),
            node(7, "STUStatescriptStateUXPresenter", Some(7), -1, json!({})),
            node(
                8,
                "STUStatescriptStateBooleanSwitch",
                Some(8),
                -1,
                json!({ "m_condition": { "$": classes::NATIVE_ENTITY_STATE_QUERY } }),
            ),
            msg_child(9, 9, OPEN_TARGET_HERO),
            node(
                10,
                "STUStatescriptStateUXPresenter",
                Some(10),
                -1,
                json!({}),
            ),
            node(
                11,
                "STUStatescriptStateBooleanSwitch",
                Some(11),
                -1,
                json!({ "m_condition": { "$": classes::PRACTICE_PICKER_STATE } }),
            ),
            msg_child(12, 12, CLOSE_TARGET_HERO),
        ];
        let states: Vec<u16> = (0..nodes.len() as u16).collect();
        let remote: Vec<u16> = (0..=6).collect();
        let bundle = json!({
            "version": 1,
            "missing": [],
            "bodies": {},
            "graphs": [{
                "index": 1,
                "header": {
                    "m_nodesBitCount": 4,
                    "m_statesBitCount": 4,
                    "m_remoteSyncNodesBitCount": 4,
                    "m_syncVarsBitCount": 4
                },
                "fields": {},
                "items": nodes.len(),
                "containers": {},
                "unknown_nodes": [],
                "nodes": nodes,
                "states": states,
                "entries": [],
                "remote": remote,
                "sync_vars": [
                    [25456, 0, 0],
                    [29635, 0, 0]
                ]
            }]
        });
        GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap()
    }

    #[test]
    fn practice_target_console_away_omits_prompt_picker_and_suppress_h() {
        let graphs = synthetic_console_graphs();
        let (_, cs) = target_console_states(&graphs).unwrap();

        for picker_body in [0, 0x42] {
            let snap =
                practice_target_console(&graphs, 267, Some(0x1234), picker_body, false).unwrap();
            assert_eq!(snap.entity_variable(25456), Some(&Value::Entity(0)));
            assert!(snap.state_payload(1, cs.effect).is_some());
            assert!(snap.state_payload(1, cs.sync_vars).is_some());
            assert!(snap.state_payload(1, cs.prompt_ux).is_none());
            assert!(snap.state_payload(1, cs.suppress_h).is_none());
            assert!(snap.state_payload(1, cs.picker_ux).is_none());
            assert!(snap.state_payload(1, cs.picker_lock).is_none());
        }
    }

    #[test]
    fn practice_target_console_near_closed_mounts_prompt_and_suppress_h() {
        let graphs = synthetic_console_graphs();
        let (_, cs) = target_console_states(&graphs).unwrap();

        let snap = practice_target_console(&graphs, 267, Some(0x1234), 0, true).unwrap();
        assert_eq!(snap.entity_variable(25456), Some(&Value::Entity(0)));
        assert!(snap.state_payload(1, cs.effect).is_some());
        assert!(snap.state_payload(1, cs.sync_vars).is_some());
        assert!(snap.state_payload(1, cs.prompt_ux).is_some());
        assert!(snap.state_payload(1, cs.suppress_h).is_some());
        assert!(snap.state_payload(1, cs.picker_ux).is_none());
        assert!(snap.state_payload(1, cs.picker_lock).is_none());
    }

    #[test]
    fn practice_target_console_near_open_mounts_picker_without_suppress_h() {
        let graphs = synthetic_console_graphs();
        let (_, cs) = target_console_states(&graphs).unwrap();

        let snap = practice_target_console(&graphs, 267, Some(0x1234), 0x42, true).unwrap();
        assert_eq!(snap.entity_variable(25456), Some(&Value::Entity(0x42)));
        assert!(snap.state_payload(1, cs.effect).is_some());
        assert!(snap.state_payload(1, cs.sync_vars).is_some());
        assert!(snap.state_payload(1, cs.picker_ux).is_some());
        assert!(snap.state_payload(1, cs.picker_lock).is_some());
        assert!(snap.state_payload(1, cs.prompt_ux).is_none());
        assert!(snap.state_payload(1, cs.suppress_h).is_none());
    }
}
