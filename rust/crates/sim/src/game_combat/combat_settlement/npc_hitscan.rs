use super::*;
use crate::{game_combat::spatial_queries::RayDefense, script_enemy::EnemyDamage};

pub(in crate::game_combat) struct NpcRayContext<'a> {
    pub(in crate::game_combat) source: u32,
    pub(in crate::game_combat) team: u8,
    pub(in crate::game_combat) tick: u32,
    pub(in crate::game_combat) now: Duration,
    pub(in crate::game_combat) targets: &'a [WeaponTarget],
}

impl RoomSimulation {
    pub(in crate::game_combat) fn resolve_npc_hitscan(
        &mut self,
        queries: &BotQueries<'_>,
        context: &NpcRayContext<'_>,
        mut ray: HitscanShot,
        adjust: &impl Fn(f64) -> f64,
    ) -> Result<Option<EnemyDamage>, IndexError> {
        let source = context.source;
        let team = context.team;
        let ffa = queries.free_for_all();
        let defense = self.clip_hitscan_at_defense(&mut ray, source, team, ffa, Default::default());
        let targets = context
            .targets
            .iter()
            .filter_map(|target| target.hostile_to(source, team, ffa));
        let mut wall = None;
        let impact = ray.resolve_combat(targets, |origin, direction, reach| {
            wall = queries.hitscan_wall(origin, direction, reach)?;
            Ok(wall)
        })?;
        // resolve_combat only queries terrain for a candidate actor. A shield
        // or matrix must still be occluded when no actor is in the segment.
        if impact.is_none()
            && wall.is_none()
            && ray.reach > 0.0
            && (defense.is_some()
                || cfg!(any(test, feature = "inspector", feature = "test-support")))
        {
            wall = queries.hitscan_wall(ray.origin, ray.direction, ray.reach)?;
        }
        let defense = defense
            .filter(|_| impact.is_none() && wall.is_none_or(|distance| distance >= ray.reach));
        #[cfg(any(test, feature = "inspector", feature = "test-support"))]
        {
            let (hit, target, distance, critical) = if let Some(impact) = impact {
                (
                    "actor",
                    Some(impact.entity),
                    impact.distance,
                    impact.critical,
                )
            } else if let Some(defense) = defense {
                match defense {
                    RayDefense::Absorber(wire) => ("absorbed", Some(wire), ray.reach, false),
                    RayDefense::Barrier(wire, _, _) => ("barrier", Some(wire), ray.reach, false),
                }
            } else if let Some(distance) = wall {
                ("world", None, distance, false)
            } else {
                ("none", None, ray.reach, false)
            };
            self.record_debug_ray(crate::game_debug::DebugRay {
                tick: context.tick,
                source,
                kind: "hitscan",
                origin: ray.origin,
                end: crate::static_ray::along(ray.origin, ray.direction, distance),
                hit,
                target,
                critical,
                surface: None,
                script: None,
            });
        }
        if let Some(defense) = defense {
            let damage = adjust(ray.hit.damage_at(ray.reach, false));
            match defense {
                RayDefense::Absorber(wire) => self.record_absorption(
                    wire,
                    source,
                    damage,
                    context.tick,
                    crate::static_ray::along(ray.origin, ray.direction, ray.reach),
                    false,
                ),
                RayDefense::Barrier(wire, pet, normal) => {
                    let impact_point =
                        crate::static_ray::along(ray.origin, ray.direction, ray.reach);
                    let contact_set = self.resolve_contact_set(ray.hit.loadout, false, None);
                    self.damage_barrier_or_deployable_with_impact(
                        wire,
                        pet,
                        damage,
                        source,
                        context.tick,
                        context.now,
                        &ray.hit.tags,
                        crate::vitals::ArmorRule::Standard,
                        Some(ray.origin),
                        Some(impact_point),
                        Some(normal),
                        contact_set,
                    );
                }
            }
        }
        Ok(impact.map(|impact| EnemyDamage {
            source,
            target: impact.entity,
            impact: Some(impact),
            amount: adjust(impact.damage),
        }))
    }
}
