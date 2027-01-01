//! Mode-local ENTITY roots. Never promote catalog rows to scene identities.
use super::*;
use crate::{
    game_combat::dynamic_definitions,
    game_content::{HealthPackPlacement, MapCatalog, PlacementScriptBinding},
    pvp_mode::route_gate_effects::PreparedGateEffect,
    room_script_world::components::{
        RoomPlacementIdentities, RoomPlacementTeams, RoomPublicationModeInputs, RoomStartupScripts,
    },
    scene_assets::JunkensteinGate,
    script_init::{InitFault, Issue},
    world::GAME_MODE_ENTITY,
};
use std::collections::BTreeMap;

// Only defects in the candidate's authored data may skip a scene. Broken
// room invariants and runtime faults must still abort preparation.
fn invalid_binding(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

pub(crate) struct SceneBindings<'a> {
    pub(crate) catalog: &'a MapCatalog,
    pub(crate) map: &'a GameMap,
    pub(crate) areas: &'a [Binding],
    pub(crate) route_effects: &'a [PreparedGateEffect],
    pub(crate) packs: &'a [HealthPackPlacement<'a>],
    pub(crate) gate: Option<&'a JunkensteinGate>,
}

impl SceneBindings<'_> {
    // Specialized hosts own their bindings, not every graph on the same ENTITY.
    fn claimed(&self) -> BTreeSet<(u32, u32)> {
        let map = self.map;
        let mut claimed = BTreeSet::new();
        let mut claim = |id, bindings: &[PlacementScriptBinding]| {
            claimed.extend(bindings.iter().map(|b| (id, b.graph)));
        };
        for obj in &map.objectives {
            if let Some(id) = obj.placeable {
                claim(id, &obj.script_bindings);
                claim(id, obj.initialization_script.as_slice());
            }
            if let Some(id) = obj.outline {
                claim(id, &obj.outline_script_bindings);
            }
        }
        if let Some(route) = &map.payload_route {
            for point in route.waypoints.values() {
                claim(point.placeable, &point.script_bindings);
            }
            for (&id, bindings) in &route.barrier_scripts {
                claim(id, bindings);
            }
        }
        if let Some(course) = &map.capture_course {
            for (&id, bindings) in &course.barrier_scripts {
                claim(id, bindings);
            }
        }
        for area in &map.spawn_room_script_placements {
            claim(area.placeable, &area.script_bindings);
        }
        for row in self.catalog.voice_placements(map.map_guid, map.mode_guid) {
            claim(row.placeable, &row.script_bindings);
        }
        for pack in self.packs {
            if let Some(id) = pack.spec.placeable {
                claim(id, pack.scripts);
            }
        }
        claimed.extend(
            self.route_effects
                .iter()
                .flat_map(PreparedGateEffect::bindings),
        );
        if let Some(gate) = self.gate {
            claimed.insert((gate.entity & !MAP_ENTITY_BIT, gate.graph));
        }
        for area in self.areas {
            let id = area.wire & !MAP_ENTITY_BIT;
            claimed.extend(area.roots.iter().map(|root| (id, root.graph)));
        }
        claimed
    }

    fn prepare(&self, world: &World, graphs: &GraphStore) -> io::Result<Vec<Plan>> {
        let map = self.map;
        let rows = self.catalog.direct_placements(map.map_guid, map.mode_guid);
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let identities = world
            .get_resource::<RoomPlacementIdentities>()
            .ok_or_else(|| io::Error::other("missing scene placement identities"))?;
        let active: BTreeSet<_> = map.placeables.iter().copied().collect();
        let claimed = self.claimed();
        let mut plans = Vec::new();
        for row in rows {
            let wire = MAP_ENTITY_BIT | row.placeable;
            // Visual replacement can remove a base placement after identities
            // are frozen. Rigid bodies already own both addressing and lifetime.
            if !active.contains(&row.placeable)
                || !identities.0.contains(&wire)
                || dynamic_definitions::exists(world, wire).is_some()
            {
                continue;
            }
            let mut roots = Vec::new();
            for (index, binding) in row.script_bindings.iter().enumerate() {
                if claimed.contains(&(row.placeable, binding.graph))
                    || graphs.is_client_only_graph(binding.graph)
                {
                    continue;
                }
                if graphs.graph(binding.graph).is_none() {
                    return Err(invalid_binding(format_args!(
                        "missing ENTITY graph {} for placement {}",
                        binding.graph, row.placeable
                    )));
                }
                // Keep the original public ordinal across specialized bindings.
                let id = u16::try_from(index + 1).map_err(invalid_binding)?;
                let mut root = Root::new(id, binding.graph);
                for (&key, operand) in &binding.variables {
                    root.variables.insert(
                        key,
                        script_expr::evaluate(operand, &mut EmptyContext)
                            .map_err(invalid_binding)?,
                    );
                }
                roots.push(root);
            }
            if !roots.is_empty() {
                plans.push(Plan {
                    wire,
                    position: row.position,
                    roots,
                });
            }
        }
        Ok(plans)
    }
}

struct Plan {
    wire: u32,
    position: [f64; 3],
    roots: Vec<Root>,
}

#[derive(Clone)]
pub(super) struct Registry {
    mode: u64,
    graphs: Arc<GraphStore>,
    actors: Arc<BTreeMap<u32, Entity>>,
}

#[derive(bevy_ecs::component::Component)]
struct Attachment(Option<Component>);

// Retain the inbox for the entire mount, even after this actor has started.
// A successful mount requires every staged send to bind to a live VM entry.
#[derive(bevy_ecs::component::Component, Default)]
struct Opening(Vec<(u32, RoomMessage)>);

fn report_new_diagnostics(vm: &Component, previous: usize) {
    if let Some(snapshot) = vm.snapshot() {
        for issue in snapshot.diagnostics.iter().skip(previous) {
            orpheus_core::log_warn!(
                "placement",
                "ENTITY script {:?}: {:?}",
                issue.site,
                issue.issue
            );
        }
    }
}

impl RoomSimulation {
    pub(crate) fn mount_direct_placements(
        &mut self,
        graphs: &Arc<GraphStore>,
        scene: SceneBindings<'_>,
        inputs: &Variables,
    ) -> io::Result<bool> {
        let plans = scene.prepare(&self.world, graphs)?;
        if plans.is_empty() {
            return Ok(false);
        }
        self.mount_direct_plans(graphs, scene.map.mode_guid, inputs, plans)?;
        Ok(true)
    }

    fn mount_direct_plans(
        &mut self,
        graphs: &Arc<GraphStore>,
        mode: u64,
        inputs: &Variables,
        plans: Vec<Plan>,
    ) -> io::Result<()> {
        let world = &mut self.world;
        if world.contains_resource::<Receivers>() {
            return Err(io::Error::other("placement receivers already mounted"));
        }
        let install_env = !world.contains_resource::<ScriptEnvResource>();
        if install_env {
            world.insert_resource(ScriptEnvResource::new(Arc::clone(graphs), mode));
        } else {
            let env = world.resource::<ScriptEnvResource>();
            if env.mode != mode || !Arc::ptr_eq(&env.graphs, graphs) {
                return Err(io::Error::other("inconsistent ENTITY script environment"));
            }
        }
        let mut actors = BTreeMap::new();
        for plan in &plans {
            let actor = world
                .spawn((
                    RoomPublicationSubject {
                        wire: plan.wire,
                        position: Some(plan.position),
                    },
                    RoomPublicationModeInputs(inputs.clone()),
                    Opening::default(),
                ))
                .id();
            actors.insert(plan.wire, actor);
        }
        let registry = Registry {
            mode,
            graphs: Arc::clone(graphs),
            actors: Arc::new(actors),
        };
        world.insert_resource(Receivers {
            direct: Some(registry.clone()),
            ..Default::default()
        });
        // A startup action can assign its placement a team before another
        // root fails. These writes are keyed by wire, not by the ECS actor.
        let teams = world
            .get_resource::<RoomPlacementTeams>()
            .map(|r| RoomPlacementTeams(r.0.clone()));
        let inbox_len = world
            .get_resource::<RoomStartupScripts>()
            .map(|r| r.mode_inbox.len());
        if let Err(error) = registry.start(world, graphs, plans) {
            for &actor in registry.actors.values() {
                world.despawn(actor);
            }
            world.remove_resource::<Receivers>();
            if let Some(previous) = teams {
                world.insert_resource(previous);
            } else {
                world.remove_resource::<RoomPlacementTeams>();
            }
            if let Some(len) = inbox_len {
                world
                    .resource_mut::<RoomStartupScripts>()
                    .mode_inbox
                    .truncate(len);
            }
            if install_env {
                world.remove_resource::<ScriptEnvResource>();
            }
            return Err(error);
        }
        Ok(())
    }
}

impl Registry {
    fn start(
        &self,
        world: &mut World,
        graphs: &Arc<GraphStore>,
        plans: Vec<Plan>,
    ) -> io::Result<()> {
        let mut started = Vec::with_capacity(plans.len());
        for plan in plans {
            let actor = self.actors[&plan.wire];
            world.entity_mut(actor).insert(Attachment(None));
            let recipient = Recipient {
                wire: plan.wire,
                actor,
            };
            let attempt = Attempt::begin(world, recipient, 0);
            let result = Component::start_with_public_schema(
                Arc::clone(graphs),
                plan.wire,
                Variables::new(),
                plan.roots,
                0,
                &mut RoomScriptWorld::new(world, actor),
                MAX_INIT_WORK,
            );
            if let Ok(vm) = &result {
                report_new_diagnostics(vm, 0);
            }
            let vm = attempt.finish(world, result).map_err(io::Error::other)?;
            // The VM can report a missing graph as a diagnostic and still
            // return a component for the remaining roots. Never publish that
            // partial attachment. Unsupported gameplay stays observable.
            let snapshot = vm
                .snapshot()
                .ok_or_else(|| io::Error::other("missing ENTITY startup snapshot"))?;
            if let Some(fault) = snapshot.diagnostics.iter().find(|d| {
                matches!(
                    d.issue,
                    Issue::MissingGraph(_) | Issue::MissingNode(_) | Issue::MissingState(_)
                ) || (d.site.node.is_none() && matches!(d.issue, Issue::UnsupportedField(_)))
            }) {
                return Err(invalid_binding(format_args!(
                    "invalid ENTITY startup binding at {:?}: {:?}",
                    fault.site, fault.issue
                )));
            }
            started.push((recipient, vm));
        }
        // A send to an earlier actor must bind under the same rules as a
        // forward reference. Nothing executes these queues before frame one.
        for (recipient, mut vm) in started {
            let actor = recipient.actor;
            let opening = world
                .entity_mut(actor)
                .take::<Opening>()
                .ok_or_else(|| io::Error::other("missing ENTITY startup inbox"))?;
            for (from, message) in opening.0 {
                match vm.queue_placement_message_from(from, message) {
                    Ok(0) => {
                        let error = io::Error::other("unbound ENTITY startup message");
                        recipient.report_binding(from, &error);
                        return Err(error);
                    }
                    Err(error) => {
                        recipient.report_binding(from, &error);
                        return Err(io::Error::other(error));
                    }
                    Ok(_) => {}
                }
            }
            world.entity_mut(actor).insert(Attachment(Some(vm)));
        }
        Ok(())
    }

    fn current(&self, world: &World) -> bool {
        world
            .get_resource::<ScriptEnvResource>()
            .is_some_and(|env| env.mode == self.mode && Arc::ptr_eq(&env.graphs, &self.graphs))
    }

    fn live(&self, world: &World, wire: u32) -> Option<Entity> {
        let entity = *self.actors.get(&wire)?;
        (world.get::<RoomPublicationSubject>(entity)?.wire == wire
            && world
                .get_resource::<RoomPlacementIdentities>()?
                .0
                .contains(&wire))
        .then_some(entity)
    }

    pub(super) fn step(
        &self,
        world: &mut World,
        frame: u32,
        spatial: &Arc<RoomSpatialFrame>,
    ) -> Result<(), InitFault> {
        if !self.current(world) {
            return Ok(());
        }
        for (&wire, &registered) in self.actors.iter() {
            let Some(actor) = self.live(world, wire) else {
                // A wire can be admitted again. Its retired VM and pending
                // messages must not become live merely by restoring the ID.
                if let Ok(mut actor) = world.get_entity_mut(registered) {
                    actor.remove::<Attachment>();
                }
                continue;
            };
            // Borrow the world for VM callbacks without changing the actor's
            // archetype on each sample. Reentrant delivery cannot borrow this VM.
            let Some(mut vm) = world
                .get_mut::<Attachment>(actor)
                .and_then(|mut slot| slot.0.take())
            else {
                continue;
            };
            world.entity_mut(actor).insert(RoomPublicationSample {
                time_ms: u64::from(frame) * FRAME_MS,
                spatial: Arc::clone(spatial),
            });
            let previous = vm
                .snapshot()
                .map_or(0, |snapshot| snapshot.diagnostics.len());
            let attempt = Attempt::begin(world, Recipient { wire, actor }, frame);
            let result = vm.advance_frame(frame, &mut RoomScriptWorld::new(world, actor));
            report_new_diagnostics(&vm, previous);
            if let Some(mut slot) = world.get_mut::<Attachment>(actor) {
                slot.0 = Some(vm);
            }
            attempt.finish(world, result)?;
        }
        Ok(())
    }
}

fn sender_matches(world: &World, registry: &Registry, actor: Entity, site: Site) -> bool {
    registry.current(world)
        && world
            .get::<RoomPublicationSubject>(actor)
            .is_some_and(|subject| subject.wire == site.entity)
        && (site.entity == GAME_MODE_ENTITY
            || (registry.live(world, site.entity) == Some(actor)
                && world.get::<Attachment>(actor).is_some()))
}

pub(crate) fn send(
    world: &mut World,
    actor: Entity,
    site: Site,
    target: u32,
    id: u64,
    parameters: &Variables,
) -> Option<bool> {
    let registry = world.get_resource::<Receivers>()?.direct.as_ref()?;
    if !registry.actors.contains_key(&target) {
        return None;
    }
    if site.entity == target || !sender_matches(world, registry, actor, site) {
        return Some(false);
    }
    let Some(to) = registry.live(world, target) else {
        return Some(false);
    };
    // Placement peers share this frame clock. A mode publication may use
    // match elapsed time instead, so follow the AREA receiver clock there.
    let emitted = if site.entity == GAME_MODE_ENTITY {
        None
    } else {
        world.get::<RoomPublicationSample>(actor).map(|s| s.time_ms)
    };
    let target = Recipient {
        wire: target,
        actor: to,
    };
    let accepted = deliver(world, target, site.entity, id, parameters, emitted);
    if accepted && site.entity != GAME_MODE_ENTITY {
        world.resource_mut::<Receivers>().direct_faults.sent();
    }
    Some(accepted)
}

pub(super) fn broadcast(
    world: &mut World,
    actor: Entity,
    site: Site,
    id: u64,
    parameters: &Variables,
) -> bool {
    let Some(registry) = world
        .get_resource::<Receivers>()
        .and_then(|r| r.direct.clone())
    else {
        return false;
    };
    if site.entity != GAME_MODE_ENTITY || !sender_matches(world, &registry, actor, site) {
        return false;
    }
    let mut accepted = false;
    for &wire in registry.actors.keys() {
        if let Some(to) = registry.live(world, wire) {
            accepted |= deliver(
                world,
                Recipient { wire, actor: to },
                site.entity,
                id,
                parameters,
                None,
            );
        }
    }
    accepted
}

fn deliver(
    world: &mut World,
    recipient: Recipient,
    sender: u32,
    id: u64,
    parameters: &Variables,
    emitted: Option<u64>,
) -> bool {
    let message = RoomMessage {
        id,
        parameters: parameters.clone(),
    };
    let actor = recipient.actor;
    if let Some(mut opening) = world.get_mut::<Opening>(actor) {
        if opening.0.len() >= MAX_INIT_WORK {
            world.resource_mut::<Receivers>().direct_faults.defer(
                recipient,
                sender,
                InitFault::PendingEvents {
                    limit: MAX_INIT_WORK,
                },
            );
            return false;
        }
        opening.0.push((sender, message));
        return true;
    }
    let Some(mut attachment) = world.get_mut::<Attachment>(actor) else {
        return false;
    };
    let Some(vm) = &mut attachment.0 else {
        return false;
    };
    match vm.queue_authored_room_message_from(sender, message, emitted) {
        Ok(count) => count != 0,
        Err(fault) => {
            world
                .resource_mut::<Receivers>()
                .direct_faults
                .defer(recipient, sender, fault);
            false
        }
    }
}

mod fault;
pub(super) use fault::Faults;
use fault::{Attempt, Recipient};

#[cfg(test)]
mod tests;
