#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};

use crate::bits::{BitError, BitReader, BitWriter};
use crate::script_graph::GraphStore;
use crate::script_init::Snapshot;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
pub(crate) struct Descriptor {
    pub graph: u32,
    pub source: Option<u32>,
    pub parent: Option<(u16, u16)>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum IdentityError {
    OutOfSequence { first: u32, applied: u32 },
    ReintroducedRemoved(u16),
    ConflictingDescriptor(u16),
    UnknownUpdate(u16),
    Truncated,
    Unsupported,
    Length,
    MissingCreate(u32),
    MissingSource(u16, u32),
    MissingParent(u16, u16),
    InvalidState(u16, u16),
    LocalScope(u16, u16),
    PendingGraph(u32),
    PendingParent(u16, u16),
    WrongChild(u16, u32),
    ParentCycle(u16),
    UnknownDefinition(u32),
    UnknownPlacement(u32),
    MissingCapability(u32, u8),
}

impl From<BitError> for IdentityError {
    fn from(error: BitError) -> Self {
        match error {
            BitError::EndOfStream { .. } | BitError::InvalidRange { .. } => Self::Truncated,
            _ => Self::Unsupported,
        }
    }
}

type Read<T> = Result<T, IdentityError>;

fn require(condition: bool) -> Read<()> {
    condition.then_some(()).ok_or(IdentityError::Unsupported)
}

fn window<'a>(data: &'a [u8], bits: &mut BitReader<'a>, width: usize) -> Read<BitReader<'a>> {
    if width > bits.left() {
        return Err(IdentityError::Truncated);
    }
    let start = bits.position();
    let end = start + width;
    *bits = BitReader::with_range(data, end, start + bits.left())?;
    Ok(BitReader::with_range(data, start, end)?)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DecodedAction {
    pub stamp: u32,
    pub target: u16,
    pub pos: u16,
    pub raw_index: u64,
    pub bits_consumed: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct IdentityReader {
    live: BTreeMap<u16, Descriptor>,
    removed: BTreeSet<u16>,
    last: u32,
}

impl IdentityReader {
    pub(crate) fn was_removed(&self, id: u16) -> bool {
        self.removed.contains(&id)
    }

    fn descriptor(reader: &mut BitReader<'_>) -> Read<Descriptor> {
        let graph = reader.bits(16)? as u32;
        let source = if reader.bit()? {
            Some(reader.entity_id()?.ok_or(IdentityError::Unsupported)?)
        } else {
            None
        };
        require(!reader.bit()?)?;
        let parent = if reader.bit()? {
            Some((
                u16::try_from(reader.w_var()?).map_err(|_| IdentityError::Unsupported)?,
                u16::try_from(reader.w_var()?).map_err(|_| IdentityError::Unsupported)?,
            ))
        } else {
            None
        };
        require(!reader.bit()?)?;
        Ok(Descriptor {
            graph,
            source,
            parent,
        })
    }

    // this models increasing cumulative chunk numbers for one monotonic-ID VM lease.
    pub(crate) fn apply(
        &mut self,
        chunk: &BitWriter,
        baseline: bool,
        owner: bool,
    ) -> Result<(), IdentityError> {
        let data = chunk.as_bytes();
        let mut reader = BitReader::with_range(data, 0, chunk.bit_len())?;
        let mut staged = self.clone();
        let full = staged.chunk(data, &mut reader, owner)?;
        require(full == baseline && reader.left() == 0)?;
        *self = staged;
        Ok(())
    }

    // Limit this probe to the descriptor table. F-N15 separately validates
    // variable payloads. A table must never read into the next entity record.
    fn chunk<'a>(&mut self, data: &'a [u8], bits: &mut BitReader<'a>, owner: bool) -> Read<bool> {
        let first = bits.w_u32()?;
        let baseline = first == 0;
        let last = first
            .checked_add(bits.w_var()?)
            .ok_or(IdentityError::Length)?;
        require(!bits.bit()?)?;
        let width = bits.w_var()? as usize;
        let mut reader = window(data, bits, width)?;
        if last <= self.last {
            return Ok(baseline);
        }
        if first > self.last.saturating_add(1) || (!baseline && self.last == 0) {
            return Err(IdentityError::OutOfSequence {
                first,
                applied: self.last,
            });
        }
        require(!reader.bit()?)?;
        let is_owner = reader.bit()?;
        require(is_owner == (!baseline && owner))?;
        if is_owner {
            reader.bit()?; // initial owner or correction
            require(reader.w_var()? != 0)?;
            let body_width = reader.w_var()? as usize;
            reader = window(data, &mut reader, body_width)?;
        }
        require(!baseline || self.live.is_empty())?;
        let mut id = 0_u16;
        loop {
            let step = reader.w_u16()?;
            if step == 0 {
                break;
            }
            id = id.checked_add(step).ok_or(IdentityError::Length)?;
            if !baseline && reader.bit()? {
                self.live.remove(&id);
                self.removed.insert(id);
            } else if baseline || reader.bit()? {
                let descriptor = Self::descriptor(&mut reader)?;
                if self.removed.contains(&id) {
                    return Err(IdentityError::ReintroducedRemoved(id));
                }
                if let Some(previous) = self.live.get(&id) {
                    if *previous != descriptor {
                        return Err(IdentityError::ConflictingDescriptor(id));
                    }
                } else {
                    self.live.insert(id, descriptor);
                }
            } else if !self.live.contains_key(&id) {
                return Err(IdentityError::UnknownUpdate(id));
            }
        }
        self.last = last;
        Ok(baseline)
    }

    pub(crate) fn verify(&self, snapshot: &Snapshot, graphs: &GraphStore) {
        let expected: BTreeMap<_, _> = snapshot
            .instances
            .iter()
            .filter(|(_, instance)| !instance.is_server_only())
            .map(|(&id, instance)| {
                (
                    id,
                    Descriptor {
                        graph: instance.graph,
                        source: instance.source_entity,
                        parent: instance.parent,
                    },
                )
            })
            .collect();
        assert_eq!(self.live, expected);
        for (&id, descriptor) in &self.live {
            if let Some((parent, state)) = descriptor.parent {
                let graph = self
                    .live
                    .get(&parent)
                    .expect("descriptor points to absent parent")
                    .graph;
                assert_ne!(id, parent);
                assert!(
                    graphs
                        .graph(graph)
                        .unwrap()
                        .state(usize::from(state))
                        .is_some(),
                    "invalid attachment {parent}:{state}"
                );
            }
            let mut visited = BTreeSet::new();
            let mut current = id;
            while let Some((parent, _)) = self.live[&current].parent {
                assert!(visited.insert(current), "cyclic parent chain at {current}");
                current = parent;
            }
        }
    }
}

// Synthetic map inventory, independent of the create flags emitted by world.
#[derive(serde::Deserialize)]
pub(crate) struct Inventory {
    pub definitions: BTreeMap<u32, BTreeSet<u8>>,
    pub placements: BTreeSet<u32>,
    pub literal_mount_classes: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Lease {
    capabilities: BTreeSet<u8>,
    scripts: IdentityReader,
}

impl Lease {
    fn check(&self, wire: u32, index: u8) -> Read<()> {
        self.capabilities
            .contains(&index)
            .then_some(())
            .ok_or(IdentityError::MissingCapability(wire, index))
    }

    fn create(bits: &mut BitReader<'_>, wire: u32, inventory: &Inventory) -> Read<Self> {
        if bits.bit()? {
            let index = bits.bits(32)? as u32;
            if !inventory.placements.contains(&index) {
                return Err(IdentityError::UnknownPlacement(index));
            }
            require(!bits.bit()?)?; // Retain the map transform.
            return Ok(Self::default());
        }
        let definition = bits.guid_index()?;
        let capabilities = inventory
            .definitions
            .get(&definition)
            .ok_or(IdentityError::UnknownDefinition(definition))?
            .clone();
        let lease = Self {
            capabilities,
            ..Self::default()
        };
        let flags = bits.bits(8)?;
        require(flags & !0x0e == 0)?;
        if flags & 2 != 0 {
            lease.check(wire, 28)?;
        }
        let transform = if flags & 8 != 0 { 7 } else { 0 };
        let scale = if flags & 12 != 0 { 3 } else { 0 };
        for _ in 0..transform + scale {
            require(bits.f32()?.is_finite())?;
        }
        if flags & 2 != 0 {
            // Fixture movement has no flags, frame offset, inputs or angles.
            // Each position axis has a full-width signed 24-bit selector.
            require(bits.bits(16)? == 0)?;
            for _ in 0..3 {
                require(bits.bits(4)? == 9)?;
                bits.signed(24)?;
            }
            // No velocity, parent, spring deltas or falling state.
            require(bits.bits(16)? == 0)?;
        }
        Ok(lease)
    }

    fn components(&self, bits: &mut BitReader<'_>, wire: u32) -> Read<()> {
        for _ in 0..bits.bits(8)? {
            let index = bits.bits(8)? as u8;
            self.check(wire, index)?;
            bits.align();
            // Only the synthetic single-entity-field component is modelled.
            require(index == 72 && bits.bits(8)? == 1)?;
            match bits.bits(8)? {
                0 => (),
                1 => {
                    bits.bits(32)?;
                }
                _ => return Err(IdentityError::Unsupported),
            }
        }
        require(bits.left() == 0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CreateReader {
    entities: BTreeMap<u32, Lease>,
}

impl CreateReader {
    pub fn descriptors(&self, wire: u32) -> &BTreeMap<u16, Descriptor> {
        &self.entities[&wire].scripts.live
    }

    // Tick is read from the world frame. One malformed record rejects the
    // entire candidate, including earlier creates and descriptor removals.
    pub fn receive(
        &mut self,
        data: &[u8],
        owner: bool,
        inventory: &Inventory,
        graphs: &GraphStore,
    ) -> Result<(), (Option<u32>, IdentityError)> {
        let mut bits = BitReader::new(data);
        let tick = bits
            .var_a()
            .map_err(|error| (None, IdentityError::from(error)))?;
        let mut staged = self.clone();
        staged
            .records(data, bits, owner, inventory, graphs)
            .map_err(|error| (Some(tick), error))?;
        *self = staged;
        Ok(())
    }

    fn records<'a>(
        &mut self,
        data: &'a [u8],
        mut bits: BitReader<'a>,
        owner: bool,
        inventory: &Inventory,
        graphs: &GraphStore,
    ) -> Read<()> {
        require(!bits.bit()?)?; // Empty message channel.
        bits.var_a()?; // ACK
        require(bits.bits(7)? == 0x20)?; // No ping or fractures.
        for _ in 0..bits.bits(7)? {
            let wire = bits.entity_id()?.ok_or(IdentityError::Unsupported)?;
            require(bits.bits(2)? == 3)?;
            if bits.bit()? {
                require(!bits.bit()?)?;
                let lease = self
                    .entities
                    .get_mut(&wire)
                    .ok_or(IdentityError::MissingCreate(wire))?;
                lease.scripts.chunk(data, &mut bits, owner)?;
                self.check_tree(wire, graphs, inventory)?;
            }
            if !bits.bit()? {
                continue;
            }
            // Empty channel 2, no standalone movement, one operation.
            require(bits.bits(5)? == 0b10100)?;
            let op = bits.bits(2)?;
            if op == 3 {
                self.entities
                    .remove(&wire)
                    .ok_or(IdentityError::MissingCreate(wire))?;
            } else {
                let width = bits.bits(14)? as usize;
                let mut record = window(data, &mut bits, width)?;
                if op == 1 {
                    let lease = Lease::create(&mut record, wire, inventory)?;
                    self.entities.insert(wire, lease);
                } else {
                    require(op == 2)?;
                }
                self.entities
                    .get(&wire)
                    .ok_or(IdentityError::MissingCreate(wire))?
                    .components(&mut record, wire)?;
            }
            require(!bits.bit()?)?;
        }
        require(bits.left() < 8 && bits.bits(bits.left())? == 0)
    }

    fn check_tree(&self, wire: u32, graphs: &GraphStore, inventory: &Inventory) -> Read<()> {
        let live = self.descriptors(wire);
        for (&id, descriptor) in live {
            if let Some(source) = descriptor.source {
                if !self.entities.contains_key(&source) {
                    return Err(IdentityError::MissingSource(id, source));
                }
            }
            if graphs.graph(descriptor.graph).is_none() {
                return Err(IdentityError::PendingGraph(descriptor.graph));
            }
            let Some((parent, state)) = descriptor.parent else {
                continue;
            };
            let parent_graph = live
                .get(&parent)
                .ok_or(IdentityError::MissingParent(id, parent))?
                .graph;
            let graph = graphs
                .graph(parent_graph)
                .ok_or(IdentityError::PendingGraph(parent_graph))?;
            let node = graph
                .state(usize::from(state))
                .ok_or(IdentityError::InvalidState(parent, state))?;
            if !node.is_networked() {
                return Err(IdentityError::LocalScope(parent, state));
            }
            // A graph-shaped field alone does not establish a wire mount.
            if !inventory.literal_mount_classes.contains(&node.class) {
                return Err(IdentityError::PendingParent(parent, state));
            }
            let asset = node
                .subscript_graph_asset()
                .ok_or(IdentityError::PendingParent(parent, state))?;
            if u32::from(asset as u16) != descriptor.graph {
                return Err(IdentityError::WrongChild(id, descriptor.graph));
            }
            let mut seen = BTreeSet::new();
            let mut current = id;
            while let Some((next, _)) = live.get(&current).and_then(|d| d.parent) {
                if !seen.insert(current) {
                    return Err(IdentityError::ParentCycle(current));
                }
                current = next;
            }
        }
        Ok(())
    }
}

impl IdentityReader {
    /// Independently read back the action-stream section of a delta chunk
    /// (for graphs without variable/state payloads) and resolve each entry
    /// to its canonical `GraphNode` via RID (owner) or remote slot (observer).
    pub(crate) fn read_delta_actions(
        &self,
        chunk: &BitWriter,
        owner: bool,
        graphs: &GraphStore,
    ) -> Read<Vec<DecodedAction>> {
        let data = chunk.as_bytes();
        let mut bits = BitReader::with_range(data, 0, chunk.bit_len())?;
        let first = bits.w_u32()?;
        let _last = first
            .checked_add(bits.w_var()?)
            .ok_or(IdentityError::Length)?;
        require(first != 0 && !bits.bit()?)?;
        let width = bits.w_var()? as usize;
        let mut reader = window(data, &mut bits, width)?;
        require(bits.left() == 0)?;

        require(!reader.bit()?)?;
        let is_owner = reader.bit()?;
        require(is_owner == owner)?;
        if is_owner {
            reader.bit()?;
            require(reader.w_var()? != 0)?;
            let body_width = reader.w_var()? as usize;
            let _body = window(data, &mut reader, body_width)?;
            require(!reader.bit()?)?;
        } else {
            self.skip_empty_delta_body(&mut reader)?;
        }
        self.decode_action_stream(data, &mut reader, owner, graphs)
    }

    fn skip_empty_delta_body(&self, body: &mut BitReader<'_>) -> Read<()> {
        let mut id = 0_u16;
        loop {
            let step = body.w_u16()?;
            if step == 0 {
                break;
            }
            id = id.checked_add(step).ok_or(IdentityError::Length)?;
            require(!body.bit()?)?; // not removed
            require(!body.bit()?)?; // descriptor unchanged
            if !self.live.contains_key(&id) {
                return Err(IdentityError::UnknownUpdate(id));
            }
        }
        require(!body.bit()?)?; // no entity variables
        Ok(())
    }

    pub(crate) fn decode_action_stream<'a>(
        &self,
        data: &'a [u8],
        reader: &mut BitReader<'a>,
        owner: bool,
        graphs: &GraphStore,
    ) -> Read<Vec<DecodedAction>> {
        let mut out = Vec::new();
        if !reader.bit()? {
            require(reader.bits(2)? == 0 && reader.left() == 0)?;
            return Ok(out);
        }
        let stamp = reader.w_u32()?;
        let entries_len = reader.w_var()? as usize;
        let mut entries = window(data, reader, entries_len)?;
        require(!reader.bit()?)?; // single frame group
        require(reader.bits(2)? == 0 && reader.left() == 0)?;

        while entries.left() > 0 {
            let kind = entries.bits(2)?;
            if kind == 0 {
                break;
            }
            require(kind == 1)?;
            let entry_bits = entries.bits(8)? as usize;
            let start_left = entries.left();
            require(entries.bit()?)?;
            let target = entries.w_u16()?;
            let descriptor = self
                .live
                .get(&target)
                .ok_or(IdentityError::UnknownUpdate(target))?;
            let graph = graphs
                .graph(descriptor.graph)
                .ok_or(IdentityError::PendingGraph(descriptor.graph))?;
            let index_width = if owner {
                usize::from(graph.header.nodes_bits)
            } else {
                usize::from(graph.header.remote_bits)
            };
            let raw_index = entries.bits(index_width)?;
            let consumed = 8 + (start_left - entries.left());
            if consumed != entry_bits {
                return Err(IdentityError::Unsupported);
            }
            let node = if owner {
                u16::try_from(raw_index)
                    .ok()
                    .and_then(|rid| graph.by_rid(rid))
            } else {
                usize::try_from(raw_index)
                    .ok()
                    .and_then(|remote| graph.remote_node(remote))
            }
            .filter(|node| node.is_action() && node.is_networked() && node.remote >= 0)
            .ok_or(IdentityError::UnknownDefinition(u32::from(target)))?;
            out.push(DecodedAction {
                stamp,
                target,
                pos: node.pos,
                raw_index,
                bits_consumed: consumed,
            });
        }
        require(entries.left() == 0)?;
        Ok(out)
    }
}

#[cfg(test)]
mod action_view_tests {
    use super::*;
    use crate::{
        script_codecs::CodecTable,
        script_init::{FrameAction, FrameCallout},
        script_snapshot_wire::{
            FIXTURE_CODECS, ProjectedInstance, ProjectedSnapshot, SnapshotEncoder, View,
        },
        script_stream::{BodyStream, DeltaKind},
    };
    use serde_json::json;

    #[test]
    fn action_stream_owner_and_observer_readback_contract() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/action-view-index-v1.json"
        ))
        .expect("parse action-view-index-v1.json");
        let nodes_bits = fixture["nodes_bits"].as_u64().unwrap();
        let remote_bits = fixture["remote_bits"].as_u64().unwrap();
        let actions = fixture["actions"].as_array().unwrap();
        let expected = &fixture["expected"];

        let mut nodes = vec![json!({
            "pos": 0, "uid": 0, "rid": 0, "remote": -1, "state": null,
            "client_only": 0, "server_only": 0,
            "class": "STUStatescriptEntry",
            "fields": {}
        })];
        // Pad positions 1..=2 so pos, rid, and remote are all unequal.
        for pad in 1..=2 {
            nodes.push(json!({
                "pos": pad, "uid": pad, "rid": pad, "remote": -1, "state": null,
                "client_only": 0, "server_only": 0,
                "class": "STUStatescriptEntry",
                "fields": {}
            }));
        }
        let mut remote_table: Vec<serde_json::Value> = vec![serde_json::Value::Null; 4];
        for action in actions {
            let pos = action["pos"].as_u64().unwrap() as usize;
            let rid = action["rid"].as_u64().unwrap();
            let remote = action["remote"].as_u64().unwrap() as usize;
            remote_table[remote] = json!(pos);
            nodes.push(json!({
                "pos": pos, "uid": pos, "rid": rid, "remote": remote, "state": null,
                "client_only": 0, "server_only": 0,
                "class": "STUStatescriptActionEffect",
                "fields": { "m_ADEB6E05": 1 }
            }));
        }

        let bundle = json!({
            "version": 1,
            "missing": [],
            "bodies": {},
            "graphs": [{
                "index": 1,
                "header": {
                    "m_nodesBitCount": nodes_bits,
                    "m_statesBitCount": 1,
                    "m_remoteSyncNodesBitCount": remote_bits,
                    "m_syncVarsBitCount": 1
                },
                "fields": {},
                "containers": {},
                "items": nodes.len(),
                "unknown_nodes": [],
                "states": [],
                "entries": [0],
                "remote": remote_table,
                "sync_vars": [],
                "nodes": nodes
            }]
        });
        let graphs = GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap();
        let codecs = CodecTable::from_json(FIXTURE_CODECS).unwrap();
        let encoder = SnapshotEncoder::new(&graphs, &codecs);

        let mut base_snap = ProjectedSnapshot::scene(0xa000_0001, Default::default());
        base_snap.instances.insert(
            1,
            std::sync::Arc::new(ProjectedInstance {
                graph: 1,
                parent: None,
                source_entity: None,
                start_ms: 0,
                states: Default::default(),
                variables: Default::default(),
                events: Default::default(),
                revision: 1,
                variables_revision: 1,
                time_dependent: false,
            }),
        );

        let encode_and_read = |view: View, kind: DeltaKind, owner: bool| -> Vec<DecodedAction> {
            let mut snap = base_snap.clone();
            snap.view = view;
            let mut stream = BodyStream::new(0xa000_0001);
            let full = encoder.queue_full(&mut stream, &snap).unwrap();
            stream.create_arrived();
            assert!(stream.arrived(full.last).advanced);

            let mut reader = IdentityReader::default();
            reader
                .apply(full.update.chunk.as_ref().unwrap(), true, owner)
                .unwrap();

            snap.callouts = actions
                .iter()
                .map(|a| FrameAction {
                    callout: FrameCallout {
                        serial: a["serial"].as_u64().unwrap() as u32,
                        instance: 1,
                        position: a["pos"].as_u64().unwrap() as u16,
                    },
                    values: Default::default(),
                })
                .collect();
            let delta = encoder
                .queue_delta(&mut stream, &snap, kind, 16)
                .unwrap()
                .unwrap();
            reader
                .read_delta_actions(delta.update.chunk.as_ref().unwrap(), owner, &graphs)
                .unwrap()
        };

        let owner_actions = encode_and_read(View::Owner, DeltaKind::InitialOwner(1), true);
        let observer_actions =
            encode_and_read(View::Observer, DeltaKind::Observer { resend: false }, false);

        let want_positions: Vec<u16> =
            serde_json::from_value(expected["reconstructed_positions"].clone()).unwrap();
        let want_owner_raw: Vec<u64> =
            serde_json::from_value(expected["owner_raw_indices"].clone()).unwrap();
        let want_observer_raw: Vec<u64> =
            serde_json::from_value(expected["observer_raw_indices"].clone()).unwrap();

        assert_eq!(
            owner_actions.iter().map(|a| a.pos).collect::<Vec<_>>(),
            want_positions
        );
        assert_eq!(
            observer_actions.iter().map(|a| a.pos).collect::<Vec<_>>(),
            want_positions
        );
        assert_eq!(
            owner_actions
                .iter()
                .map(|a| a.raw_index)
                .collect::<Vec<_>>(),
            want_owner_raw
        );
        assert_eq!(
            observer_actions
                .iter()
                .map(|a| a.raw_index)
                .collect::<Vec<_>>(),
            want_observer_raw
        );

        // Negative: unknown instance, wrong remote slot, and truncated/wrong bit width.
        let reader = {
            let mut snap = base_snap.clone();
            snap.view = View::Observer;
            let mut stream = BodyStream::new(0xa000_0001);
            let full = encoder.queue_full(&mut stream, &snap).unwrap();
            let mut r = IdentityReader::default();
            r.apply(full.update.chunk.as_ref().unwrap(), true, false)
                .unwrap();
            r
        };
        let encode_raw_stream = |target: u16, raw_idx: u64, width: usize| -> BitWriter {
            let mut entry = BitWriter::new();
            entry.bit(true);
            entry.w_u16(target);
            entry.bits(raw_idx, width).unwrap();
            let mut entries = BitWriter::new();
            entries.bits(1, 2).unwrap();
            entries.bits((8 + entry.bit_len()) as u64, 8).unwrap();
            entries.append(&entry);
            let mut out = BitWriter::new();
            out.bit(true);
            out.w_u32(1);
            out.w_var(entries.bit_len() as u32);
            out.append(&entries);
            out.bit(false);
            out.bits(0, 2).unwrap();
            out
        };
        let bad_target = encode_raw_stream(99, 1, remote_bits as usize);
        let mut br = BitReader::with_range(bad_target.as_bytes(), 0, bad_target.bit_len()).unwrap();
        assert_eq!(
            reader.decode_action_stream(bad_target.as_bytes(), &mut br, false, &graphs),
            Err(IdentityError::UnknownUpdate(99))
        );

        let bad_remote = encode_raw_stream(1, 3, remote_bits as usize);
        let mut br = BitReader::with_range(bad_remote.as_bytes(), 0, bad_remote.bit_len()).unwrap();
        assert_eq!(
            reader.decode_action_stream(bad_remote.as_bytes(), &mut br, false, &graphs),
            Err(IdentityError::UnknownDefinition(1))
        );

        let bad_width = encode_raw_stream(1, 1, (remote_bits + 2) as usize);
        let mut br = BitReader::with_range(bad_width.as_bytes(), 0, bad_width.bit_len()).unwrap();
        assert_eq!(
            reader.decode_action_stream(bad_width.as_bytes(), &mut br, false, &graphs),
            Err(IdentityError::Unsupported)
        );

        // Boundary: late joiner via queue_full does not replay already-applied actions.
        let mut late_snap = base_snap;
        late_snap.view = View::Observer;
        late_snap.callouts = actions
            .iter()
            .map(|a| FrameAction {
                callout: FrameCallout {
                    serial: a["serial"].as_u64().unwrap() as u32,
                    instance: 1,
                    position: a["pos"].as_u64().unwrap() as u16,
                },
                values: Default::default(),
            })
            .collect();
        let mut late_stream = BodyStream::new(0xa000_0001);
        let late_full = encoder.queue_full(&mut late_stream, &late_snap).unwrap();
        late_stream.create_arrived();
        assert!(late_stream.arrived(late_full.last).advanced);
        let replayed = encoder
            .queue_delta(
                &mut late_stream,
                &late_snap,
                DeltaKind::Observer { resend: false },
                16,
            )
            .unwrap()
            .is_some();
        assert_eq!(
            replayed,
            expected["late_join_replays_actions"].as_bool().unwrap()
        );
    }
}
