//! An independent, variable-only receiver for the synthetic 104319 graph below.
//! It shares primitive bit reads, never a script writer, with the system under test.
//! Unmodelled state, binding and event forms fail closed.
//!
//! Design references: OpenWatch Team (C) 2026, LicenseRef-OpenWatch-Snapshot-1.0,
//! snapshot manifest 366cb280e140513aee02d305fe150eb81956c6e9faa1560e4eb38d1d40f31ef1,
//! internal/game/script/{decode/frame.go,decode/value.go,codecs/layout.go} and
//! internal/game/server/servertest/movement.go (conditional fields, ordered
//! identifier entries and staging against the last committed picture).

use std::{collections::BTreeMap, sync::Arc};

use orpheus::{
    bits::{BitError, BitReader, BitWriter},
    script_codecs::CodecTable,
    script_graph::GraphStore,
    script_init::{Component, EmptyWorld, MAX_INIT_WORK, Root},
    script_snapshot_wire::{FIXTURE_CODECS, SnapshotEncoder, View},
    script_stream::{BodyStream, DeltaKind, ScriptChunk, Stream, StreamError},
    script_wire::{self, Instance, InstanceVariableDelta, Layout, Value, Variables},
};
use serde::Deserialize;
use serde_json::{Value as Json, json};

type Table = BTreeMap<u32, Json>;

#[derive(Deserialize)]
struct Input {
    bundle: Json,
    entities: [u32; 2],
    commands: [u32; 2],
    private: [i64; 3],
    public: [i64; 3],
    ordered: [Vec<(u16, i64)>; 3],
}

#[derive(Deserialize)]
struct Expected {
    owner: [Table; 3],
    observer: [Table; 3],
    ordered: [Json; 3],
}

#[derive(Deserialize)]
struct Case {
    schema_version: u32,
    case_id: String,
    evidence: String,
    input: Input,
    expected: Expected,
}

fn contract() -> Case {
    let case: Case = serde_json::from_str(include_str!(
        "../../../fixtures/behavior/script-reader-observation-v1.json"
    ))
    .unwrap();
    assert_eq!(case.schema_version, 1);
    assert_eq!(case.case_id, "script-reader-observation.synthetic.v1");
    assert_eq!(case.evidence, "synthetic-rust");
    case
}

#[derive(Debug, PartialEq)]
enum Fault {
    Bits(BitError),
    Length,
    MissingDescriptor,
    Unsupported,
    ValueTag,
    Order,
    WrongPeer,
}

impl From<BitError> for Fault {
    fn from(error: BitError) -> Self {
        Self::Bits(error)
    }
}

type Read<T> = Result<T, Fault>;

fn require(condition: bool) -> Read<()> {
    condition.then_some(()).ok_or(Fault::Unsupported)
}

fn value(bits: &mut BitReader<'_>, nested: bool) -> Read<Json> {
    Ok(match bits.bits(4)? {
        0 => json!(bits.bit()?),
        1 => json!(bits.bits(4)?),
        2 => json!(bits.signed(8)?),
        3 => json!(bits.signed(16)?),
        4 => json!(bits.signed(32)?),
        15 if !nested => {
            match bits.bits(3)? {
                3 => return Ok(Json::Null),
                6 => (),
                _ => return Err(Fault::ValueTag),
            }
            let count = bits.w_u16()?;
            require(bits.bit()? && (count == 0 || !bits.bit()?))?;
            let mut pairs = Vec::new();
            for index in 0..count {
                if index == 0 || bits.bit()? {
                    let key = bits.bits(16)?;
                    pairs.push(json!([key, value(bits, true)?]));
                }
            }
            Json::Array(pairs)
        }
        _ => return Err(Fault::ValueTag),
    })
}

fn variable(bits: &mut BitReader<'_>, table: &mut Table, key: u32) -> Read<()> {
    let datum = value(bits, false)?;
    require(!bits.bit()?)?; // No binding sources in this graph.
    if datum.is_null() {
        table.remove(&key);
    } else {
        table.insert(key, datum);
    }
    Ok(())
}

fn variables(bits: &mut BitReader<'_>, table: &mut Table) -> Read<()> {
    if bits.bit()? {
        loop {
            let key = bits.w_var()?;
            if key == 0 {
                break;
            }
            variable(bits, table, key)?;
        }
    }
    Ok(())
}

// The synthetic schema is fixed independently of the encoder's compiled layout.
// Its two instance-scope declarations are in slot order, with no state letters.
const GRAPH: u16 = 161;
const PRIVATE: u32 = 71;
const PUBLIC: u32 = 72;
const INSTANCE: u16 = 17;

#[derive(Clone, Debug, Default, PartialEq)]
struct Picture {
    host: Table,
    instances: BTreeMap<u16, Table>,
}

fn step(bits: &mut BitReader<'_>, id: &mut u16) -> Read<bool> {
    let delta = bits.w_u16()?;
    *id = id.checked_add(delta).ok_or(Fault::Order)?;
    Ok(delta != 0)
}

impl Picture {
    fn body(&mut self, bits: &mut BitReader<'_>, full: bool, owner: bool) -> Read<()> {
        let mut changed = Vec::new();
        let mut id = 0;
        while step(bits, &mut id)? {
            if !full && bits.bit()? {
                self.instances.remove(&id);
                continue;
            }
            if full || bits.bit()? {
                require(bits.bits(16)? == u64::from(GRAPH))?;
                require(bits.bits(4)? == 0)?; // Local origin, no parent or proxy.
                self.instances.insert(id, Table::new());
            } else if !self.instances.contains_key(&id) {
                return Err(Fault::MissingDescriptor);
            }
            changed.push(id);
        }
        variables(bits, &mut self.host)?;
        for id in changed {
            let vars = self
                .instances
                .get_mut(&id)
                .ok_or(Fault::MissingDescriptor)?;
            if full {
                // In a full frame each present value immediately follows its flag.
                for key in [PRIVATE, PUBLIC] {
                    if bits.bit()? {
                        variable(bits, vars, key)?;
                    }
                }
            } else {
                // Deltas send the entire sparse mask before the first value.
                let mask = bits.bits(2)?;
                for (slot, key) in [PRIVATE, PUBLIC].into_iter().enumerate() {
                    if mask & (1 << slot) != 0 {
                        variable(bits, vars, key)?;
                    }
                }
            }
            variables(bits, vars)?;
            if full && owner {
                require(bits.bits(2)? == 3)?;
            }
        }
        if owner && !full && bits.bit()? {
            let mut timer_id = 0;
            loop {
                require(!bits.bit()?)?;
                if !step(bits, &mut timer_id)? {
                    break;
                }
                require(self.instances.contains_key(&timer_id) && bits.bits(2)? == 3)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Receiver {
    last: u32,
    command: Option<u32>,
    corrected: bool,
    picture: Picture,
}

fn payload(chunk: &ScriptChunk) -> &BitWriter {
    chunk.update.chunk.as_ref().unwrap()
}

impl Receiver {
    // Entity generation is an envelope fact. Packet numbers do not index the
    // picture, and CmFD is a command clock independent of the chunk window.
    fn apply(&mut self, chunk: &ScriptChunk, peer: (u32, u32), generation: u32) -> Read<bool> {
        if (chunk.update.entity, generation) != peer {
            return Err(Fault::WrongPeer);
        }
        let wire = payload(chunk);
        self.receive(wire.as_bytes(), wire.bit_len())
    }

    fn receive(&mut self, data: &[u8], len: usize) -> Read<bool> {
        let mut bits = BitReader::with_range(data, 0, len)?;
        let first = bits.w_u32()?;
        let last = first.checked_add(bits.w_var()?).ok_or(Fault::Order)?;
        require(!bits.bit()?)?;
        if bits.w_var()? as usize != bits.left() {
            return Err(Fault::Length);
        }
        if last <= self.last {
            return Ok(false);
        }
        if first > self.last.saturating_add(1) || (first != 0 && self.last == 0) {
            return Err(Fault::Order);
        }

        let full = first == 0;
        let mut next = if full { Self::default() } else { self.clone() };
        require(!bits.bit()?)?;
        let owner = bits.bit()?;
        if owner {
            next.corrected = bits.bit()?;
            let command = bits.w_var()?;
            if command == 0 || self.command.is_some_and(|cmfd| command <= cmfd) {
                return Err(Fault::Order);
            }
            next.command = Some(command);
        }

        if owner && !full {
            let width = bits.w_var()? as usize;
            let start = bits.position();
            let end = start.checked_add(width).ok_or(Fault::Length)?;
            if end > len {
                return Err(Fault::Length);
            }
            let mut body = BitReader::with_range(data, start, end)?;
            next.picture.body(&mut body, false, true)?;
            if body.left() != 0 {
                return Err(Fault::Length);
            }
            bits = BitReader::with_range(data, end, len)?;
            require(!bits.bit()?)?; // No further subpacket.
        } else {
            next.picture.body(&mut bits, full, owner)?;
        }
        require(bits.bits(2)? == 0)?; // No frame actions.
        if bits.left() != 0 {
            return Err(Fault::Length);
        }
        next.last = last;
        *self = next;
        Ok(true)
    }
}

fn deliver<S>(
    stream: &mut BodyStream<S>,
    chunk: &ScriptChunk,
    receiver: &mut Receiver,
    entity: u32,
    retry: bool,
) {
    let last = chunk.last;
    let old_base = stream.base().map(|(id, _)| id);
    if old_base.is_none() {
        assert!(!stream.ready_to_send(last));
        assert!(!stream.arrived(last).advanced);
        stream.create_arrived();
    }
    assert!(stream.ready_to_send(last));
    let report = stream.sent(last).map(|sent| sent.command_frame);
    assert_eq!(receiver.apply(chunk, (entity, 1), 1), Ok(true));
    assert_eq!(receiver.last, last);
    assert_eq!(report, receiver.command);
    assert_eq!(stream.base().map(|(id, _)| id), old_base);
    if retry {
        // The data reached the receiver but its ACK never reached the sender.
        let prior = receiver.clone();
        assert!(stream.lost(last).retry);
        assert!(stream.retry(last));
        assert_eq!(stream.base().map(|(id, _)| id), old_base);
        assert!(stream.sent(last).is_none());
        assert_eq!(receiver.apply(chunk, (entity, 1), 1), Ok(false));
        assert_eq!(*receiver, prior);
    }
    let delivered = stream.arrived(last);
    assert!(delivered.advanced);
    assert_eq!(delivered.owner_report, report.map(|_| true));
    assert!(!stream.arrived(last).advanced);
    assert!(!stream.retry(last));
    assert_eq!(stream.base().unwrap().0, last);
}

#[test]
fn projected_owner_and_observer_converge_without_disclosing_private_slots() {
    let Case {
        input, expected, ..
    } = contract();
    let graphs =
        Arc::new(GraphStore::from_json(&serde_json::to_vec(&input.bundle).unwrap()).unwrap());
    let codecs = CodecTable::from_json(FIXTURE_CODECS).unwrap();
    let encoder = SnapshotEncoder::new(&graphs, &codecs);
    for entity in input.entities {
        let mut receivers = [Receiver::default(), Receiver::default()];
        let mut streams = [BodyStream::new(entity), BodyStream::new(entity)];
        let mut root = Root::new(INSTANCE, u32::from(GRAPH));
        root.variables = Variables::from([
            (PRIVATE, Value::Integer(input.private[0])),
            (PUBLIC, Value::Integer(input.public[0])),
        ]);
        // The same key at entity scope stays public. Only the instance
        // declaration is private, even across a compact delta.
        let mut component = Component::start(
            Arc::clone(&graphs),
            entity,
            Variables::from([(PRIVATE, Value::Integer(i64::from(entity)))]),
            vec![root],
            0,
            &mut EmptyWorld,
            MAX_INIT_WORK,
        )
        .unwrap();
        for (index, &public) in input.public.iter().enumerate() {
            if index != 0 {
                for (key, value) in [(PRIVATE, input.private[index]), (PUBLIC, public)] {
                    component
                        .set_instance_variable(
                            INSTANCE,
                            key,
                            Value::Integer(value),
                            &mut EmptyWorld,
                        )
                        .unwrap();
                }
                component
                    .advance_frame(input.commands[index - 1], &mut EmptyWorld)
                    .unwrap();
            }
            let snapshot = component.snapshot().unwrap();
            assert!(snapshot.initialization_complete());
            for (slot, view) in [View::Owner, View::Observer].into_iter().enumerate() {
                let stream = &mut streams[slot];
                let projected = match stream.base() {
                    None => encoder.project(snapshot, view),
                    Some((_, baseline)) => encoder.project_next(snapshot, baseline),
                }
                .unwrap();
                let chunk = if index == 0 {
                    encoder.queue_full(stream, &projected).unwrap()
                } else {
                    let kind = match view {
                        View::Observer => DeltaKind::Observer { resend: true },
                        View::Owner => stream
                            .owner_kind(input.commands[index - 1], false, false)
                            .unwrap()
                            .unwrap(),
                    };
                    encoder
                        .queue_delta(stream, &projected, kind, 16)
                        .unwrap()
                        .unwrap()
                };
                let receiver = &mut receivers[slot];
                deliver(stream, &chunk, receiver, entity, index == 1);
                let vars = match view {
                    View::Owner => &expected.owner[index],
                    View::Observer => &expected.observer[index],
                };
                assert_eq!(
                    receiver.picture.host,
                    Table::from([(PRIVATE, json!(entity))])
                );
                assert_eq!(receiver.picture.instances.len(), 1);
                assert_eq!(&receiver.picture.instances[&INSTANCE], vars);
                let owner_delta = view == View::Owner && index != 0;
                assert_eq!(
                    receiver.command,
                    owner_delta.then(|| input.commands[index - 1])
                );
                assert_eq!(receiver.corrected, view == View::Owner && index == 2);
                if index == 2 {
                    let mut late = BodyStream::new(entity);
                    let fresh = encoder.project(snapshot, view).unwrap();
                    let baseline = encoder.queue_full(&mut late, &fresh).unwrap();
                    let mut late_receiver = Receiver::default();
                    deliver(&mut late, &baseline, &mut late_receiver, entity, true);
                    assert_eq!(late_receiver.picture, receiver.picture);
                    assert_eq!(late_receiver.last, 1);
                    assert_eq!(receiver.last, 3);
                    stream.retire();
                    assert!(!stream.arrived(chunk.last).advanced);
                    assert_eq!(
                        stream.full(payload(&baseline), projected),
                        Err(StreamError::BodyRetired)
                    );
                    let mut successor = Receiver::default();
                    assert_eq!(
                        successor.apply(&baseline, (entity, 2), 1),
                        Err(Fault::WrongPeer)
                    );
                    assert_eq!(successor, Receiver::default());
                }
            }
        }
    }
}

fn root() -> Instance {
    Instance::new(
        INSTANCE,
        Layout {
            graph: GRAPH,
            owner_slots: 0,
            remote_slots: 0,
            presence_slots: 2,
        },
        None,
    )
}

fn ordered(input: &Input, index: usize) -> Variables {
    let pairs = input.ordered[index]
        .iter()
        .map(|&(key, n)| (Value::Integer(i64::from(key)), Value::Integer(n)))
        .collect();
    Variables::from([(99, Value::Map(pairs))])
}

fn check_order(receiver: &Receiver, expected: &Json) -> bool {
    receiver.picture.host.get(&99) == Some(expected)
}

#[test]
fn ordered_entries_survive_two_owner_deltas_and_a_late_full() {
    let Case {
        input, expected, ..
    } = contract();
    let mut peers = input.entities.map(|entity| (entity, Receiver::default()));
    for (index, original) in expected.ordered.iter().enumerate() {
        for (entity, receiver) in &mut peers {
            let host = ordered(&input, index);
            let mut instance = root();
            instance
                .variables
                .insert(81, Value::Integer(i64::from(*entity)));
            let full = script_wire::remote_full(&[instance], &host).unwrap();
            let baseline = script_wire::chunk(&full, 0, 1).unwrap();
            let wire = if index == 0 {
                baseline.clone()
            } else {
                let frame = input.commands[index - 1];
                let vars = Variables::new();
                // Both low-level writers emit H1/C0. Exercise them separately
                // from the body projection which deliberately omits local maps.
                let data = if index == 1 {
                    script_wire::owner_variable_delta(
                        frame,
                        &host,
                        Some(InstanceVariableDelta {
                            id: INSTANCE,
                            sync_slots: 2,
                            state_slots: 0,
                            sync: None,
                            variables: &vars,
                        }),
                    )
                    .unwrap()
                } else {
                    script_wire::owner_instance_delta(
                        frame,
                        INSTANCE,
                        2,
                        0,
                        &host,
                        &BTreeMap::new(),
                        &vars,
                        &BTreeMap::new(),
                    )
                    .unwrap()
                };
                script_wire::chunk(&data, index as u32 + 1, 0).unwrap()
            };
            assert_eq!(receiver.receive(wire.as_bytes(), wire.bit_len()), Ok(true));
            assert_eq!(
                receiver.command,
                (index != 0).then(|| input.commands[index - 1])
            );
            assert!(!receiver.corrected);
            assert_eq!(receiver.picture.instances[&INSTANCE][&81], json!(*entity));
            let mut changed = original.clone();
            changed.as_array_mut().unwrap().swap(0, 1);
            assert!(!check_order(receiver, &changed));
            assert!(check_order(receiver, original), "{:?}", receiver.picture);
            let mut late = Receiver::default();
            assert_eq!(
                late.receive(baseline.as_bytes(), baseline.bit_len()),
                Ok(true)
            );
            assert_eq!(late.picture, receiver.picture);
        }
    }
}

fn rejected_prefixes(receiver: &mut Receiver, frame: &BitWriter, first: u32, span: u32) {
    let before = receiver.clone();
    let wire = script_wire::chunk(frame, first, span).unwrap();
    for cut in 0..wire.bit_len() {
        assert!(
            receiver.receive(wire.as_bytes(), cut).is_err(),
            "wire {cut}"
        );
        assert_eq!(*receiver, before);
    }
    // Repair the outer length so the body and its final bits, not just the
    // envelope, are tested for a partial commit.
    for cut in 0..frame.bit_len() {
        let mut partial = BitWriter::new();
        partial.raw_bits(frame.as_bytes(), cut).unwrap();
        let short = script_wire::chunk(&partial, first, span).unwrap();
        assert!(
            receiver.receive(short.as_bytes(), short.bit_len()).is_err(),
            "frame {cut}"
        );
        assert_eq!(*receiver, before);
    }
}

#[test]
fn truncated_unordered_or_unresolved_frames_never_mutate_the_baseline() {
    let input = contract().input;
    let [entity, other] = input.entities;
    let mut stream = Stream::new(entity);
    let mut receiver = Receiver::default();
    let peer = (entity, 7);
    let host = Variables::from([(9, Value::Bool(true))]);
    let first = script_wire::owner_full(1, &[root()], &host).unwrap();
    rejected_prefixes(&mut receiver, &first, 0, 1);
    let initial = stream.full_owner(1, |_| Ok(first)).unwrap();
    assert_eq!(
        receiver.apply(&initial, (other, 7), 7),
        Err(Fault::WrongPeer)
    );
    assert_eq!(receiver.apply(&initial, peer, 7), Ok(true));
    assert_eq!(receiver.command, Some(1));
    assert_eq!(receiver.picture.host[&9], json!(true));
    assert!(stream.arrived(initial.last));
    let before = receiver.clone();

    let delta =
        script_wire::owner_variable_delta(input.commands[0], &ordered(&input, 1), None).unwrap();
    rejected_prefixes(&mut receiver, &delta, 2, 0);
    let future = script_wire::chunk(&delta, 3, 0).unwrap();
    assert_eq!(
        receiver.receive(future.as_bytes(), future.bit_len()),
        Err(Fault::Order)
    );
    let unresolved = script_wire::owner_instance_delta(
        input.commands[0],
        INSTANCE + 1,
        2,
        0,
        &Variables::new(),
        &BTreeMap::new(),
        &Variables::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let missing = script_wire::chunk(&unresolved, 2, 0).unwrap();
    assert_eq!(
        receiver.receive(missing.as_bytes(), missing.bit_len()),
        Err(Fault::MissingDescriptor)
    );
    assert_eq!(receiver, before);

    let valid = script_wire::chunk(&delta, 2, 0).unwrap();
    let mut cursor = BitReader::with_range(valid.as_bytes(), 0, valid.bit_len()).unwrap();
    assert_eq!(cursor.w_u32().unwrap(), 2);
    assert_eq!(cursor.w_var().unwrap(), 0);
    assert!(!cursor.bit().unwrap());
    assert_eq!(cursor.w_var().unwrap() as usize, cursor.left());
    assert_eq!(cursor.bits(3).unwrap(), 2);
    assert_eq!(cursor.w_var().unwrap(), input.commands[0]);
    assert_eq!(cursor.w_var().unwrap() as usize + 3, cursor.left());
    assert_eq!(cursor.w_u16().unwrap(), 0);
    assert!(cursor.bit().unwrap());
    assert_eq!(cursor.w_var().unwrap(), 99);
    assert_eq!(cursor.bits(4).unwrap(), 15);
    let tag = cursor.position();
    assert_eq!(cursor.bits(3).unwrap(), 6);
    let mut damaged = valid.as_bytes().to_vec();
    for bit in tag..tag + 3 {
        damaged[bit / 8] &= !(1 << (bit % 8));
    }
    assert_eq!(
        receiver.receive(&damaged, valid.bit_len()),
        Err(Fault::ValueTag)
    );
    assert_eq!(receiver, before);

    assert_eq!(
        receiver.receive(valid.as_bytes(), valid.bit_len()),
        Ok(true)
    );
    let committed = receiver.clone();
    assert_eq!(
        receiver.receive(valid.as_bytes(), valid.bit_len()),
        Ok(false)
    );
    assert_eq!(receiver.apply(&initial, peer, 7), Ok(false));
    assert_eq!(receiver, committed);

    // A replacement full frame must forget both an omitted instance and host keys.
    let replacement = script_wire::owner_full(input.commands[1], &[], &Variables::new()).unwrap();
    rejected_prefixes(&mut receiver, &replacement, 0, 3);
    let reset = script_wire::chunk(&replacement, 0, 3).unwrap();
    assert_eq!(
        receiver.receive(reset.as_bytes(), reset.bit_len()),
        Ok(true)
    );
    assert_eq!(receiver.picture, Picture::default());
}
