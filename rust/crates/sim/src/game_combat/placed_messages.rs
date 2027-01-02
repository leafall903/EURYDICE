//! Static map receivers. Passive AREA listeners and authored ENTITY roots
//! share one room clock while retaining their separate entry policies.
//!
//! Fault containment adapts the per-object drop model from OpenWatch
//! `internal/game/mapobjs/runner.go` (`contained` / `Drop`) while retaining
//! EURYDICE's room-exit safety invariant: a passive listener is retired alone
//! only when its faulting step is proven free of shared writes (team table,
//! mode inbox, peer sends, broadcasts, or external enqueue faults). Shared
//! write faults still exit the entire room via `CombatError::PlacementScript`.
use super::{CombatError, Entity, RoomSimulation, RoomSpatialFrame, World};
use crate::{
    game_content::{AreaScriptPlacement, GameMap},
    room_primitives::MAP_ENTITY_BIT,
    room_script_world::{
        RoomScriptWorld,
        components::{
            RoomPlacementTeams, RoomPublicationSample, RoomPublicationSubject, RoomStartupScripts,
            ScriptEnvResource,
        },
    },
    script_expr::{self, EmptyContext},
    script_graph::GraphStore,
    script_init::{Component, MAX_INIT_WORK, RoomMessage, Root, Site},
    script_runtime::FRAME_MS,
    script_wire::Variables,
};
use bevy_ecs::resource::Resource;
use std::{collections::BTreeSet, io, sync::Arc};

pub(crate) mod direct;

pub(crate) struct Binding {
    wire: u32,
    position: [f64; 3],
    roots: Vec<Root>,
    topics: BTreeSet<u64>,
}

pub(crate) fn prepare(
    graphs: &GraphStore,
    rows: &[AreaScriptPlacement],
    map: &mut GameMap,
) -> io::Result<Vec<Binding>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let Some(mode) = graphs
        .mode_scripts(map.mode_guid)
        .and_then(|scripts| graphs.graph(scripts.graph?))
    else {
        return Ok(Vec::new());
    };
    let broadcasts: BTreeSet<_> = mode
        .nodes
        .iter()
        .filter(|n| n.runs_on_server() && n.class == crate::schema::classes::MESSAGE_DISPATCH_STATE)
        .filter_map(|n| n.literal_game_message_id())
        .collect();
    let mut seen = BTreeSet::new();
    let mut bindings = Vec::new();
    for row in rows {
        let mut roots = Vec::new();
        let mut topics = BTreeSet::new();
        for binding in &row.script_bindings {
            let graph = graphs
                .graph(binding.graph)
                .ok_or_else(|| io::Error::other("missing area placement graph"))?;
            if graph.states.iter().any(Option::is_some) {
                continue;
            }
            let mut matched = false;
            for entry in graph
                .nodes
                .iter()
                .filter(|n| n.runs_on_server() && n.class == "STUStatescriptEntryGameMessage")
            {
                if let Some(topic) = entry
                    .literal_game_message_id()
                    .filter(|id| broadcasts.contains(id))
                {
                    topics.insert(topic);
                    matched = true;
                }
            }
            if !matched {
                continue;
            }
            let mut root = Root::new(
                u16::try_from(roots.len() + 1).map_err(io::Error::other)?,
                binding.graph,
            );
            for (&id, operand) in &binding.variables {
                root.variables.insert(
                    id,
                    script_expr::evaluate(operand, &mut EmptyContext).map_err(io::Error::other)?,
                );
            }
            roots.push(root);
        }
        if roots.is_empty() {
            continue;
        }
        if row.placeable & MAP_ENTITY_BIT != 0
            || !seen.insert(row.placeable)
            || !row.position.iter().all(|v| v.is_finite())
        {
            return Err(io::Error::other(
                "invalid or duplicate placed message receiver",
            ));
        }
        if !map.placeables.contains(&row.placeable) {
            map.placeables.push(row.placeable)
        }
        bindings.push(Binding {
            wire: MAP_ENTITY_BIT | row.placeable,
            position: row.position,
            roots,
            topics,
        });
    }
    Ok(bindings)
}

/// Single retirement record emitted once per retired placed receiver wire.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlacedReceiverRetirement {
    pub wire: u32,
    pub frame: u32,
    pub reason: PlacedReceiverRetirementReason,
}

/// Reason a placed receiver was retired from room execution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlacedReceiverRetirementReason {
    Explicit,
    IndependentFault(String),
}

struct Receiver {
    subject: Entity,
    topics: BTreeSet<u64>,
    vm: Component,
}

#[derive(Resource, Default)]
struct Receivers {
    listeners: Vec<Receiver>,
    pending: Vec<(u32, RoomMessage)>,
    first_tick: Option<u32>,
    last_frame: u32,
    retired_wires: BTreeSet<u32>,
    retirements: Vec<PlacedReceiverRetirement>,
    direct: Option<direct::Registry>,
    direct_faults: direct::Faults,
}

pub(crate) fn broadcast(
    world: &mut World,
    actor: Entity,
    site: Site,
    id: u64,
    parameters: &Variables,
) -> bool {
    let directed = direct::broadcast(world, actor, site, id, parameters);
    let Some(mut receivers) = world.get_resource_mut::<Receivers>() else {
        return directed;
    };
    if !receivers.listeners.iter().any(|r| r.topics.contains(&id)) {
        return directed;
    }
    receivers.pending.push((
        site.entity,
        RoomMessage {
            id,
            parameters: parameters.clone(),
        },
    ));
    true
}

impl RoomSimulation {
    pub(crate) fn mount_placed_messages(&mut self, bindings: Vec<Binding>) -> io::Result<()> {
        if bindings.is_empty() {
            return Ok(());
        }
        let (graphs, mode) = self
            .config()
            .script_graphs
            .clone()
            .ok_or_else(|| io::Error::other("missing room graphs for placed messages"))?;
        if !self.world.contains_resource::<ScriptEnvResource>() {
            self.world
                .insert_resource(ScriptEnvResource::new(Arc::clone(&graphs), mode));
        }
        let mut listeners = Vec::with_capacity(bindings.len());
        let mut spawned_subjects = Vec::with_capacity(bindings.len());
        for binding in bindings {
            let wire = binding.wire;
            let subject = self
                .world
                .spawn(RoomPublicationSubject {
                    wire,
                    position: Some(binding.position),
                })
                .id();
            spawned_subjects.push(subject);
            for root in &binding.roots {
                if graphs.graph(root.graph).is_none() {
                    for entity in spawned_subjects {
                        let _ = self.world.despawn(entity);
                    }
                    return Err(io::Error::other(format!(
                        "placed receiver 0x{wire:08x} startup failed: missing graph {}",
                        root.graph
                    )));
                }
            }
            let vm = match Component::start(
                Arc::clone(&graphs),
                wire,
                Variables::new(),
                binding.roots,
                0,
                &mut RoomScriptWorld::new(&mut self.world, subject),
                MAX_INIT_WORK,
            ) {
                Ok(vm) => vm,
                Err(err) => {
                    for entity in spawned_subjects {
                        let _ = self.world.despawn(entity);
                    }
                    return Err(io::Error::other(format!(
                        "placed receiver 0x{wire:08x} startup failed: {err}"
                    )));
                }
            };
            listeners.push(Receiver {
                subject,
                topics: binding.topics,
                vm,
            });
        }
        self.world.init_resource::<Receivers>();
        let remounted_wires: Vec<u32> = listeners
            .iter()
            .filter_map(|listener| {
                self.world
                    .get::<RoomPublicationSubject>(listener.subject)
                    .map(|subject| subject.wire)
            })
            .collect();
        let old_subjects: Vec<Entity> = {
            let mut receivers = self.world.resource_mut::<Receivers>();
            receivers.pending.clear();
            for wire in remounted_wires {
                receivers.retired_wires.remove(&wire);
            }
            std::mem::replace(&mut receivers.listeners, listeners)
                .into_iter()
                .map(|listener| listener.subject)
                .collect()
        };
        for subject in old_subjects {
            if !self.world.despawn(subject) {
                orpheus_core::log_warn!(
                    "placement",
                    "replaced placed receiver subject {} already absent on despawn",
                    subject.index()
                );
            }
        }
        Ok(())
    }

    pub fn retire_placed_receiver(&mut self, wire: u32) -> bool {
        let Some(mut receivers) = self.world.remove_resource::<Receivers>() else {
            return false;
        };
        let frame = receivers.last_frame;
        let mut retired_subjects = Vec::new();
        let mut kept = Vec::with_capacity(receivers.listeners.len());
        for listener in receivers.listeners.drain(..) {
            let matches = self
                .world
                .get::<RoomPublicationSubject>(listener.subject)
                .is_some_and(|subject| subject.wire == wire);
            if matches {
                retired_subjects.push(listener.subject);
            } else {
                kept.push(listener);
            }
        }
        receivers.listeners = kept;
        let listeners = &receivers.listeners;
        receivers.pending.retain(|(sender, msg)| {
            *sender != wire && listeners.iter().any(|l| l.topics.contains(&msg.id))
        });
        let retired = !retired_subjects.is_empty();
        if retired {
            receivers.record_retirement(wire, frame, PlacedReceiverRetirementReason::Explicit);
        }
        self.world.insert_resource(receivers);
        for subject in retired_subjects {
            if !self.world.despawn(subject) {
                orpheus_core::log_warn!(
                    "placement",
                    "placed receiver 0x{wire:08x} subject {} already absent on despawn",
                    subject.index()
                );
            }
        }
        retired
    }

    /// Drain newly recorded placed-receiver retirements (each wire is emitted once
    /// per retirement lifecycle, even if faulted or retired repeatedly).
    pub fn take_placed_receiver_retirements(&mut self) -> Vec<PlacedReceiverRetirement> {
        let Some(mut receivers) = self.world.get_resource_mut::<Receivers>() else {
            return Vec::new();
        };
        std::mem::take(&mut receivers.retirements)
    }

    /// Return whether `wire` is currently marked as retired in this room.
    pub fn is_placed_receiver_retired(&self, wire: u32) -> bool {
        self.world
            .get_resource::<Receivers>()
            .is_some_and(|receivers| receivers.retired_wires.contains(&wire))
    }

    pub(super) fn advance_placed_messages(
        &mut self,
        tick: u32,
        spatial: &Arc<RoomSpatialFrame>,
    ) -> Result<(), CombatError> {
        let Some(mut receivers) = self.world.remove_resource::<Receivers>() else {
            return Ok(());
        };
        let frame = tick.saturating_sub(*receivers.first_tick.get_or_insert(tick)) + 1;
        receivers.last_frame = frame;
        let result = receivers.step(&mut self.world, frame, spatial);
        let direct = receivers.direct.clone();
        self.world.insert_resource(receivers);
        result.map_err(CombatError::PlacementScript)?;
        if let Some(registry) = direct {
            registry
                .step(&mut self.world, frame, spatial)
                .map_err(CombatError::PlacementScript)?;
        }
        Ok(())
    }
}

impl Receivers {
    fn record_retirement(
        &mut self,
        wire: u32,
        frame: u32,
        reason: PlacedReceiverRetirementReason,
    ) -> bool {
        if !self.retired_wires.insert(wire) {
            return false;
        }
        self.retirements.push(PlacedReceiverRetirement {
            wire,
            frame,
            reason,
        });
        true
    }

    fn step(
        &mut self,
        world: &mut World,
        frame: u32,
        spatial: &Arc<RoomSpatialFrame>,
    ) -> Result<(), crate::script_init::InitFault> {
        if let Some(fault) = self.direct_faults.take_inbound(frame) {
            return Err(fault);
        }
        let pending = std::mem::take(&mut self.pending);
        let mut remaining = std::mem::take(&mut self.listeners).into_iter();
        let mut kept = Vec::new();
        let mut retired_subjects = Vec::new();
        let mut retired_senders = BTreeSet::new();
        while let Some(mut receiver) = remaining.next() {
            let wire = world
                .get::<RoomPublicationSubject>(receiver.subject)
                .map(|subject| subject.wire);
            let team_before = wire.and_then(|w| {
                world
                    .get_resource::<RoomPlacementTeams>()
                    .and_then(|teams| teams.0.get(&w).copied())
            });
            let mode_sends_before = world
                .get_resource::<RoomStartupScripts>()
                .map_or(0, |scripts| scripts.mode_inbox.len());
            let peer_sends_before = self.direct_faults.peer_sends();
            let pending_before = self.pending.len();
            let had_pending_fault = self.direct_faults.has_pending();

            world
                .entity_mut(receiver.subject)
                .insert(RoomPublicationSample {
                    time_ms: u64::from(frame) * FRAME_MS,
                    spatial: Arc::clone(spatial),
                });
            let step_result = (|| -> Result<(), crate::script_init::InitFault> {
                for (sender, message) in &pending {
                    if !retired_senders.contains(sender) && receiver.topics.contains(&message.id) {
                        receiver
                            .vm
                            .queue_placement_message_from(*sender, message.clone())?;
                    }
                }
                receiver
                    .vm
                    .advance_frame(frame, &mut RoomScriptWorld::new(world, receiver.subject))
            })();
            match step_result {
                Ok(()) => kept.push(receiver),
                Err(fault) => {
                    let team_after = wire.and_then(|w| {
                        world
                            .get_resource::<RoomPlacementTeams>()
                            .and_then(|teams| teams.0.get(&w).copied())
                    });
                    let mode_sends_after = world
                        .get_resource::<RoomStartupScripts>()
                        .map_or(0, |scripts| scripts.mode_inbox.len());
                    let peer_sends_after = self.direct_faults.peer_sends();
                    let pending_after = self.pending.len();
                    let new_pending_fault = !had_pending_fault && self.direct_faults.has_pending();
                    let shared_write = team_before != team_after
                        || mode_sends_after != mode_sends_before
                        || peer_sends_after != peer_sends_before
                        || pending_after != pending_before
                        || new_pending_fault;
                    let Some(wire) = wire.filter(|_| !shared_write) else {
                        kept.push(receiver);
                        kept.extend(remaining);
                        self.listeners = kept;
                        orpheus_core::log_warn!(
                            "placement",
                            "AREA frame={} receiver={:?} recovery=exit_room shared_write={} error={fault}",
                            frame,
                            wire,
                            shared_write
                        );
                        return Err(fault);
                    };
                    retired_subjects.push(receiver.subject);
                    retired_senders.insert(wire);
                    self.record_retirement(
                        wire,
                        frame,
                        PlacedReceiverRetirementReason::IndependentFault(fault.to_string()),
                    );
                    orpheus_core::log_warn!(
                        "placement",
                        "AREA frame={} receiver={:08X} recovery=retire_independent error={fault}",
                        frame,
                        wire
                    );
                }
            }
        }
        self.listeners = kept;
        if !retired_senders.is_empty() {
            let listeners = &self.listeners;
            self.pending.retain(|(sender, msg)| {
                !retired_senders.contains(sender)
                    && listeners
                        .iter()
                        .any(|listener| listener.topics.contains(&msg.id))
            });
        }
        for subject in retired_subjects {
            if !world.despawn(subject) {
                orpheus_core::log_warn!(
                    "placement",
                    "retired placed receiver subject {} already absent on despawn",
                    subject.index()
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        game_clock::FIRST_TICK, game_combat::PlayerBodyState, game_content::MapCatalog,
        game_heroes::SOLDIER, game_replication::BodyId, pvp_mode::START_IMMEDIATELY,
        script_wire::Value, world::GAME_MODE_ENTITY,
    };
    use serde_json::Value as Json;

    fn contract() -> Json {
        serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/statescript-placement-recipients-v1.json"
        ))
        .unwrap()
    }

    #[test]
    fn area_bindings_are_mode_local() {
        let input = &contract()["catalog"];
        let maps = MapCatalog::from_json(&input.to_string()).unwrap();
        let rows = maps.area_placements(81, 2);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].placeable, 5);
        assert_eq!(rows[0].script_bindings[0].variables[&7], 3);
        assert!(maps.area_placements(81, 3).is_empty());
        assert!(maps.area_placements(82, 2).is_empty());
    }

    #[test]
    #[ignore = "tier:t3a-runtime: requires 104319 arena placements and original graphs"]
    fn prepared_mode_broadcast_reaches_each_placed_receiver_once() {
        let dir = crate::test_support::runtime::shared_runtime_104319()
            .root_dir()
            .to_path_buf();
        let assets = crate::test_support::runtime::shared_runtime_104319().scene_assets();
        let maps = MapCatalog::load(dir.join("data/game_maps_174.json")).unwrap();
        let fixture = contract();
        let teams: Vec<Vec<u32>> = serde_json::from_value(fixture["by_team"].clone()).unwrap();
        let mode = 0x0230000000000020;
        let topic = 0x02400000000013d7;
        let graph = assets
            .graphs()
            .graph(assets.graphs().mode_scripts(mode).unwrap().graph.unwrap())
            .unwrap();
        let sender = graph
            .nodes
            .iter()
            .find(|n| n.class == "STU_57692020" && n.literal_game_message_id() == Some(topic))
            .unwrap();
        let site = Site {
            entity: GAME_MODE_ENTITY,
            instance: 1,
            graph: graph.index,
            node: Some(sender.pos),
        };
        for map_id in [0x08000000000006B3, 0x0800000000000CEB] {
            let map = maps
                .game_map(map_id, mode, "Arena", false, &[3, 3])
                .unwrap();
            let mut scene = assets.prepare_custom(map, 0, START_IMMEDIATELY).unwrap();
            let template = scene.heroes().get(SOLDIER).unwrap().body;
            let players: Vec<(u32, u8)> =
                serde_json::from_value(fixture["players"].clone()).unwrap();
            for (slot, (entity, team)) in players.into_iter().enumerate() {
                let mover = scene
                    .player_spawn_mover_at(template, team, [0.0; 3], 0)
                    .unwrap();
                scene
                    .simulation_mut()
                    .spawn_player_body(PlayerBodyState::new(
                        BodyId {
                            entity,
                            generation: 1,
                        },
                        entity - 1,
                        slot as u8,
                        team,
                        SOLDIER,
                        mover,
                        None,
                        FIRST_TICK,
                        None,
                    ))
                    .unwrap();
            }
            let room = scene.simulation_mut();
            let publisher = room
                .world
                .spawn(RoomPublicationSubject {
                    wire: GAME_MODE_ENTITY,
                    position: None,
                })
                .id();
            room.prepare_spatial_frame(FIRST_TICK).unwrap();
            let (graphs, configured_mode) = room.config().script_graphs.clone().unwrap();
            assert_eq!(configured_mode, mode);
            let env = room.world.resource::<ScriptEnvResource>();
            assert_eq!(env.mode, mode);
            assert!(Arc::ptr_eq(&graphs, &env.graphs));
            let mut mode_vm = Component::start(
                graphs,
                GAME_MODE_ENTITY,
                Variables::new(),
                vec![Root::scoped(
                    1,
                    graph.index,
                    Arc::new(BTreeSet::from([sender.pos])),
                )],
                0,
                &mut RoomScriptWorld::new(&mut room.world, publisher),
                MAX_INIT_WORK,
            )
            .unwrap();
            // Frame actions are a bounded history, not a per-tick outbox.
            // These four broadcasts stay below the history capacity.
            let histories = |room: &RoomSimulation| {
                room.world
                    .resource::<Receivers>()
                    .listeners
                    .iter()
                    .map(|listener| {
                        let snap = listener.vm.snapshot().unwrap();
                        (snap.entity, snap.frame_actions.clone())
                    })
                    .collect::<std::collections::BTreeMap<_, _>>()
            };
            let mut before = histories(room);
            assert_eq!(before.len(), 10);
            assert!(before.values().all(|history| history.is_empty()));
            let mut tick = FIRST_TICK;
            for (side, weight) in [(0, 1), (1, 3), (1, 1), (0, 3)] {
                let params =
                    Variables::from([(0x8d, Value::Integer(side)), (0x8e, Value::Integer(weight))]);
                let mut host = RoomScriptWorld::new(&mut room.world, publisher);
                assert!(!crate::script_init::WorldMessaging::route_game_message(
                    &mut host,
                    site,
                    topic + 1,
                    &params
                ));
                // Only the two upstream instance inputs are supplied by the test.
                // The original broadcast reads them and binds the message slots.
                mode_vm
                    .set_instance_variable(1, 4914, Value::Integer(side), &mut host)
                    .unwrap();
                mode_vm
                    .set_instance_variable(1, 13151, Value::Integer(weight), &mut host)
                    .unwrap();
                assert!(mode_vm.run_host_action(1, sender.pos, &mut host).unwrap());
                let sent = mode_vm.snapshot().unwrap();
                assert!(sent.diagnostics.is_empty(), "{:?}", sent.diagnostics);
                let outgoing = &room.world.resource::<Receivers>().pending;
                assert_eq!(outgoing.len(), 1);
                assert_eq!(
                    outgoing[0],
                    (
                        GAME_MODE_ENTITY,
                        RoomMessage {
                            id: topic,
                            parameters: params
                        }
                    )
                );
                room.prepare_spatial_frame(tick).unwrap();
                assert_eq!(room.world.resource::<Receivers>().pending.len(), 1);
                // A same-tick body replacement can force a fresh actor query.
                // The placed inbox belongs to the next tick, as on a cache hit.
                room.sample_spatial_frame(tick, true).unwrap();
                assert_eq!(room.world.resource::<Receivers>().pending.len(), 1);
                assert_eq!(histories(room), before);
                tick += 1;
                room.prepare_spatial_frame(tick).unwrap();
                let mounted = room.world.resource::<Receivers>();
                assert!(mounted.pending.is_empty());
                assert_eq!(mounted.listeners.len(), 10);
                let mut seen = BTreeSet::new();
                let mut active = 0;
                for listener in &mounted.listeners {
                    let snap = listener.vm.snapshot().unwrap();
                    assert!(seen.insert(snap.entity));
                    assert!(snap.diagnostics.is_empty(), "{:?}", snap.diagnostics);
                    let previous = &before[&snap.entity];
                    assert!(
                        snap.frame_actions
                            .iter()
                            .take(previous.len())
                            .eq(previous.iter())
                    );
                    for (index, action) in snap.frame_actions.iter().enumerate() {
                        assert_eq!(action.callout.serial, index as u32 + 1);
                    }
                    let vars = &snap.instances[&1].variables;
                    assert_eq!(vars[&4914], Value::Integer(side));
                    assert_eq!(vars[&13151], Value::Integer(weight));
                    if vars[&1777] == Value::Integer(side) {
                        assert_eq!(&snap.frame_actions, previous);
                        continue;
                    }
                    active += 1;
                    assert_eq!(snap.frame_actions.len(), previous.len() + 2);
                    for (id, team) in [(9252, side), (8959, 1 - side)] {
                        assert_eq!(
                            vars[&id],
                            Value::Array(
                                teams[team as usize]
                                    .iter()
                                    .copied()
                                    .map(Value::Entity)
                                    .collect()
                            )
                        );
                    }
                    let binding = &maps
                        .area_placements(map_id, mode)
                        .iter()
                        .find(|row| row.placeable | MAP_ENTITY_BIT == snap.entity)
                        .unwrap()
                        .script_bindings[0];
                    let receiver = assets.graphs().graph(binding.graph).unwrap();
                    let published: Vec<_> = snap
                        .frame_actions
                        .iter()
                        .skip(previous.len())
                        .map(|action| {
                            let node = receiver.node(action.callout.position).unwrap();
                            ["m_effect", "m_9CCD4C7F"].map(|field| {
                                script_expr::dynamic(node.field(field).unwrap())
                                    .unwrap()
                                    .unwrap()
                                    .id
                            })
                        })
                        .collect();
                    let scores: Vec<(i64, Vec<[u32; 2]>)> = serde_json::from_value(
                        fixture["scores"][format!("{:x}", binding.graph)].clone(),
                    )
                    .unwrap();
                    assert_eq!(
                        published,
                        scores.into_iter().find(|v| v.0 == weight).unwrap().1
                    );
                }
                assert_eq!(active, 5);
                before = histories(room);
            }
            tick += 1;
            room.prepare_spatial_frame(tick).unwrap();
            assert_eq!(histories(room), before);
            assert!(before.values().all(|history| history.len() == 4));
        }
    }

    #[test]
    fn placement_rollback_and_retirement_contract() {
        let fixture: Json = serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/placement-rollback-v1.json"
        ))
        .expect("parse placement-rollback-v1.json");
        let topic = u64::from_str_radix(
            fixture["topic"].as_str().unwrap().trim_start_matches("0x"),
            16,
        )
        .unwrap();
        let existing_wire = u32::from_str_radix(
            fixture["existing_wire"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap();
        let first_new_wire = u32::from_str_radix(
            fixture["first_new_wire"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap();
        let failing_new_wire = u32::from_str_radix(
            fixture["failing_new_wire"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap();
        let expected = &fixture["expected"];

        let graph_id = 42u32;
        let mode_guid = 0x0230_0000_0000_0020u64;
        let bundle = serde_json::json!({
            "version": 1,
            "missing": [],
            "graphs": [{
                "index": graph_id,
                "items": 0,
                "nodes": [],
                "states": [],
                "entries": [],
                "remote": [],
                "sync_vars": [],
                "containers": {},
                "unknown_nodes": [],
                "fields": {},
                "header": {
                    "m_nodesBitCount": 4,
                    "m_statesBitCount": 4,
                    "m_remoteSyncNodesBitCount": 4,
                    "m_syncVarsBitCount": 4
                }
            }],
            "bodies": {},
            "modes": {
                format!("0x{mode_guid:016X}"): {
                    "graph": graph_id,
                    "teams": {}
                }
            }
        });
        let graphs = Arc::new(
            GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).expect("graph store"),
        );

        let ground = Arc::new(crate::game_combat::tests::fixture_ground());
        let mut room = RoomSimulation::new(crate::game_combat::tests::fixture_bots()).unwrap();
        room.enable_spatial_queries(false, ground, super::super::RoomSpatialNeeds::EntityFacts);
        room.config_mut().script_graphs = Some((Arc::clone(&graphs), mode_guid));

        let make_binding = |wire: u32, graph: u32| Binding {
            wire,
            position: [0.0, 0.0, 0.0],
            roots: vec![Root::new(1, graph)],
            topics: BTreeSet::from([topic]),
        };

        // 1. Mount an existing valid receiver.
        room.mount_placed_messages(vec![make_binding(existing_wire, graph_id)])
            .expect("mount initial receiver");
        assert_eq!(
            room.world.resource::<Receivers>().listeners.len(),
            expected["rollback_preserves_existing_count"]
                .as_u64()
                .unwrap() as usize
        );
        let initial_subject_count = room
            .world
            .query::<&RoomPublicationSubject>()
            .iter(&room.world)
            .count();

        // 2. Negative: mount 2 receivers where the second fails -> rollback newly spawned subjects
        //    and preserve existing receiver & error source wire.
        let err = room
            .mount_placed_messages(vec![
                make_binding(first_new_wire, graph_id),
                make_binding(failing_new_wire, 999_999),
            ])
            .expect_err("second receiver must fail");
        assert!(
            err.to_string()
                .contains(expected["error_contains_failing_wire"].as_str().unwrap()),
            "unexpected error: {err}"
        );
        assert_eq!(
            room.world.resource::<Receivers>().listeners.len(),
            expected["rollback_preserves_existing_count"]
                .as_u64()
                .unwrap() as usize
        );
        assert_eq!(
            room.world
                .query::<&RoomPublicationSubject>()
                .iter(&room.world)
                .count(),
            initial_subject_count
        );

        // 3. Positive + retry: broadcast once, advance once, then advance again without new broadcast.
        let sender_entity = room.world.spawn_empty().id();
        let site = Site {
            entity: GAME_MODE_ENTITY,
            instance: 1,
            graph: graph_id,
            node: Some(0),
        };
        assert!(broadcast(
            &mut room.world,
            sender_entity,
            site,
            topic,
            &Variables::new()
        ));
        assert_eq!(
            room.world.resource::<Receivers>().pending.len(),
            expected["broadcast_count_after_single_send"]
                .as_u64()
                .unwrap() as usize
        );
        room.prepare_spatial_frame(1).unwrap();
        assert!(room.world.resource::<Receivers>().pending.is_empty());
        // Retry / next tick without new broadcast does not re-queue.
        room.prepare_spatial_frame(2).unwrap();
        assert!(room.world.resource::<Receivers>().pending.is_empty());

        // 4. Boundary: queue a message, retire the receiver, then remount the same wire ID.
        assert!(broadcast(
            &mut room.world,
            sender_entity,
            site,
            topic,
            &Variables::new()
        ));
        assert!(room.retire_placed_receiver(existing_wire));
        assert!(!room.retire_placed_receiver(existing_wire));
        room.mount_placed_messages(vec![make_binding(existing_wire, graph_id)])
            .expect("remount retired wire");
        assert_eq!(
            !room.world.resource::<Receivers>().pending.is_empty(),
            expected["retired_consumes_stale_messages"]
                .as_bool()
                .unwrap()
        );
    }

    fn retirement_fixture() -> Json {
        serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/placed-receiver-retirement-v1.json"
        ))
        .expect("parse placed-receiver-retirement-v1.json")
    }

    fn parse_hex_u64(raw: &Json) -> u64 {
        u64::from_str_radix(raw.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
    }

    fn parse_hex_u32(raw: &Json) -> u32 {
        u32::from_str_radix(raw.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
    }

    fn build_passive_fault_room(
        fixture: &Json,
        mutate_shared_team: bool,
    ) -> (RoomSimulation, u64, u32, u32) {
        use serde_json::json;
        let input = &fixture["input"];
        let topic = parse_hex_u64(&input["topic"]);
        let faulting_wire = parse_hex_u32(&input["faulting_wire"]);
        let adjacent_wire = parse_hex_u32(&input["adjacent_wire"]);
        let prior_team = input["prior_team"].as_i64().unwrap() as i8;
        let assigned_team = input["assigned_team"].as_i64().unwrap();
        let state_burst = input["state_burst"].as_u64().unwrap() as usize;
        let mode_guid = 0x0230_0000_0000_0020u64;

        let topic_var = json!({"$": "STUConfigVarGameMessage", "m_gameMessage": input["topic"]});
        let dyn_var = |slot: u32| json!({"$": "STUConfigVarDynamic", "m_identifier": slot, "m_60DB8F99": false});

        let mut links = Vec::new();
        if mutate_shared_team {
            links.push(json!([1, "m_inPlug"]));
        }
        links.extend(vec![json!([2, "m_beginPlug"]); state_burst]);

        let faulting_graph = json!({
            "index": 101,
            "items": 3,
            "entries": [0],
            "states": [2],
            "remote": [],
            "sync_vars": [],
            "containers": {},
            "fields": {},
            "unknown_nodes": [],
            "header": {
                "m_nodesBitCount": 4,
                "m_statesBitCount": 4,
                "m_remoteSyncNodesBitCount": 4,
                "m_syncVarsBitCount": 4
            },
            "nodes": [
                {
                    "pos": 0, "uid": 0, "rid": 0, "remote": -1, "state": null,
                    "client_only": false, "server_only": false,
                    "class": "STUStatescriptEntryGameMessage",
                    "fields": {
                        "m_gameMessage": topic_var,
                        "m_B60ABDA4": dyn_var(81),
                        "m_outPlug": {"$": "STUStatescriptOutputPlug", "links": links}
                    }
                },
                {
                    "pos": 1, "uid": 1, "rid": 1, "remote": -1, "state": null,
                    "client_only": false, "server_only": false,
                    "class": "STU_0F647E55",
                    "fields": {
                        "m_ADEB6E05": true,
                        "m_targets": {"$": "STU_B5A0CAF0"},
                        "m_67465E75": assigned_team,
                        "m_outPlug": {"$": "STUStatescriptOutputPlug", "links": []}
                    }
                },
                {
                    "pos": 2, "uid": 2, "rid": 2, "remote": -1, "state": 0,
                    "client_only": false, "server_only": false,
                    "class": "STUStatescriptStateWait",
                    "fields": {
                        "m_2BBEEAB8": true,
                        "m_timeout": {"$": "STUConfigVarFloat", "m_value": 60.0}
                    }
                }
            ]
        });
        let adjacent_graph = json!({
            "index": 102,
            "items": 1,
            "entries": [0],
            "states": [],
            "remote": [],
            "sync_vars": [],
            "containers": {},
            "fields": {},
            "unknown_nodes": [],
            "header": {
                "m_nodesBitCount": 4,
                "m_statesBitCount": 4,
                "m_remoteSyncNodesBitCount": 4,
                "m_syncVarsBitCount": 4
            },
            "nodes": [
                {
                    "pos": 0, "uid": 0, "rid": 0, "remote": -1, "state": null,
                    "client_only": false, "server_only": false,
                    "class": "STUStatescriptEntryGameMessage",
                    "fields": {
                        "m_gameMessage": topic_var,
                        "m_B60ABDA4": dyn_var(81)
                    }
                }
            ]
        });
        let bundle = json!({
            "version": 1,
            "missing": [],
            "bodies": {},
            "graphs": [faulting_graph, adjacent_graph],
            "modes": {
                format!("0x{mode_guid:016X}"): {
                    "graph": 102,
                    "teams": {}
                }
            }
        });
        let graphs = Arc::new(
            GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).expect("graph store"),
        );
        let ground = Arc::new(crate::game_combat::tests::fixture_ground());
        let mut room = RoomSimulation::new(crate::game_combat::tests::fixture_bots()).unwrap();
        room.enable_spatial_queries(false, ground, super::super::RoomSpatialNeeds::EntityFacts);
        room.config_mut().script_graphs = Some((Arc::clone(&graphs), mode_guid));
        room.world.insert_resource(
            crate::room_script_world::components::RoomPlacementIdentities(
                std::collections::BTreeSet::from([faulting_wire, adjacent_wire]),
            ),
        );
        room.world
            .insert_resource(RoomPlacementTeams(std::collections::BTreeMap::from([(
                faulting_wire,
                prior_team,
            )])));
        room.mount_placed_messages(vec![
            Binding {
                wire: faulting_wire,
                position: [0.0, 0.0, 0.0],
                roots: vec![Root::new(1, 101)],
                topics: BTreeSet::from([topic]),
            },
            Binding {
                wire: adjacent_wire,
                position: [1.0, 0.0, 0.0],
                roots: vec![Root::new(1, 102)],
                topics: BTreeSet::from([topic]),
            },
        ])
        .expect("mount passive receivers");
        (room, topic, faulting_wire, adjacent_wire)
    }

    #[test]
    fn independent_passive_fault_retires_once_and_delivers_to_adjacent_receivers() {
        let fixture = retirement_fixture();
        let (mut room, topic, faulting_wire, adjacent_wire) =
            build_passive_fault_room(&fixture, false);
        let sender_entity = room.world.spawn_empty().id();
        let site = Site {
            entity: GAME_MODE_ENTITY,
            instance: 1,
            graph: 102,
            node: Some(0),
        };
        assert!(broadcast(
            &mut room.world,
            sender_entity,
            site,
            topic,
            &Variables::new()
        ));

        // Independent fault must NOT kill the room.
        room.prepare_spatial_frame(1).expect("room stays live");
        assert!(room.is_placed_receiver_retired(faulting_wire));
        assert!(!room.is_placed_receiver_retired(adjacent_wire));
        let retirements = room.take_placed_receiver_retirements();
        assert_eq!(
            retirements.len(),
            fixture["expected"]["independent_retirement_count"]
                .as_u64()
                .unwrap() as usize
        );
        assert_eq!(retirements[0].wire, faulting_wire);
        assert!(matches!(
            retirements[0].reason,
            PlacedReceiverRetirementReason::IndependentFault(_)
        ));
        // Duplicate explicit retire on an already-retired wire emits nothing extra.
        assert!(!room.retire_placed_receiver(faulting_wire));
        assert!(room.take_placed_receiver_retirements().is_empty());

        // Adjacent receiver stays live and received the broadcast once.
        let receivers = room.world.resource::<Receivers>();
        assert!(receivers.pending.is_empty());
        assert_eq!(receivers.listeners.len(), 1);
        let snap = receivers.listeners[0].vm.snapshot().unwrap();
        assert_eq!(snap.entity, adjacent_wire);
        assert_eq!(
            snap.instances[&1].variables.get(&81),
            Some(&Value::Entity(GAME_MODE_ENTITY))
        );
        // Only the adjacent subject remains mounted.
        let remaining_wires: Vec<u32> = room
            .world
            .query::<&RoomPublicationSubject>()
            .iter(&room.world)
            .map(|s| s.wire)
            .collect();
        assert_eq!(remaining_wires, vec![adjacent_wire]);

        // Subsequent idle frame delivers nothing extra.
        room.prepare_spatial_frame(2).expect("idle frame");
        assert!(room.world.resource::<Receivers>().pending.is_empty());
    }

    #[test]
    fn shared_write_passive_fault_exits_entire_room() {
        let fixture = retirement_fixture();
        let (mut room, topic, faulting_wire, adjacent_wire) =
            build_passive_fault_room(&fixture, true);
        let sender_entity = room.world.spawn_empty().id();
        let site = Site {
            entity: GAME_MODE_ENTITY,
            instance: 1,
            graph: 102,
            node: Some(0),
        };
        assert!(broadcast(
            &mut room.world,
            sender_entity,
            site,
            topic,
            &Variables::new()
        ));

        let err = room
            .prepare_spatial_frame(1)
            .expect_err("shared write fault must exit the room");
        assert!(
            matches!(err, CombatError::PlacementScript(_)),
            "unexpected error: {err}"
        );
        assert!(!room.is_placed_receiver_retired(faulting_wire));
        assert!(!room.is_placed_receiver_retired(adjacent_wire));
        assert!(room.take_placed_receiver_retirements().is_empty());
    }
}
