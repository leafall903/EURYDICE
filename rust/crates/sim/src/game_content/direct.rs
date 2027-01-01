//! Mode-scoped ENTITY attachments. Unlike AREA rows these have no trigger boxes.
use super::{BTreeSet, Deserialize, HashMap, MapCatalog, PlacementScriptBinding, hex_guid, io};
use crate::room_primitives::MAP_ENTITY_BIT;
use serde::de::{Deserializer, Error, MapAccess, Visitor};
use std::{collections::BTreeMap, fmt, marker::PhantomData};

/// Keep every key until its typed identity has been checked. Deserializing
/// directly into a map would silently overwrite exact duplicates.
pub(super) struct Entries<K, V>(pub(super) Vec<(K, V)>);

impl<'de, K: Deserialize<'de>, V: Deserialize<'de>> Deserialize<'de> for Entries<K, V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Rows<K, V>(PhantomData<(K, V)>);
        impl<'de, K: Deserialize<'de>, V: Deserialize<'de>> Visitor<'de> for Rows<K, V> {
            type Value = Entries<K, V>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a catalog object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Entries(entries))
            }
        }
        deserializer.deserialize_map(Rows(PhantomData))
    }
}

pub(super) fn variables<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<u32, serde_json::Value>, D::Error> {
    let Entries(entries) = Entries::deserialize(deserializer)?;
    let mut vars = BTreeMap::new();
    for (slot, value) in entries {
        if vars.insert(slot, value).is_some() {
            return Err(D::Error::custom(format!(
                "duplicate placement override slot {slot}"
            )));
        }
    }
    Ok(vars)
}

#[derive(Debug, Deserialize)]
pub(crate) struct Placement {
    pub(crate) placeable: u32,
    pub(crate) position: [f64; 3],
    pub(crate) script_bindings: Vec<PlacementScriptBinding>,
}

pub(super) type Raw = Entries<String, Vec<Placement>>;
pub(super) type ByMode = HashMap<u64, Vec<Placement>>;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn valid_override(operand: &serde_json::Value) -> bool {
    if operand["$"] != "STUConfigVarGameMessage" {
        return !operand.is_null();
    }
    // The evaluator maps a missing or malformed literal to Asset(0), so
    // distinguish it here from a deliberately empty typed override.
    operand["m_resourceKey"].is_null()
        && operand.get("m_gameMessage").is_some_and(|topic| {
            topic.is_null() || orpheus_runtime::format::asset_guid(topic).is_some()
        })
}

pub(super) fn parse(map: u64, raw: Option<Raw>) -> io::Result<Option<ByMode>> {
    let Some(Entries(raw)) = raw else {
        return Ok(None);
    };
    let mut result = HashMap::with_capacity(raw.len());
    for (mode, rows) in raw {
        let mut seen = BTreeSet::new();
        for row in &rows {
            let mut graphs = BTreeSet::new();
            let wire = MAP_ENTITY_BIT | row.placeable;
            if row.placeable & MAP_ENTITY_BIT != 0
                || wire == crate::world::GAME_MODE_ENTITY
                || !crate::script_expr::valid_entity(wire)
                || !seen.insert(row.placeable)
                || !row.position.iter().all(|v| v.is_finite())
                || row.script_bindings.is_empty()
                || row.script_bindings.iter().any(|b| !graphs.insert(b.graph))
            {
                return Err(invalid(&format!(
                    "invalid or duplicate ENTITY placement binding at map {map:#x}, mode {mode}, placement {}",
                    row.placeable
                )));
            }
            for binding in &row.script_bindings {
                for (slot, operand) in &binding.variables {
                    if !valid_override(operand) {
                        return Err(invalid(&format!(
                            "invalid override at map {map:#x}, mode {mode}, placement {}, graph {}, slot {slot}",
                            row.placeable, binding.graph
                        )));
                    }
                }
            }
        }
        if result.insert(hex_guid(&mode)?, rows).is_some() {
            return Err(invalid(&format!(
                "duplicate ENTITY placement mode {mode} for map {map:#x}"
            )));
        }
    }
    Ok(Some(result))
}

impl MapCatalog {
    // Standalone JSON fragments can describe only spawns or objectives. A disk
    // catalog must explicitly account for each mode, including empty results.
    pub(super) fn validate_direct_catalog(self) -> io::Result<Self> {
        for (&map, entry) in &self.entries {
            let modes: BTreeSet<_> = entry.modes.iter().copied().collect();
            if !entry.direct.as_ref().is_some_and(|rows| {
                rows.len() == modes.len()
                    && modes.len() == entry.modes.len()
                    && rows.keys().all(|mode| modes.contains(mode))
            }) {
                return Err(invalid(&format!(
                    "missing or inconsistent ENTITY placement modes for map {map:#x}"
                )));
            }
        }
        Ok(self)
    }

    pub(crate) fn direct_placements(&self, map: u64, mode: u64) -> &[Placement] {
        self.entries
            .get(&map)
            .and_then(|entry| entry.direct.as_ref()?.get(&mode))
            .map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests;
