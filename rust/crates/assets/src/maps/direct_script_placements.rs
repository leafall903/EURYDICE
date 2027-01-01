//! Mode-authorized ENTITY script sources. Only the room knows which placements
//! are present and which bindings belong to an existing specialized host.

use super::*;

/// Keep component ownership and order alongside the existing map of defaults.
/// Explicit client-only roots remain available to specialized presenters.
#[derive(Default)]
pub(super) struct Sources {
    has_server_component: bool,
    client: BTreeSet<u32>,
    order: Vec<u32>,
}

impl Sources {
    pub(super) fn record(
        &mut self,
        asset: &Asset,
        component: &Object,
        defaults: &mut BTreeMap<u32, BTreeMap<u32, Json>>,
    ) {
        let client = component.u64("m_clientOnly").is_some_and(|v| v != 0);
        self.has_server_component |= !client;
        let Some(Value::Array(graphs)) = component.get("m_B634821A") else {
            return;
        };
        for source in graphs {
            let Some((graph, variables)) = extract_room_binding(asset, source) else {
                continue;
            };
            defaults.insert(graph, variables);
            if client {
                self.client.insert(graph);
            } else if !self.order.contains(&graph) {
                self.order.push(graph);
            }
        }
    }
}

pub(super) fn derive(
    parsed: &ParsedMap,
    defs: &DefCache,
    modes: &[u32],
    identifiers: &BTreeMap<u32, Vec<u64>>,
    roots: &mut BTreeSet<u32>,
) -> Result<Json> {
    let mut selected = BTreeSet::new();
    let mut by_mode: BTreeMap<u32, Vec<Json>> =
        modes.iter().map(|&mode| (mode, Vec::new())).collect();
    if by_mode.len() != modes.len() {
        return Err(asset_error("duplicate mode in ENTITY placement catalog"));
    }
    for (offset, entity) in parsed.entities.iter().enumerate() {
        let mut eligible = by_mode
            .iter_mut()
            .filter(|(mode, _)| {
                entity.identifier == 0
                    || identifiers
                        .get(*mode)
                        .is_some_and(|ids| ids.contains(&entity.identifier))
            })
            .peekable();
        if eligible.peek().is_none() {
            continue;
        }

        // A definition supplies the original root order. Instance overrides
        // change its variables in place, new roots follow in component order.
        let sources = defs.direct_sources.get(&(entity.definition as u32));
        if sources.is_some_and(|source| !source.has_server_component) {
            continue;
        }
        let mut order = sources
            .map(|source| source.order.clone())
            .unwrap_or_default();
        let mut bindings = merge_placement_scripts(entity, defs, |graph| order.push(graph));
        if let Some(source) = sources {
            for graph in &source.client {
                if source.order.contains(graph) {
                    return Err(asset_error("ambiguous direct script component ownership"));
                }
                bindings.remove(graph);
            }
        }
        if bindings.is_empty() {
            continue;
        }
        let placeable = parsed
            .first_entity
            .checked_add(
                u32::try_from(offset)
                    .map_err(|_| asset_error("ENTITY offset exceeds the placement index range"))?,
            )
            .ok_or_else(|| asset_error("ENTITY placement index overflow"))?;
        if !entity
            .position
            .iter()
            .all(|coordinate| coordinate.is_finite())
        {
            return Err(asset_error(format!(
                "invalid direct placement position at {placeable}"
            )));
        }
        let mut scripts = Vec::with_capacity(order.len());
        for graph in order {
            let variables = bindings.remove(&graph).ok_or_else(|| {
                asset_error(format!("invalid script order at placement {placeable}"))
            })?;
            // Nonfinite numeric operands serialize as a bare JSON null. A
            // typed resource with an explicitly empty field is still valid.
            if let Some((&slot, _)) = variables.iter().find(|(_, value)| value.is_null()) {
                return Err(asset_error(format!(
                    "invalid override at ENTITY placement {placeable}, graph {graph}, slot {slot}"
                )));
            }
            selected.insert(graph);
            scripts.push(json!({ "graph": graph, "variables": variables }));
        }
        if !bindings.is_empty() {
            return Err(asset_error(format!(
                "unordered script at placement {placeable}"
            )));
        }
        let row = json!({
            "placeable": placeable,
            "position": entity.position.map(f64::from),
            "script_bindings": scripts,
        });
        for (_, rows) in eligible {
            rows.push(row.clone());
        }
    }
    roots.extend(selected);
    Ok(Json::Object(
        by_mode
            .into_iter()
            .map(|(mode, rows)| {
                let guid = guid_from_parts(GAMEMODE_TYPE, u64::from(mode));
                (guid_hex(guid), Json::Array(rows))
            })
            .collect(),
    ))
}

#[cfg(test)]
mod tests;
