//! Keyed single-row and bulk map insertion for StateScript arrays (`CMP-V08` / `CMP-V12`).
//!
//! Adapted from OpenWatch Team (2026), `internal/game/script/nodes/entity_lists.go`
//! (`arrayAdd`, `addEntries`, `keySet`, `LicenseRef-OpenWatch-Snapshot-1.0`).
//! Retains EURYDICE's `CMP-V08` dynamic `SetVar` key equality (`script_expr::equal`),
//! linked-variable checkpoint refusal, bounded depth/work accounting, and compact
//! wire encoding validation before committing changes.

use super::*;

pub(super) const ARRAY_INSERT_NATIVE_LIMIT: usize = 200;

/// Returns whether a key counts as "set" for keyed array insertion/lookup
/// (native `0xf663a0` rejects null, bool, int, float, array, and map keys).
pub(super) fn is_set_array_key(key: &Value) -> bool {
    !matches!(
        key,
        Value::Null
            | Value::Bool(_)
            | Value::Integer(_)
            | Value::Float(_)
            | Value::Array(_)
            | Value::Map(_)
            | Value::IdentifierMap(_)
    )
}

/// Convert existing container storage into keyed `{key, value}` rows.
///
/// An existing `Value::Array` promotes each element into an unkeyed row
/// `(Value::Null, item)`; any non-container resets to an empty row list.
pub(super) fn promote_to_keyed_rows(value: Value) -> Vec<(Value, Value)> {
    match value {
        Value::Map(rows) => rows,
        Value::Array(items) => items.into_iter().map(|item| (Value::Null, item)).collect(),
        _ => Vec::new(),
    }
}

fn keyed_storage_cost(value: &Value, depth: usize, cost: &mut usize) -> bool {
    if depth >= script_expr::MAX_CONFIG_DEPTH {
        return false;
    }
    match value {
        Value::Array(items) => {
            *cost += items.len();
            items
                .iter()
                .all(|item| keyed_storage_cost(item, depth + 1, cost))
        }
        Value::Map(rows) => {
            *cost += rows.len();
            rows.iter().all(|(k, v)| {
                keyed_storage_cost(k, depth + 1, cost) && keyed_storage_cost(v, depth + 1, cost)
            })
        }
        Value::IdentifierMap(map) => map.entries().all(|(_, v)| {
            *cost += 1;
            keyed_storage_cost(v, depth + 1, cost)
        }),
        _ => true,
    }
}

impl<'graph, 'world, 'machine> Vm<'graph, 'world, 'machine> {
    /// Validate bounded nesting depth, work budget, wire capacity, and compact
    /// wire encoding before committing keyed map storage.
    pub(super) fn validate_keyed_storage(
        &mut self,
        site: Site,
        next: &Value,
    ) -> Result<bool, InitFault> {
        if let Value::Map(rows) = next {
            if rows.len() >= usize::from(u16::MAX) {
                self.report(
                    site,
                    Issue::UnsupportedField("array insertion map exceeds wire count"),
                );
                return Ok(false);
            }
        }
        let mut cost = 0;
        if !keyed_storage_cost(next, 0, &mut cost) {
            self.report(site, Issue::Expression(EvalError::NestingExceeded));
            return Ok(false);
        }
        self.machine.work_left =
            self.machine
                .work_left
                .checked_sub(cost)
                .ok_or(InitFault::WorkBudget {
                    limit: self.machine.max_work,
                    operation: "array insertion keyed row storage",
                })?;
        if crate::script_wire::write_value(
            &mut orpheus_wire::bits::BitWriter::new(),
            next,
            crate::script_wire::ValueEncoding::Compact,
        )
        .is_err()
        {
            self.report(
                site,
                Issue::UnsupportedField("array insertion keyed wire value"),
            );
            return Ok(false);
        }
        Ok(true)
    }

    /// Merge one `(key, value)` row into keyed storage using `CMP-V08` key
    /// equality (`script_expr::equal`), retaining the first matching key and
    /// deterministic row order.
    pub(super) fn merge_keyed_row(
        &mut self,
        rows: &mut Vec<(Value, Value)>,
        key: Value,
        value: Value,
        unique: bool,
        index: Option<&mut usize>,
    ) -> Result<(), InitFault> {
        if is_set_array_key(&key) {
            for (existing_key, existing_value) in rows.iter_mut() {
                self.spend("array insertion equality")?;
                if is_set_array_key(existing_key) && equal(existing_key, &key) {
                    *existing_value = value;
                    return Ok(());
                }
            }
        } else if unique {
            for (_, existing_value) in rows.iter() {
                self.spend("array insertion equality")?;
                if equal(existing_value, &value) {
                    return Ok(());
                }
            }
        }
        if let Some(slot) = index.filter(|slot| **slot < rows.len()) {
            for _ in *slot..rows.len() {
                self.spend("array insertion ordered shift")?;
            }
            rows.insert(*slot, (key, value));
            *slot += 1;
        } else {
            rows.push((key, value));
        }
        Ok(())
    }

    /// Execute keyed single-row array insertion (`m_key` set on `ArrayAdd`).
    ///
    /// Index and `m_addOnlyIfUnique` are ignored when `m_key` is set, matching
    /// OpenWatch `0x1b6b7fb..0x1b6b96e`. `m_value` is evaluated once as a single
    /// entry defaulting to `Value::Integer(0)`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::script_init) fn insert_array_keyed(
        &mut self,
        id: u16,
        node: &Node,
        caller: Option<StateKey>,
        target: crate::script_init::machine::VarKey,
        key: Value,
        source: &Json,
        depth: usize,
    ) -> Result<bool, InitFault> {
        if self
            .machine
            .links
            .get(&target)
            .is_some_and(|links| !links.is_empty())
        {
            self.report(
                self.site(id, node),
                Issue::UnsupportedField("array insertion linked variable checkpoint"),
            );
            return Ok(false);
        }
        let site = self.site(id, node);
        let before = self.machine.value(target, None);
        let diagnostics = self.machine.snapshot.diagnostics.len();
        let Some(entry) = self.array_scalar(id, node, source, caller, Value::Integer(0)) else {
            return Ok(false);
        };
        if self.machine.snapshot.diagnostics.len() != diagnostics {
            return Ok(false);
        }
        let mut rows = promote_to_keyed_rows(stored(&self.machine.snapshot, target));
        self.merge_keyed_row(&mut rows, key, entry, false, None)?;
        let len = rows.len();
        let next = Value::Map(rows);
        if !self.validate_keyed_storage(site, &next)? {
            return Ok(false);
        }
        for _ in 0..len {
            self.spend("array insertion publication")?;
        }
        self.set_base(target, next);
        self.notify_value(target, &before, None)?;
        if len > ARRAY_INSERT_NATIVE_LIMIT {
            self.report(
                site,
                Issue::UnsupportedField("array insertion native limit diagnostic"),
            );
            return Ok(false);
        }
        self.follow(id, node, "m_outPlug", caller, depth)?;
        Ok(true)
    }
}
