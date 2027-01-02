//! Independent, test-only `ClientView` replication shadow validator.
//!
//! Provenance: adapted in design from OpenWatch
//! `internal/game/clientview/clientview.go` (commit `45b5c2ce`,
//! `LicenseRef-OpenWatch-Snapshot-1.0`).
//!
//! OpenWatch vs EURYDICE comparison:
//! - OpenWatch's `clientview.Client` models one client's received entity
//!   updates (`Sent`, `Entity`, `Applied`, `LeftOn`, `Edge`, `Client`) so
//!   tests can inspect what the client holds rather than trusting server
//!   internals. However, `Client.Take` silently creates an un-`Created`
//!   placeholder on orphan updates, silently overwrites on duplicate
//!   `OpCreate`, and ignores `OpDestroy` on unknown entities.
//! - EURYDICE's `observer_frames.rs` and `owner_ack_and_delta.rs` verify
//!   delivery queues, ACK retries, and projection ordering directly against
//!   `WorldDelivery`.
//! - This shadow validator stays strictly test-only (never on production
//!   server hot paths) and layers strict per-viewer lifecycle and StateScript
//!   edge-transition assertions on top of EURYDICE's real `EntityUpdate`
//!   stream.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::*;
use crate::bits::BitWriter;
use crate::world::{Component, ComponentValue};

/// `(graph, state)` key mirroring OpenWatch's `[2]int` edge key.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct EdgeKey {
    graph: u32,
    state: u32,
}

impl EdgeKey {
    const fn new(graph: u32, state: u32) -> Self {
        Self { graph, state }
    }
}

/// A recorded StateScript state change observed by a viewer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Edge {
    tick: u64,
    on: bool,
}

/// One decoded StateScript edge event carried by a chunk sent to a viewer.
///
/// When `gone` is `true`, the chunk retired `instance` before closing the
/// state — mirroring OpenWatch's `LeftOn` tracking.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StateEdgeEvent {
    instance: u32,
    key: EdgeKey,
    on: bool,
    gone: bool,
}

impl StateEdgeEvent {
    const fn enter(instance: u32, graph: u32, state: u32) -> Self {
        Self {
            instance,
            key: EdgeKey::new(graph, state),
            on: true,
            gone: false,
        }
    }

    const fn exit(instance: u32, graph: u32, state: u32) -> Self {
        Self {
            instance,
            key: EdgeKey::new(graph, state),
            on: false,
            gone: false,
        }
    }

    const fn gone(instance: u32, graph: u32, state: u32) -> Self {
        Self {
            instance,
            key: EdgeKey::new(graph, state),
            on: false,
            gone: true,
        }
    }
}

/// One chunk applied by a shadow client entity, mirroring OpenWatch's `Applied`.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Applied {
    tick: u64,
    chunk_bits: usize,
    edges: Vec<StateEdgeEvent>,
}

/// A state left on when a chunk marked its instance gone, mirroring `LeftOn`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LeftOn {
    tick: u64,
    instance: u32,
    key: EdgeKey,
}

/// One outbound entity update as sent to a viewer, mirroring OpenWatch's `Sent`.
struct Sent<'a> {
    tick: u64,
    update: &'a EntityUpdate,
    edges: &'a [StateEdgeEvent],
}

impl<'a> Sent<'a> {
    const fn update(tick: u64, update: &'a EntityUpdate) -> Self {
        Self {
            tick,
            update,
            edges: &[],
        }
    }

    const fn with_edges(tick: u64, update: &'a EntityUpdate, edges: &'a [StateEdgeEvent]) -> Self {
        Self {
            tick,
            update,
            edges,
        }
    }
}

/// Per-entity state held by one viewer's shadow model, mirroring OpenWatch's `Entity`.
#[derive(Clone, Debug)]
struct ShadowEntity {
    id: u32,
    created: bool,
    placeable: Option<u32>,
    definition: Option<u64>,
    position: Option<[f32; 3]>,
    applied: Vec<Applied>,
    left_on: Vec<LeftOn>,
    active_states: BTreeMap<(u32, EdgeKey), u64>,
    edges: BTreeMap<EdgeKey, Vec<Edge>>,
}

impl ShadowEntity {
    fn new(id: u32) -> Self {
        Self {
            id,
            created: false,
            placeable: None,
            definition: None,
            position: None,
            applied: Vec::new(),
            left_on: Vec::new(),
            active_states: BTreeMap::new(),
            edges: BTreeMap::new(),
        }
    }
}

/// Why an entity operation was orphaned from a live entity lifecycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OrphanReason {
    BeforeCreate,
    AfterDestroy,
}

/// Classification of an invalid or unclosed StateScript edge transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EdgeViolationKind {
    AlreadyOn,
    NotOn,
    StateLeftOnByGone,
    UnclosedOnDestroy,
    UnclosedAtEnd,
}

/// One invariant violation detected by [`ClientViewShadow`].
#[derive(Clone, Debug, Eq, PartialEq)]
enum ShadowViolation {
    DuplicateCreate {
        viewer: u32,
        tick: u64,
        entity: u32,
    },
    OrphanUpdate {
        viewer: u32,
        tick: u64,
        entity: u32,
        reason: OrphanReason,
    },
    DuplicateDestroy {
        viewer: u32,
        tick: u64,
        entity: u32,
        reason: OrphanReason,
    },
    InvalidEdgeTransition {
        viewer: u32,
        tick: u64,
        entity: u32,
        instance: u32,
        key: EdgeKey,
        kind: EdgeViolationKind,
    },
}

impl fmt::Display for ShadowViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateCreate {
                viewer,
                tick,
                entity,
            } => write!(
                f,
                "viewer {viewer:#x} tick {tick}: duplicate create for live entity {entity:#x}"
            ),
            Self::OrphanUpdate {
                viewer,
                tick,
                entity,
                reason,
            } => write!(
                f,
                "viewer {viewer:#x} tick {tick}: orphan update for entity {entity:#x} ({reason:?})"
            ),
            Self::DuplicateDestroy {
                viewer,
                tick,
                entity,
                reason,
            } => write!(
                f,
                "viewer {viewer:#x} tick {tick}: destroy for non-live entity {entity:#x} ({reason:?})"
            ),
            Self::InvalidEdgeTransition {
                viewer,
                tick,
                entity,
                instance,
                key,
                kind,
            } => write!(
                f,
                "viewer {viewer:#x} tick {tick}: entity {entity:#x} inst {instance} graph {:#x} state {} edge error ({kind:?})",
                key.graph, key.state
            ),
        }
    }
}

/// Independent shadow model of a single viewer's received replication stream.
struct ClientViewShadow {
    viewer: u32,
    entities: BTreeMap<u32, ShadowEntity>,
    ever_destroyed: BTreeSet<u32>,
    violations: Vec<ShadowViolation>,
}

impl ClientViewShadow {
    fn new(viewer: u32) -> Self {
        Self {
            viewer,
            entities: BTreeMap::new(),
            ever_destroyed: BTreeSet::new(),
            violations: Vec::new(),
        }
    }

    fn orphan_reason(&self, entity: u32) -> OrphanReason {
        if self.ever_destroyed.contains(&entity) {
            OrphanReason::AfterDestroy
        } else {
            OrphanReason::BeforeCreate
        }
    }

    fn apply(&mut self, sent: Sent<'_>) {
        let update = sent.update;
        let id = update.entity;

        match &update.operation {
            Some(Operation::Destroy) => {
                let Some(entity) = self.entities.get_mut(&id) else {
                    let reason = self.orphan_reason(id);
                    self.violations.push(ShadowViolation::DuplicateDestroy {
                        viewer: self.viewer,
                        tick: sent.tick,
                        entity: id,
                        reason,
                    });
                    return;
                };
                if !entity.created {
                    let reason = self.orphan_reason(id);
                    self.violations.push(ShadowViolation::DuplicateDestroy {
                        viewer: self.viewer,
                        tick: sent.tick,
                        entity: id,
                        reason,
                    });
                    return;
                }
                // Apply any terminal chunk/edges carried alongside Destroy before retiring,
                // matching retail delivery ordering for observer terminal retirement.
                let destroy_tick = sent.tick;
                if update.chunk.is_some() || !sent.edges.is_empty() {
                    self.apply_chunk_and_edges(id, sent);
                }
                if let Some(entity) = self.entities.get_mut(&id) {
                    let unclosed: Vec<_> = entity.active_states.keys().copied().collect();
                    for (instance, key) in unclosed {
                        self.violations
                            .push(ShadowViolation::InvalidEdgeTransition {
                                viewer: self.viewer,
                                tick: destroy_tick,
                                entity: id,
                                instance,
                                key,
                                kind: EdgeViolationKind::UnclosedOnDestroy,
                            });
                    }
                    entity.active_states.clear();
                    entity.created = false;
                }
                self.ever_destroyed.insert(id);
                return;
            }
            Some(Operation::Create(create)) => {
                if self.is_live(id) {
                    self.violations.push(ShadowViolation::DuplicateCreate {
                        viewer: self.viewer,
                        tick: sent.tick,
                        entity: id,
                    });
                    return;
                }
                let mut entity = ShadowEntity::new(id);
                entity.created = true;
                entity.definition = Some(create.definition);
                entity.position = Some(create.position);
                self.entities.insert(id, entity);
            }
            Some(Operation::Placeable(placeable)) => {
                if self.is_live(id) {
                    self.violations.push(ShadowViolation::DuplicateCreate {
                        viewer: self.viewer,
                        tick: sent.tick,
                        entity: id,
                    });
                    return;
                }
                let mut entity = ShadowEntity::new(id);
                entity.created = true;
                entity.placeable = Some(*placeable);
                self.entities.insert(id, entity);
            }
            Some(Operation::Update(_)) => {
                if !self.is_live(id) {
                    let reason = self.orphan_reason(id);
                    self.violations.push(ShadowViolation::OrphanUpdate {
                        viewer: self.viewer,
                        tick: sent.tick,
                        entity: id,
                        reason,
                    });
                    return;
                }
            }
            None => {
                let carries_payload =
                    update.chunk.is_some() || update.movement.is_some() || !sent.edges.is_empty();
                if carries_payload && !self.is_live(id) {
                    let reason = self.orphan_reason(id);
                    self.violations.push(ShadowViolation::OrphanUpdate {
                        viewer: self.viewer,
                        tick: sent.tick,
                        entity: id,
                        reason,
                    });
                    return;
                }
            }
        }

        if update.chunk.is_some() || !sent.edges.is_empty() {
            self.apply_chunk_and_edges(id, sent);
        }

        if let Some(movement) = &update.movement {
            if let Some(entity) = self.entities.get_mut(&id) {
                entity.position = Some(movement.position.map(|axis| axis as f32));
            }
        }
    }

    fn apply_chunk_and_edges(&mut self, id: u32, sent: Sent<'_>) {
        let Some(entity) = self.entities.get_mut(&id) else {
            return;
        };
        let chunk_bits = sent.update.chunk.as_ref().map_or(0, BitWriter::bit_len);
        entity.applied.push(Applied {
            tick: sent.tick,
            chunk_bits,
            edges: sent.edges.to_vec(),
        });

        for event in sent.edges {
            let active_key = (event.instance, event.key);
            if event.gone {
                // Mirror OpenWatch `LeftOn`: retiring an instance while states
                // under it remain active leaves client-side effects running.
                let orphaned: Vec<_> = entity
                    .active_states
                    .keys()
                    .copied()
                    .filter(|(inst, _)| *inst == event.instance)
                    .collect();
                for (instance, key) in orphaned {
                    entity.active_states.remove(&(instance, key));
                    entity.left_on.push(LeftOn {
                        tick: sent.tick,
                        instance,
                        key,
                    });
                    entity.edges.entry(key).or_default().push(Edge {
                        tick: sent.tick,
                        on: false,
                    });
                    self.violations
                        .push(ShadowViolation::InvalidEdgeTransition {
                            viewer: self.viewer,
                            tick: sent.tick,
                            entity: id,
                            instance,
                            key,
                            kind: EdgeViolationKind::StateLeftOnByGone,
                        });
                }
                continue;
            }

            if event.on {
                if entity.active_states.contains_key(&active_key) {
                    self.violations
                        .push(ShadowViolation::InvalidEdgeTransition {
                            viewer: self.viewer,
                            tick: sent.tick,
                            entity: id,
                            instance: event.instance,
                            key: event.key,
                            kind: EdgeViolationKind::AlreadyOn,
                        });
                    continue;
                }
                entity.active_states.insert(active_key, sent.tick);
                entity.edges.entry(event.key).or_default().push(Edge {
                    tick: sent.tick,
                    on: true,
                });
            } else {
                if entity.active_states.remove(&active_key).is_none() {
                    self.violations
                        .push(ShadowViolation::InvalidEdgeTransition {
                            viewer: self.viewer,
                            tick: sent.tick,
                            entity: id,
                            instance: event.instance,
                            key: event.key,
                            kind: EdgeViolationKind::NotOn,
                        });
                    continue;
                }
                entity.edges.entry(event.key).or_default().push(Edge {
                    tick: sent.tick,
                    on: false,
                });
            }
        }
    }

    /// Finalizes the stream and reports any StateScript states left open on live entities.
    fn finish(&mut self, final_tick: u64) {
        for entity in self.entities.values() {
            if !entity.created {
                continue;
            }
            for (instance, key) in entity.active_states.keys().copied() {
                self.violations
                    .push(ShadowViolation::InvalidEdgeTransition {
                        viewer: self.viewer,
                        tick: final_tick,
                        entity: entity.id,
                        instance,
                        key,
                        kind: EdgeViolationKind::UnclosedAtEnd,
                    });
            }
        }
    }

    fn is_live(&self, entity: u32) -> bool {
        self.entities.get(&entity).is_some_and(|item| item.created)
    }

    fn entity(&self, id: u32) -> Option<&ShadowEntity> {
        self.entities.get(&id)
    }

    fn edges(&self, entity: u32, key: EdgeKey) -> &[Edge] {
        self.entities
            .get(&entity)
            .and_then(|item| item.edges.get(&key))
            .map_or(&[], Vec::as_slice)
    }

    fn violations(&self) -> &[ShadowViolation] {
        &self.violations
    }
}

/// Coordinates independent [`ClientViewShadow`] models across multiple viewers.
struct MultiViewerShadow {
    viewers: BTreeMap<u32, ClientViewShadow>,
}

impl MultiViewerShadow {
    fn new(viewer_ids: impl IntoIterator<Item = u32>) -> Self {
        let viewers = viewer_ids
            .into_iter()
            .map(|id| (id, ClientViewShadow::new(id)))
            .collect();
        Self { viewers }
    }

    fn apply_to(&mut self, viewer: u32, sent: Sent<'_>) {
        self.viewers
            .entry(viewer)
            .or_insert_with(|| ClientViewShadow::new(viewer))
            .apply(sent);
    }

    fn finish_all(&mut self, final_tick: u64) {
        for shadow in self.viewers.values_mut() {
            shadow.finish(final_tick);
        }
    }

    fn viewer(&self, id: u32) -> Option<&ClientViewShadow> {
        self.viewers.get(&id)
    }

    fn assert_all_clean(&self) {
        let all: Vec<String> = self
            .viewers
            .values()
            .flat_map(|shadow| shadow.violations())
            .map(ToString::to_string)
            .collect();
        assert!(
            all.is_empty(),
            "clientview shadow validation failed:\n{}",
            all.join("\n")
        );
    }
}

fn create_update(entity: u32, definition: u64, position: [f32; 3]) -> EntityUpdate {
    let mut create = Create::new(definition, vec![]);
    create.position = position;
    EntityUpdate {
        entity,
        operation: Some(Operation::Create(Box::new(create))),
        ..Default::default()
    }
}

fn placeable_update(entity: u32, index: u32) -> EntityUpdate {
    EntityUpdate {
        entity,
        operation: Some(Operation::Placeable(index)),
        ..Default::default()
    }
}

fn component_update(entity: u32) -> EntityUpdate {
    EntityUpdate {
        entity,
        operation: Some(Operation::Update(vec![Component {
            index: 72,
            fields: vec![Some(ComponentValue::Entity(OWNER))],
        }])),
        ..Default::default()
    }
}

fn destroy_update(entity: u32) -> EntityUpdate {
    EntityUpdate {
        entity,
        operation: Some(Operation::Destroy),
        ..Default::default()
    }
}

fn chunk_writer(bits: u64, len: usize) -> BitWriter {
    let mut writer = BitWriter::new();
    writer.bits(bits, len).unwrap();
    writer
}

#[test]
fn catches_injected_orphan_updates() {
    let viewer = 0xa000_0100;
    let entity = 0xc018_0001;
    let mut shadow = ClientViewShadow::new(viewer);

    // Update before create
    let early_update = component_update(entity);
    shadow.apply(Sent::update(1, &early_update));

    // Chunk-only update before create
    let early_chunk = EntityUpdate {
        entity,
        chunk: Some(chunk_writer(0b101, 3)),
        ..Default::default()
    };
    shadow.apply(Sent::update(2, &early_chunk));

    // Movement-only update before create
    let early_move = EntityUpdate {
        entity,
        movement: Some(Movement::default()),
        ..Default::default()
    };
    shadow.apply(Sent::update(3, &early_move));

    // Destroy before create
    let early_destroy = destroy_update(entity);
    shadow.apply(Sent::update(4, &early_destroy));

    // Valid create then destroy
    let create = create_update(entity, 0x100, [1.0, 2.0, 3.0]);
    shadow.apply(Sent::update(5, &create));
    assert!(shadow.is_live(entity));
    shadow.apply(Sent::update(6, &early_destroy));
    assert!(!shadow.is_live(entity));

    // Update and destroy after destroy
    shadow.apply(Sent::update(7, &early_update));
    shadow.apply(Sent::update(8, &early_destroy));

    assert_eq!(
        shadow.violations(),
        &[
            ShadowViolation::OrphanUpdate {
                viewer,
                tick: 1,
                entity,
                reason: OrphanReason::BeforeCreate,
            },
            ShadowViolation::OrphanUpdate {
                viewer,
                tick: 2,
                entity,
                reason: OrphanReason::BeforeCreate,
            },
            ShadowViolation::OrphanUpdate {
                viewer,
                tick: 3,
                entity,
                reason: OrphanReason::BeforeCreate,
            },
            ShadowViolation::DuplicateDestroy {
                viewer,
                tick: 4,
                entity,
                reason: OrphanReason::BeforeCreate,
            },
            ShadowViolation::OrphanUpdate {
                viewer,
                tick: 7,
                entity,
                reason: OrphanReason::AfterDestroy,
            },
            ShadowViolation::DuplicateDestroy {
                viewer,
                tick: 8,
                entity,
                reason: OrphanReason::AfterDestroy,
            },
        ]
    );
}

#[test]
fn catches_duplicate_creates_without_prior_destroy() {
    let viewer = 0xa000_0200;
    let def_entity = 0xc018_0010;
    let placeable_entity = 0xc018_0011;
    let mut shadow = ClientViewShadow::new(viewer);

    let first = create_update(def_entity, 0x200, [0.0; 3]);
    let dup = create_update(def_entity, 0x201, [1.0, 0.0, 0.0]);
    shadow.apply(Sent::update(1, &first));
    shadow.apply(Sent::update(2, &dup));

    let placeable = placeable_update(placeable_entity, 7);
    let placeable_dup = create_update(placeable_entity, 0x202, [0.0; 3]);
    shadow.apply(Sent::update(3, &placeable));
    shadow.apply(Sent::update(4, &placeable_dup));

    // Re-creating after an explicit destroy is valid.
    shadow.apply(Sent::update(5, &destroy_update(def_entity)));
    shadow.apply(Sent::update(6, &dup));
    assert!(shadow.is_live(def_entity));
    assert_eq!(shadow.entity(def_entity).unwrap().definition, Some(0x201));

    assert_eq!(
        shadow.violations(),
        &[
            ShadowViolation::DuplicateCreate {
                viewer,
                tick: 2,
                entity: def_entity,
            },
            ShadowViolation::DuplicateCreate {
                viewer,
                tick: 4,
                entity: placeable_entity,
            },
        ]
    );
}

#[test]
fn catches_invalid_and_unclosed_statescript_edges() {
    let viewer = 0xa000_0300;
    let e_bad = 0xc018_0020;
    let e_destroy = 0xc018_0021;
    let e_end = 0xc018_0022;
    let key = EdgeKey::new(0x10, 3);
    let mut shadow = ClientViewShadow::new(viewer);

    shadow.apply(Sent::update(1, &create_update(e_bad, 0x300, [0.0; 3])));
    let chunk = EntityUpdate {
        entity: e_bad,
        chunk: Some(chunk_writer(0xA, 4)),
        ..Default::default()
    };

    // Exit before enter -> NotOn.
    let exit_first = [StateEdgeEvent::exit(1, key.graph, key.state)];
    shadow.apply(Sent::with_edges(2, &chunk, &exit_first));

    // Enter twice -> AlreadyOn.
    let enter_twice = [
        StateEdgeEvent::enter(1, key.graph, key.state),
        StateEdgeEvent::enter(1, key.graph, key.state),
    ];
    shadow.apply(Sent::with_edges(3, &chunk, &enter_twice));

    // Instance marked gone while state is active -> StateLeftOnByGone + LeftOn recorded.
    let gone = [StateEdgeEvent::gone(1, key.graph, key.state)];
    shadow.apply(Sent::with_edges(4, &chunk, &gone));
    assert_eq!(
        shadow.entity(e_bad).unwrap().left_on,
        vec![LeftOn {
            tick: 4,
            instance: 1,
            key,
        }]
    );

    // Destroy while state is still open -> UnclosedOnDestroy.
    shadow.apply(Sent::update(5, &create_update(e_destroy, 0x301, [0.0; 3])));
    let destroy_chunk = EntityUpdate {
        entity: e_destroy,
        chunk: Some(chunk_writer(0xF, 4)),
        ..Default::default()
    };
    let enter_only = [StateEdgeEvent::enter(2, key.graph, key.state)];
    shadow.apply(Sent::with_edges(6, &destroy_chunk, &enter_only));
    shadow.apply(Sent::update(7, &destroy_update(e_destroy)));

    // Stream ends while state is still open -> UnclosedAtEnd.
    shadow.apply(Sent::update(8, &create_update(e_end, 0x302, [0.0; 3])));
    let end_chunk = EntityUpdate {
        entity: e_end,
        chunk: Some(chunk_writer(0x7, 3)),
        ..Default::default()
    };
    shadow.apply(Sent::with_edges(9, &end_chunk, &enter_only));
    shadow.finish(10);

    assert_eq!(
        shadow.violations(),
        &[
            ShadowViolation::InvalidEdgeTransition {
                viewer,
                tick: 2,
                entity: e_bad,
                instance: 1,
                key,
                kind: EdgeViolationKind::NotOn,
            },
            ShadowViolation::InvalidEdgeTransition {
                viewer,
                tick: 3,
                entity: e_bad,
                instance: 1,
                key,
                kind: EdgeViolationKind::AlreadyOn,
            },
            ShadowViolation::InvalidEdgeTransition {
                viewer,
                tick: 4,
                entity: e_bad,
                instance: 1,
                key,
                kind: EdgeViolationKind::StateLeftOnByGone,
            },
            ShadowViolation::InvalidEdgeTransition {
                viewer,
                tick: 7,
                entity: e_destroy,
                instance: 2,
                key,
                kind: EdgeViolationKind::UnclosedOnDestroy,
            },
            ShadowViolation::InvalidEdgeTransition {
                viewer,
                tick: 10,
                entity: e_end,
                instance: 2,
                key,
                kind: EdgeViolationKind::UnclosedAtEnd,
            },
        ]
    );
}

#[test]
fn valid_multi_viewer_lifecycle_passes_with_zero_violations() {
    let owner = 0xa000_0101;
    let observer = 0xa000_0202;
    let actor = 0xc018_0030;
    let prop = 0xc018_0031;
    let key = EdgeKey::new(0x20, 5);
    let mut multi = MultiViewerShadow::new([owner, observer]);

    // Owner: create -> update -> edge enter -> move -> edge exit -> destroy.
    multi.apply_to(
        owner,
        Sent::update(1, &create_update(actor, 0x400, [0.0; 3])),
    );
    multi.apply_to(owner, Sent::update(2, &component_update(actor)));
    let enter_chunk = EntityUpdate {
        entity: actor,
        chunk: Some(chunk_writer(0x1, 1)),
        ..Default::default()
    };
    let enter_edge = [StateEdgeEvent::enter(1, key.graph, key.state)];
    multi.apply_to(owner, Sent::with_edges(3, &enter_chunk, &enter_edge));
    let move_update = EntityUpdate {
        entity: actor,
        movement: Some(Movement {
            position: [4.0, 5.0, 6.0],
            ..Movement::default()
        }),
        ..Default::default()
    };
    multi.apply_to(owner, Sent::update(4, &move_update));
    let exit_chunk = EntityUpdate {
        entity: actor,
        chunk: Some(chunk_writer(0x0, 1)),
        ..Default::default()
    };
    let exit_edge = [StateEdgeEvent::exit(1, key.graph, key.state)];
    multi.apply_to(owner, Sent::with_edges(5, &exit_chunk, &exit_edge));
    multi.apply_to(owner, Sent::update(6, &destroy_update(actor)));

    // Observer: placeable lifecycle + terminal chunk riding Destroy on actor.
    multi.apply_to(observer, Sent::update(1, &placeable_update(prop, 42)));
    multi.apply_to(
        observer,
        Sent::update(2, &create_update(actor, 0x400, [0.0; 3])),
    );
    multi.apply_to(observer, Sent::with_edges(3, &enter_chunk, &enter_edge));
    let terminal_destroy = EntityUpdate {
        entity: actor,
        operation: Some(Operation::Destroy),
        chunk: Some(chunk_writer(0x0, 1)),
        ..Default::default()
    };
    multi.apply_to(observer, Sent::with_edges(4, &terminal_destroy, &exit_edge));
    multi.apply_to(observer, Sent::update(5, &destroy_update(prop)));

    multi.finish_all(6);
    multi.assert_all_clean();

    let owner_shadow = multi.viewer(owner).unwrap();
    assert!(!owner_shadow.is_live(actor));
    assert_eq!(
        owner_shadow.entity(actor).unwrap().position,
        Some([4.0, 5.0, 6.0])
    );
    assert_eq!(
        owner_shadow.edges(actor, key),
        &[Edge { tick: 3, on: true }, Edge { tick: 5, on: false }]
    );

    let observer_shadow = multi.viewer(observer).unwrap();
    assert!(!observer_shadow.is_live(actor));
    assert_eq!(observer_shadow.entity(prop).unwrap().placeable, Some(42));
    assert_eq!(observer_shadow.entity(actor).unwrap().applied.len(), 2);
}

#[test]
fn real_delivery_pipeline_owner_and_observer_pass_shadow_validation() {
    let mut owner_pair = TerminalPair::open(true);
    owner_pair.kill();
    let _span = owner_pair.settle(false, 1500, 3000, 478);

    let mut observer_pair = TerminalPair::open(false);
    observer_pair.kill();
    let _obs_span = observer_pair.settle(false, 0, 3000, 478);

    let owner_id = OWNER;
    let observer_id = OWNER + 10;
    let mut multi = MultiViewerShadow::new([owner_id, observer_id]);

    let owner_create = create_update(owner_pair.wire, 0x500, [0.0; 3]);
    multi.apply_to(owner_id, Sent::update(0, &owner_create));
    for (idx, record) in owner_pair.records.iter().enumerate() {
        multi.apply_to(owner_id, Sent::update(idx as u64 + 1, record));
    }

    let observer_create = create_update(observer_pair.wire, 0x500, [0.0; 3]);
    multi.apply_to(observer_id, Sent::update(0, &observer_create));
    for (idx, record) in observer_pair.records.iter().enumerate() {
        multi.apply_to(observer_id, Sent::update(idx as u64 + 1, record));
    }

    multi.finish_all(100);
    multi.assert_all_clean();

    // Negative mutation: replaying the owner stream with an extra update after Destroy must fail.
    let mut mutated = ClientViewShadow::new(owner_id);
    mutated.apply(Sent::update(0, &owner_create));
    for (idx, record) in owner_pair.records.iter().enumerate() {
        mutated.apply(Sent::update(idx as u64 + 1, record));
    }
    let stray = component_update(owner_pair.wire);
    mutated.apply(Sent::update(99, &stray));
    assert_eq!(
        mutated.violations(),
        &[ShadowViolation::OrphanUpdate {
            viewer: owner_id,
            tick: 99,
            entity: owner_pair.wire,
            reason: OrphanReason::AfterDestroy,
        }]
    );
}
