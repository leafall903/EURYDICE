use super::{Entity, RoomDeployable, RoomSimulation, Value, Variables, Vec3};
use crate::game_combat::{AdmittedFlight, FlightOwnerComponent};
use crate::script_graph::{GraphStore, ProjectileDefinition, asset_guid};
use crate::script_init::HitTags;

// Engine notifications consumed by retail projectile scripts. The script
// chooses its timer, eligible shooter, explosion effects and target damage.
pub(in crate::game_combat) const LANDED: u64 = 0x0240_0000_0000_05d4;
pub(super) const DAMAGED: u64 = 0x0240_0000_0000_00c8;

pub(super) struct Fuse {
    pub(super) shot: bool,
    #[cfg(test)]
    pub(super) landed: bool,
}

impl Fuse {
    pub(super) fn new(_graph: u32) -> Self {
        Self {
            shot: false,
            #[cfg(test)]
            landed: false,
        }
    }
}

pub(in crate::game_combat) fn script(
    graphs: &GraphStore,
    body: &ProjectileDefinition,
) -> Option<u32> {
    body.graphs
        .iter()
        .filter_map(|binding| graphs.graph(binding.graph?))
        .find_map(|graph| {
            let listens = |topic| {
                graph.nodes.iter().any(|node| {
                    node.class == "STUStatescriptEntryGameMessage"
                        && node
                            .field("m_gameMessage.m_gameMessage")
                            .and_then(asset_guid)
                            == Some(topic)
                })
            };
            let timer = graph.nodes.iter().any(|n| {
                n.class == "STUStatescriptStateChaseVar"
                    && n.links("m_onFinishedPlug")
                        .filter_map(|(pos, _)| graph.node(pos?))
                        .any(|next| next.class == "STUStatescriptStateWait")
            });
            (timer && listens(LANDED) && listens(DAMAGED)).then_some(graph.index)
        })
}

impl crate::game_combat::RoomSimulation {
    /// Tell a thrown pet's own script that its flight ended. Sonic Arrow's
    /// looping scan effect hangs from this message.
    pub(in crate::game_combat) fn announce_pet_landing(&mut self, wire: u32, tick: u32) {
        if let Some(mut pet) = self.pet_mut(wire) {
            let owner = pet.owner;
            if let Some(vm) = pet.component.as_mut() {
                if let Err(err) = vm.queue_frame_message_from(
                    tick.saturating_add(1),
                    owner,
                    LANDED,
                    crate::script_wire::Variables::new(),
                ) {
                    orpheus_core::log_warn!(
                        "sim",
                        "announce_pet_landing failed for pet={wire:#x} tick={tick}: {err:?}"
                    );
                }
            }
        }
    }
}

pub(in crate::game_combat) struct FuseHit {
    wire: u32,
    flight: Option<Entity>,
    point: Vec3,
    pub(in crate::game_combat) distance: f64,
}

impl RoomDeployable {
    fn accepts_owner_shot(&self, shooter: u32, tick: u32) -> bool {
        self.owner == shooter
            && self.fuse.as_ref().is_some_and(|f| !f.shot)
            && self.component.is_some()
            && self.proximity.is_none()
            && !self.projectile_controller_stopped
            && !self.retirement_requested
            && !self.is_expired(tick)
    }
}

impl RoomSimulation {
    pub(super) fn projectile_fuse(&self, definition: u64) -> Option<Fuse> {
        let (graphs, _) = self.deployable_graphs()?;
        script(&graphs, graphs.persistent_projectile(definition)?).map(Fuse::new)
    }

    /// Compare the rewound flight segments and stationary receivers before
    /// committing any hit. The native actor and its flight are one candidate.
    pub(in crate::game_combat) fn owner_fuse_hit(
        &mut self,
        shooter: u32,
        origin: Vec3,
        direction: Vec3,
        reach: f64,
        tick: u32,
    ) -> Option<FuseHit> {
        if reach <= 0.0
            || !self
                .iter_deployables()
                .any(|(_, d)| d.owner == shooter && d.fuse.is_some())
        {
            return None;
        }
        let mut nearest = None;
        let mut limit = reach;
        let mut consider = |wire, flight, tail, head, radius| {
            if let Some(distance) = crate::static_ray::capsule_entry_distance(
                origin, direction, limit, tail, head, radius,
            ) {
                if distance < limit {
                    limit = distance;
                    nearest = Some(FuseHit {
                        wire,
                        flight,
                        point: head,
                        distance,
                    });
                }
            }
        };
        let current = self.player_handle_for_wire(shooter);
        let mut flights = self
            .world
            .query::<(Entity, &AdmittedFlight, &FlightOwnerComponent)>();
        for (entity, active, owner) in flights.iter(&self.world) {
            if Some(owner.owner) != current
                || active.flight.is_parked()
                || active
                    .flight
                    .combat_owner()
                    .is_some_and(|(source, _)| source != shooter)
            {
                continue;
            }
            let Some(wire) = active.flight.script_entity else {
                continue;
            };
            if self.deployable(wire).is_some_and(|d| {
                d.native_projectile_token == Some(active.token)
                    && d.accepts_owner_shot(shooter, tick)
            }) {
                let (tail, head) = active.flight.recent_lag_comp_segment();
                consider(wire, Some(entity), tail, head, 0.55);
            }
        }
        for (wire, dep) in self.iter_deployables() {
            if dep.native_projectile_token.is_none() && dep.accepts_owner_shot(shooter, tick) {
                let mut point = dep.position;
                point[1] += 0.25;
                consider(wire, None, point, point, 0.45);
            }
        }
        nearest
    }

    /// The listener checks the actual damage source. Only an admitted
    /// message stops flight. Its script still owns effects and retirement.
    pub(in crate::game_combat) fn trigger_owner_fuse(
        &mut self,
        hit: FuseHit,
        shooter: u32,
        tags: HitTags,
        tick: u32,
    ) -> bool {
        let wire = hit.wire;
        let parameters = Variables::from([
            (0x12, Value::Entity(shooter)),
            (
                0x3d,
                Value::Array(tags.as_slice().iter().copied().map(Value::Asset).collect()),
            ),
        ]);
        let Some(mut dep) = self.deployable_mut(wire) else {
            return false;
        };
        if !dep.accepts_owner_shot(shooter, tick) {
            return false;
        }
        let Some(vm) = dep.component.as_mut() else {
            return false;
        };
        match vm.queue_frame_message_from(tick.saturating_add(1), shooter, DAMAGED, parameters) {
            Ok(0) => return false,
            Err(err) => {
                self.record_diagnostic(format!("deployable damaged msg {wire:08X}: {err}"));
                return false;
            }
            Ok(_) => {}
        }
        if let Some(fuse) = &mut dep.fuse {
            fuse.shot = true;
        }
        if let Some(entity) = hit.flight {
            dep.projectile_controller_stopped = true;
            dep.projectile_velocity = [0.0; 3];
            if let Some(mut active) = self.world.get_mut::<AdmittedFlight>(entity) {
                active.flight.park_at(hit.point);
            }
            self.position_projectile_controller(entity, tick);
        }
        true
    }
}
