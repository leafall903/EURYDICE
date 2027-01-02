//! Mount placed pickup scripts on room ECS subjects and supply player contacts.

use std::{io, sync::Arc, time::Duration};

use bevy_ecs::resource::Resource;

use super::{CombatError, Entity, PlayerBodyState, RoomSimulation};
use crate::{
    game_content::HealthPackPlacement,
    room_primitives::MAP_ENTITY_BIT,
    room_script_world::{
        RoomScriptWorld,
        components::{
            ScriptEnvResource, ScriptPoseComponent, ScriptRequestsOutboxComponent,
            ScriptSubjectComponent,
        },
    },
    script_expr::{self, EmptyContext},
    script_graph::GraphStore,
    script_init::{Component, MAX_INIT_WORK, Root, Snapshot, StateKind},
    script_runtime::FRAME_MS,
    script_wire::{Value, Variables},
};

const PICKUP_CONTACT: u64 = 0x0240_0000_0000_0643;
const HACK_OWNER: u32 = 6396;
/// Horizontal radius shared by pickup contact and reticle health-pack targeting.
const PICKUP_CONTACT_RADIUS: f64 = 1.6;
const PICKUP_CONTACT_HALF_HEIGHT: f64 = 1.5;

/// Scores a health pack against a normalized aim ray without a fixed cone angle.
///
/// Returns `(reticle_angular_error, forward_distance)` when the pack lies within
/// `range`, in front of `origin`, and the ray intersects its pickup volume
/// ([`PICKUP_CONTACT_RADIUS`]).
pub(crate) fn health_pack_reticle_score(
    origin: [f64; 3],
    aim: [f64; 3],
    pack_position: [f64; 3],
    range: f64,
) -> Option<(f64, f64)> {
    let delta = std::array::from_fn(|i| pack_position[i] - origin[i]);
    let distance = crate::static_ray::norm(delta);
    if distance > range {
        return None;
    }
    if distance <= 1e-6 {
        return Some((0.0, 0.0));
    }
    let proj: f64 = delta.iter().zip(aim).map(|(a, b)| a * b).sum();
    if proj <= 0.0 {
        return None;
    }
    let dist_sq: f64 = delta.iter().map(|c| c * c).sum();
    let perp_sq = (dist_sq - proj * proj).max(0.0);
    if perp_sq > PICKUP_CONTACT_RADIUS * PICKUP_CONTACT_RADIUS {
        return None;
    }
    let angular_error = 1.0 - (proj / distance).clamp(-1.0, 1.0);
    Some((angular_error, proj))
}

fn select_reticle_health_pack(
    world: &bevy_ecs::world::World,
    spatial: Option<&super::RoomSpatialFrame>,
    position: [f64; 3],
    forward: [f64; 3],
    range: f64,
) -> Option<(Entity, (f64, f64))> {
    if !range.is_finite()
        || range <= 0.0
        || !position.iter().all(|c| c.is_finite())
        || !forward.iter().all(|c| c.is_finite())
    {
        return None;
    }
    let fwd_len = crate::static_ray::norm(forward);
    if fwd_len <= 1e-6 {
        return None;
    }
    let aim = forward.map(|c| c / fwd_len);
    let pickups = world.get_resource::<PlacedPickups>()?;
    pickups
        .0
        .iter()
        .filter_map(|&subject| {
            let pickup = world.get::<HealthPackComponent>(subject)?;
            let score = health_pack_reticle_score(position, aim, pickup.position, range)?;
            if score.1 > 1e-6 {
                if let Some(frame) = spatial {
                    if frame.line_clear(position, pickup.position) == Some(false) {
                        return None;
                    }
                }
            }
            Some((subject, score))
        })
        .min_by(|(_, left), (_, right)| {
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.total_cmp(&right.1))
        })
}

/// Returns the best reticle score among valid, LOS-clear placed health packs.
pub(crate) fn best_reticle_health_pack_score(
    world: &bevy_ecs::world::World,
    spatial: Option<&super::RoomSpatialFrame>,
    position: [f64; 3],
    forward: [f64; 3],
    range: f64,
) -> Option<(f64, f64)> {
    select_reticle_health_pack(world, spatial, position, forward, range).map(|(_, score)| score)
}

#[derive(Resource)]
struct PlacedPickups(Vec<Entity>);

#[derive(bevy_ecs::component::Component)]
struct HealthPackComponent {
    entity: u32,
    position: [f64; 3],
    vm: Component,
    hacked_by: Option<(u32, u8, u32)>,
    applied_hack_owner: u32,
}

impl HealthPackComponent {
    fn cooling(&self) -> bool {
        self.vm.snapshot().is_some_and(|snapshot| {
            snapshot.instances.values().any(|instance| {
                instance
                    .states
                    .values()
                    .any(|state| state.active && state.kind == StateKind::ChaseVar)
            })
        })
    }
}

impl RoomSimulation {
    pub(crate) fn mount_placed_pickups(
        &mut self,
        graphs: &Arc<GraphStore>,
        mode: u64,
        placements: &[HealthPackPlacement<'_>],
    ) -> io::Result<()> {
        if placements.is_empty() {
            return Ok(());
        }
        if !self.world.contains_resource::<ScriptEnvResource>() {
            self.world
                .insert_resource(ScriptEnvResource::new(Arc::clone(graphs), mode));
        }
        let mut pickups = Vec::new();
        for placement in placements {
            let Some(placeable) = placement.spec.placeable else {
                return Err(io::Error::other("pickup has no map entity identity"));
            };
            let entity = MAP_ENTITY_BIT | placeable;
            let position = placement.spec.position;
            let mut roots = Vec::new();
            for binding in placement.scripts {
                let mut root = Root::new(
                    u16::try_from(roots.len() + 1).map_err(io::Error::other)?,
                    binding.graph,
                );
                for (&id, expression) in &binding.variables {
                    root.variables.insert(
                        id,
                        script_expr::evaluate(expression, &mut EmptyContext)
                            .map_err(io::Error::other)?,
                    );
                }
                roots.push(root);
            }
            let subject = self
                .world
                .spawn((
                    ScriptSubjectComponent {
                        entity,
                        ..Default::default()
                    },
                    ScriptPoseComponent {
                        position,
                        ..Default::default()
                    },
                    ScriptRequestsOutboxComponent::default(),
                ))
                .id();
            let vm = Component::start_with_public_schema(
                Arc::clone(graphs),
                entity,
                Variables::new(),
                roots,
                0,
                &mut RoomScriptWorld::new(&mut self.world, subject),
                MAX_INIT_WORK,
            )
            .map_err(io::Error::other)?;
            if !vm.snapshot().is_some_and(|snapshot| {
                snapshot.instances.values().any(|instance| {
                    graphs.graph(instance.graph).is_some_and(|graph| {
                        graph.nodes.iter().any(|node| {
                            node.class == "STUStatescriptEntryGameMessage"
                                && node.game_message_id() == Some(PICKUP_CONTACT)
                        })
                    })
                })
            }) {
                return Err(io::Error::other(format!(
                    "placed entity {entity:08X} has no pickup contact receiver: {:?}",
                    vm.snapshot().map(|snapshot| &snapshot.diagnostics),
                )));
            }
            self.world.entity_mut(subject).insert(HealthPackComponent {
                entity,
                position,
                vm,
                hacked_by: None,
                applied_hack_owner: 0,
            });
            pickups.push(subject);
        }
        self.world.insert_resource(PlacedPickups(pickups));
        Ok(())
    }

    pub(crate) fn placed_pickup_snapshots(&self) -> impl Iterator<Item = &Snapshot> {
        self.world
            .get_resource::<PlacedPickups>()
            .into_iter()
            .flat_map(|pickups| &pickups.0)
            .filter_map(|&subject| {
                self.world
                    .get::<HealthPackComponent>(subject)?
                    .vm
                    .snapshot()
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn hack_health_pack(
        &mut self,
        position: [f64; 3],
        forward: [f64; 3],
        range: f64,
        duration_ticks: u32,
        owner: u32,
        team: u8,
        tick: u32,
    ) -> bool {
        if duration_ticks == 0 {
            return false;
        }
        let spatial = self.spatial_frame();
        let target =
            select_reticle_health_pack(&self.world, spatial.as_deref(), position, forward, range)
                .map(|(subject, _)| subject);
        let Some(mut pickup) =
            target.and_then(|subject| self.world.get_mut::<HealthPackComponent>(subject))
        else {
            return false;
        };
        pickup.hacked_by = Some((owner, team, tick.saturating_add(duration_ticks)));
        true
    }

    pub(super) fn step_placed_pickups(
        &mut self,
        tick: u32,
        now: Duration,
    ) -> Result<(), CombatError> {
        let Some(pickups) = self.world.remove_resource::<PlacedPickups>() else {
            return Ok(());
        };
        let result = self.step_pickup_components(&pickups.0, tick, now);
        self.world.insert_resource(pickups);
        result
    }

    fn step_pickup_components(
        &mut self,
        pickups: &[Entity],
        tick: u32,
        now: Duration,
    ) -> Result<(), CombatError> {
        let spatial = self.spatial_frame();
        let mut env = self.world.resource_mut::<ScriptEnvResource>();
        env.spatial_frame = spatial;
        env.frame = tick;
        env.now_secs = now.as_secs_f64();

        let frame = u32::try_from(now.as_millis() / u128::from(FRAME_MS)).unwrap_or(u32::MAX);
        for &subject in pickups {
            let mut pickup = self
                .world
                .entity_mut(subject)
                .take::<HealthPackComponent>()
                .expect("mounted health pack component");
            let result = self.step_pickup(subject, &mut pickup, frame, tick, now);
            self.world.entity_mut(subject).insert(pickup);
            result?;
        }
        Ok(())
    }

    fn step_pickup(
        &mut self,
        subject: Entity,
        pickup: &mut HealthPackComponent,
        frame: u32,
        tick: u32,
        now: Duration,
    ) -> Result<(), CombatError> {
        if pickup.hacked_by.is_some_and(|(_, _, until)| tick >= until) {
            pickup.hacked_by = None;
        }
        if u64::from(frame) * FRAME_MS >= pickup.vm.now_ms() {
            let mut host = RoomScriptWorld::new(&mut self.world, subject);
            pickup
                .vm
                .advance_frame(frame, &mut host)
                .map_err(CombatError::PlacementScript)?;
        }
        if pickup.cooling() {
            return Ok(());
        }

        // Sample Hack for the next pickup. The running authored chase keeps its own rate.
        let owner = pickup.hacked_by.map_or(0, |(owner, _, _)| owner);
        if owner != pickup.applied_hack_owner {
            let mut host = RoomScriptWorld::new(&mut self.world, subject);
            pickup
                .vm
                .set_entity_variable(HACK_OWNER, Value::Entity(owner), &mut host)
                .map_err(CombatError::PlacementScript)?;
            pickup.applied_hack_owner = owner;
        }

        let candidates: Vec<_> = self
            .actors_index()
            .players_by_wire
            .iter()
            .filter_map(|(&wire, &entity)| {
                let player = self.world.get::<PlayerBodyState>(entity)?;
                let health = player.vitals()?;
                let [x, y, z] = player.mover.pose().position;
                let [px, py, pz] = pickup.position;
                (player.alive()
                    && health.total() + 0.5 < health.maximum()
                    && (x - px).hypot(z - pz) <= PICKUP_CONTACT_RADIUS
                    && (y - py).abs() <= PICKUP_CONTACT_HALF_HEIGHT
                    && pickup
                        .hacked_by
                        .is_none_or(|(_, team, _)| team == player.team)
                    && !self.actor_is_anti_healed(wire, tick))
                .then_some(wire)
            })
            .collect();
        for wire in candidates {
            pickup
                .vm
                .queue_entity_message_from(wire, PICKUP_CONTACT, Variables::new())
                .map_err(CombatError::PlacementScript)?;
            let mut host = RoomScriptWorld::new(&mut self.world, subject);
            pickup
                .vm
                .run_now(&mut host)
                .map_err(CombatError::PlacementScript)?;
            let requests = self
                .world
                .get_mut::<ScriptRequestsOutboxComponent>(subject)
                .expect("mounted placement outbox")
                .script_requests
                .take();
            if self.settle_placement_requests(pickup.entity, requests, tick, now)?
                || pickup.cooling()
            {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reticle_score_prefers_on_axis_pack_over_closer_off_axis_pack() {
        let origin = [0.0, 0.0, 0.0];
        let aim = [0.0, 0.0, 1.0];
        let off_axis_near = health_pack_reticle_score(origin, aim, [1.2, 0.0, 4.0], 15.0).unwrap();
        let on_axis_far = health_pack_reticle_score(origin, aim, [0.0, 0.0, 10.0], 15.0).unwrap();
        assert!(on_axis_far.0 < off_axis_near.0);
    }

    #[test]
    fn reticle_score_breaks_collinear_ties_by_nearest_distance() {
        let origin = [0.0, 0.0, 0.0];
        let aim = [0.0, 0.0, 1.0];
        let near = health_pack_reticle_score(origin, aim, [0.0, 0.0, 4.0], 15.0).unwrap();
        let far = health_pack_reticle_score(origin, aim, [0.0, 0.0, 10.0], 15.0).unwrap();
        assert_eq!(near.0, far.0);
        assert!(near.1 < far.1);
    }

    #[test]
    fn reticle_score_rejects_out_of_range_behind_and_outside_volume() {
        let origin = [0.0, 0.0, 0.0];
        let aim = [0.0, 0.0, 1.0];
        assert!(health_pack_reticle_score(origin, aim, [0.0, 0.0, 16.0], 15.0).is_none());
        assert!(health_pack_reticle_score(origin, aim, [0.0, 0.0, -3.0], 15.0).is_none());
        assert!(health_pack_reticle_score(origin, aim, [2.5, 0.0, 8.0], 15.0).is_none());
        assert!(health_pack_reticle_score(origin, aim, [0.0, 0.0, 0.0], 15.0).is_some());
    }
}
