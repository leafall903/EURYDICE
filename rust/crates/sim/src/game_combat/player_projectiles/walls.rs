use super::{BotQueries, RoomSimulation, SPLASH_SURFACE_STANDOFF, Vec3, deployables};
use crate::{
    collision_index::IndexError,
    projectile_flight::{FlightEnd, FlightWalls, WallContact, WallProbe},
    script_init::HitTags,
    static_ray::SurfaceHit,
};

#[derive(Clone, Copy)]
pub(in crate::game_combat) enum Surface {
    Terrain(Option<usize>),
    Barrier(u32, bool),
    Absorber(u32),
}

type AbsorptionVolume = (u32, u8, Vec3, Vec3, f64, f64);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::game_combat) enum FlightOrigin {
    Player,
    Npc,
}

pub(in crate::game_combat) struct ProjectileWalls<'a, 'scene> {
    pub(in crate::game_combat) flight: FlightOrigin,
    pub(in crate::game_combat) queries: &'a BotQueries<'scene>,
    pub(in crate::game_combat) barriers: &'a [deployables::BarrierProbeEntry],
    pub(in crate::game_combat) absorption: &'a [AbsorptionVolume],
    pub(in crate::game_combat) owner: u32,
    pub(in crate::game_combat) team: u8,
    pub(in crate::game_combat) ffa: bool,
    pub(in crate::game_combat) category: Option<u16>,
    pub(in crate::game_combat) selected: Option<Surface>,
}

impl FlightWalls for ProjectileWalls<'_, '_> {
    type Source = Surface;

    fn probe(
        &mut self,
        origin: Vec3,
        direction: Vec3,
        reach: f64,
        probe: WallProbe,
    ) -> Result<Option<(WallContact, Surface)>, IndexError> {
        // NPC blast visibility retains its read-only terrain query. A visibility
        // probe never consumes a flight or commits a surface response.
        if self.flight == FlightOrigin::Npc && matches!(probe, WallProbe::Visibility) {
            return self
                .queries
                .projectile_wall_readonly_filtered(origin, direction, reach, self.category)
                .map(|hit| hit.map(|hit| (hit.into(), Surface::Terrain(None))));
        }
        // Restrict the sight segment before asking for the closest panel.
        // Discarding a near-origin hit afterwards also hides any wall behind it.
        let (start, offset) = match probe {
            WallProbe::Travel(_) => (origin, 0.0),
            WallProbe::Visibility if reach <= 2.0 * SPLASH_SURFACE_STANDOFF => return Ok(None),
            WallProbe::Visibility => (
                crate::static_ray::along(origin, direction, SPLASH_SURFACE_STANDOFF),
                SPLASH_SURFACE_STANDOFF,
            ),
        };
        let intervening = |distance: f64, limit: f64| {
            matches!(probe, WallProbe::Travel(_))
                || (distance > SPLASH_SURFACE_STANDOFF
                    && distance < limit - SPLASH_SURFACE_STANDOFF)
        };
        let terrain = self
            .queries
            .projectile_surface_filtered(start, direction, reach - offset, self.category)?
            .map(|(mut hit, placement)| {
                hit.distance += offset;
                (hit, placement)
            })
            .filter(|(hit, _)| intervening(hit.distance, reach));
        let limit = terrain.as_ref().map_or(reach, |(hit, _)| hit.distance);
        let barrier = RoomSimulation::probe_barrier_ray_entries(
            self.barriers,
            Some(self.team),
            self.ffa,
            start,
            direction,
            limit - offset,
        )
        .map(|(wire, pet, distance, normal)| (wire, pet, distance + offset, normal))
        .filter(|&(_, _, distance, _)| intervening(distance, limit));
        let nearest = barrier.map_or(limit, |(_, _, distance, _)| distance);
        if let Some((defender, distance)) = RoomSimulation::probe_absorption_matrix_volumes(
            self.absorption,
            self.owner,
            Some(self.team),
            self.ffa,
            origin,
            direction,
            nearest,
        ) {
            if barrier.is_some() || intervening(distance, nearest) {
                let hit = SurfaceHit {
                    distance,
                    normal: direction.map(|axis| -axis),
                };
                return Ok(Some((hit.into(), Surface::Absorber(defender))));
            }
        }
        if let Some((wire, is_pet, distance, normal)) = barrier {
            let hit = SurfaceHit { distance, normal };
            return Ok(Some((hit.into(), Surface::Barrier(wire, is_pet))));
        }
        Ok(terrain.map(|(hit, placement)| (hit.into(), Surface::Terrain(placement))))
    }

    fn resolve(&mut self, source: Option<Surface>) -> bool {
        self.selected = source;
        match source {
            Some(Surface::Absorber(_)) => true,
            Some(Surface::Barrier(..)) => self.flight == FlightOrigin::Npc,
            Some(Surface::Terrain(Some(placement))) if self.flight == FlightOrigin::Player => {
                self.queries.mark_breakable(placement);
                false
            }
            _ => false,
        }
    }
}

impl RoomSimulation {
    pub(in crate::game_combat) fn settle_npc_interception(
        &mut self,
        walls: &ProjectileWalls<'_, '_>,
        handle: bevy_ecs::entity::Entity,
        end: &FlightEnd,
        tick: u32,
        damage: f64,
        tags: &HitTags,
    ) -> bool {
        let impact = match walls.selected {
            Some(Surface::Absorber(defender)) => {
                self.record_absorption(defender, walls.owner, damage, tick, end.point, true);
                false
            }
            Some(Surface::Barrier(wire, is_pet)) => {
                self.settle_projectile_barrier_with_impact(
                    wire,
                    is_pet,
                    damage,
                    tags,
                    walls.owner,
                    tick,
                    crate::game_clock::TICK_PERIOD * tick,
                    None,
                    Some(end.point),
                    end.normal,
                    0,
                );
                true
            }
            _ => return false,
        };
        self.complete_observed_projectile(handle, tick, impact, Some(end.point));
        self.world.despawn(handle);
        true
    }
}
