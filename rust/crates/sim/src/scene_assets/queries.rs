//! Read-only map collision and navigation queries shared with bot simulation.

mod rejoin;

use super::*;
use crate::{
    collision_index::IndexError,
    contact_gjk::sweep::MeshProbe,
    navigation::{NavAgent, PathOptions, PathQuery},
    static_ray::{SurfaceHit, Vec3, along},
};
pub(super) use rejoin::ReturnBudget;
pub use rejoin::ReturnFrame;

/// Walkable floor at one spot, between two heights.
pub(crate) fn floor_between(
    ground: &CollisionScene,
    x: f64,
    z: f64,
    top: f64,
    bottom: f64,
) -> Option<f64> {
    ground_height(ground.triangles(), MOVER_CATEGORY)(x, z, top, bottom)
}

/// Map queries used by bot simulation without borrowing its entity storage.
pub struct BotQueries<'a> {
    free_for_all: bool,
    movers: &'a MoverCatalog,
    ground: &'a CollisionScene,
    combat_rays: &'a CollisionScene,
    combat_sweeps: Option<&'a Arc<ContactWorld>>,
    contacts: Option<&'a Arc<ContactWorld>>,
    navigation: Option<&'a orpheus_physics::nav_pathfinding::NavigationWorld>,
    breakables: Option<&'a Arc<crate::collision_scene::BreakableState>>,
    hurt_volumes: Option<&'a HurtVolumeCatalog>,
}

impl<'a> BotQueries<'a> {
    pub fn new(
        free_for_all: bool,
        movers: &'a MoverCatalog,
        ground: &'a CollisionScene,
        contacts: Option<&'a Arc<ContactWorld>>,
    ) -> Self {
        Self {
            free_for_all,
            movers,
            ground,
            combat_rays: ground,
            combat_sweeps: contacts,
            contacts,
            navigation: None,
            breakables: None,
            hurt_volumes: None,
        }
    }

    pub fn with_navigation(
        mut self,
        navigation: Option<&'a orpheus_physics::nav_pathfinding::NavigationWorld>,
    ) -> Self {
        self.navigation = navigation;
        self
    }

    pub fn with_combat_geometry(
        mut self,
        rays: &'a CollisionScene,
        sweeps: Option<&'a Arc<ContactWorld>>,
    ) -> Self {
        self.combat_rays = rays;
        self.combat_sweeps = sweeps.or(self.combat_sweeps);
        self
    }

    pub fn with_breakables(
        mut self,
        breakables: &'a Arc<crate::collision_scene::BreakableState>,
    ) -> Self {
        self.breakables = Some(breakables);
        self
    }

    pub fn with_hurt_volumes(mut self, volumes: &'a HurtVolumeCatalog) -> Self {
        self.hurt_volumes = Some(volumes);
        self
    }

    pub(crate) fn ground_triangles(&self) -> &TriangleIndex {
        self.ground.triangles()
    }

    pub(crate) fn floor_below(&self, position: [f64; 3]) -> Option<f64> {
        let probe = ground_height(self.ground.triangles(), MOVER_CATEGORY);
        probe(
            position[0],
            position[2],
            position[1] + 0.5,
            position[1] - 200.0,
        )
    }

    pub fn free_for_all(&self) -> bool {
        self.free_for_all
    }

    pub fn attach_objective_mover(&self, bot: &mut Bot) -> bool {
        self.attach_bot_mover(bot, MOVER_CATEGORY)
    }

    pub fn ensure_bot_mover(&self, bot: &mut Bot) -> bool {
        let category = mover_category_for_team(self.free_for_all, bot.spawn.team);
        bot.has_collision() || self.attach_bot_mover(bot, category)
    }

    pub fn step_ai_walk(&self, bot: &mut Bot, tick: u32, destination: Vec3, speed: f64) {
        if self.ensure_bot_mover(bot) {
            let body = bot.spawn.body;
            let category = mover_category_for_team(self.free_for_all, bot.spawn.team);
            bot.follow_walk_request(tick, destination, speed, |start| {
                self.plan_walk(body, category, start, destination)
            });
        }
    }

    pub fn rejoin_patrol(&self, bot: &mut Bot, tick: u32, category: u16) -> bool {
        let body = bot.spawn.body;
        bot.rejoin_patrol(tick, |start, destination| {
            let Some(settings) = self.movers.for_body(body) else {
                return PathQuery::Unknown;
            };
            let result = self.plan_walk(body, category, start, destination);
            self.check_return_edges(&settings.nav_agent(category), start, destination, result)
        })
    }

    // A grid hit within goal_tolerance can consist of the start alone.
    // The bot still walks to the actual anchor in that case, so check that
    // implicit edge too. Feed each *landed* height into the next sweep.
    fn check_return_edges(
        &self,
        agent: &NavAgent,
        start: Vec3,
        destination: Vec3,
        mut result: PathQuery,
    ) -> PathQuery {
        use crate::navigation::{EdgeQuery, walk_edge};
        let PathQuery::Found(path) = &mut result else {
            return result;
        };
        if path.is_empty() {
            return PathQuery::NoPath;
        }
        if path.len() == 1 {
            path.push(destination);
        }
        let mut from = start;
        for to in path.iter_mut().skip(1) {
            match walk_edge(
                self.ground,
                self.contacts.map(Arc::as_ref),
                agent,
                from,
                to[0],
                to[2],
            ) {
                EdgeQuery::Walkable(landed) if (landed[1] - to[1]).abs() <= agent.step_up => {
                    from = landed;
                    *to = landed;
                }
                EdgeQuery::Unknown => return PathQuery::Unknown,
                EdgeQuery::Error(error) => return PathQuery::Error(error),
                _ => return PathQuery::NoPath,
            }
        }
        if (from[1] - destination[1]).abs() > agent.step_up {
            return PathQuery::NoPath;
        }
        result
    }

    pub(super) fn plan_walk(
        &self,
        body: u64,
        category: u16,
        start: Vec3,
        destination: Vec3,
    ) -> PathQuery {
        let Some(settings) = self.movers.for_body(body) else {
            return PathQuery::Unknown;
        };
        let agent = settings.nav_agent(category);
        self.tactical_walk(&agent, start, destination)
            .unwrap_or_else(|| {
                crate::navigation::find_path(
                    self.ground,
                    self.contacts.map(Arc::as_ref),
                    &agent,
                    start,
                    destination,
                    &Self::walk_options(),
                )
            })
    }

    fn walk_options() -> PathOptions {
        PathOptions {
            max_visited: 128,
            max_grid_radius: 20,
            ..PathOptions::default()
        }
    }

    fn tactical_walk(&self, agent: &NavAgent, start: Vec3, destination: Vec3) -> Option<PathQuery> {
        use crate::navigation::{EdgeQuery, walk_edge};
        let contacts = self.contacts.map(Arc::as_ref);
        if let Some(nav) = self.navigation {
            if let Some(route) = nav.tactical_route(start, destination) {
                let mut validated = Vec::with_capacity(route.waypoints.len() + 1);
                validated.push(start);
                let mut prev = start;
                let mut clear = true;
                let on_goal_floor =
                    |point: Vec3| (point[1] - destination[1]).abs() <= agent.step_up;
                // A volume's anchor can be behind the mover. Try the actual
                // destination with the same capsule and floor checks first.
                let mut shortcut = route.same_volume;
                let direct = shortcut.then_some(destination);
                let raw = direct.into_iter().chain(route.waypoints);
                for waypoint in raw {
                    match walk_edge(self.ground, contacts, agent, prev, waypoint[0], waypoint[2]) {
                        EdgeQuery::Walkable(landed) => {
                            if shortcut && !on_goal_floor(landed) {
                                shortcut = false;
                                continue;
                            }
                            if landed != prev {
                                validated.push(landed);
                                prev = landed;
                            }
                            if shortcut {
                                break;
                            }
                        }
                        EdgeQuery::Blocked | EdgeQuery::Unknown if shortcut => shortcut = false,
                        EdgeQuery::Blocked | EdgeQuery::Unknown => {
                            clear = false;
                            break;
                        }
                        EdgeQuery::Error(err) => return Some(PathQuery::Error(err)),
                    }
                }
                // walk_edge projects XZ onto reachable ground. An anchor detour
                // must end on the requested floor just like the direct edge.
                if clear && validated.len() >= 2 && on_goal_floor(prev) {
                    return Some(PathQuery::Found(validated));
                }
            }
        }
        None
    }

    fn attach_bot_mover(&self, bot: &mut Bot, category: u16) -> bool {
        let Some(contacts) = self.contacts else {
            return false;
        };
        let Some(settings) = self.movers.for_body(bot.spawn.body) else {
            return false;
        };
        bot.attach_collision(
            settings,
            Arc::clone(contacts),
            category,
            ground_height(self.ground.triangles(), category),
        );
        if let Some(breakables) = self.breakables {
            bot.set_breakables(Arc::clone(breakables));
        }
        true
    }

    pub fn step_gate_approach(
        &self,
        approach: &mut crate::pve_encounter::navigation::GateApproach,
        bot: &mut Bot,
        tick: u32,
        speed_scale: f64,
    ) -> bool {
        let Some(settings) = self.movers.for_body(bot.spawn.body) else {
            return false;
        };
        approach.step(bot, tick, self.ground, settings, speed_scale)
    }

    pub fn step_reaper_exit(
        &self,
        exit: &mut crate::pve_encounter::navigation::ReaperExit,
        bot: &mut Bot,
        tick: u32,
        can_walk: bool,
    ) -> io::Result<bool> {
        let settings = *self.movers.require_for_body(bot.spawn.body)?;
        exit.step(bot, self.ground.triangles(), tick, can_walk, |bot| {
            self.contacts
                .map(|contacts| {
                    Mover::new(
                        settings,
                        Arc::clone(contacts),
                        bot.position,
                        bot.movement(tick).yaw,
                        MOVER_CATEGORY,
                    )
                    .map_err(invalid)
                })
                .transpose()
        })
    }

    pub fn step_boss_pursuit(
        &self,
        pursuit: &mut crate::pve_encounter::navigation::BossPursuit,
        bot: &mut Bot,
        tick: u32,
        defenders: &[crate::script_enemy::EnemyTarget],
        arc: Option<crate::pve_encounter::navigation::GrenadeArc>,
    ) -> Option<crate::pve_encounter::navigation::BossTarget> {
        let settings = self.movers.for_body(bot.spawn.body)?;
        pursuit.step(
            bot,
            tick,
            self.ground,
            (settings, arc),
            defenders,
            |origin, direction, range| {
                self.hitscan_wall(origin, direction, range)
                    .is_ok_and(|wall| wall.is_none())
            },
        )
    }

    pub fn pursue_caster_target(
        &self,
        pursuit: &mut crate::pve_encounter::navigation::BossPursuit,
        bot: &mut Bot,
        tick: u32,
        target: &crate::script_enemy::EnemyTarget,
        reach: f64,
    ) {
        let Some(settings) = self.movers.for_body(bot.spawn.body) else {
            return;
        };
        let eye = settings.eye_height(false);
        pursuit.pursue(
            bot,
            tick,
            (self.ground, settings),
            target,
            reach,
            |[x, y, z], pose| self.visible_aim([x, y + eye, z], pose).is_some(),
        );
    }

    pub fn target(&self, bot: &Bot) -> crate::game_hitscan::TargetPose {
        let settings = self.movers.for_body(bot.spawn.body).unwrap_or_else(|| {
            panic!(
                "missing mover settings for bot body 0x{:016x}",
                bot.spawn.body
            )
        });
        crate::game_hitscan::TargetPose {
            feet: bot.position,
            height: settings.stand_height,
            radius: settings.stand_radius,
            eye: settings.eye_height(false),
        }
    }

    pub fn hurt_pose(
        &self,
        body: u64,
        pose: crate::game_hitscan::TargetPose,
    ) -> crate::game_hitscan::HurtPose {
        let Some(volumes) = self.hurt_volumes else {
            return pose.into();
        };
        let Some(settings) = self.movers.for_body(body) else {
            return pose.into();
        };
        // Rewound hitscan poses carry their sampled mover dimensions.
        let crouched = pose.height == settings.crouch_height
            && pose.radius == settings.crouch_radius
            && (settings.crouch_height, settings.crouch_radius)
                != (settings.stand_height, settings.stand_radius);
        volumes.pose(body, pose, crouched)
    }

    pub fn hitscan_wall(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        reach: f64,
    ) -> Result<Option<f64>, crate::collision_index::IndexError> {
        self.combat_wall(origin, direction, reach)
            .map(|hit| hit.map(|hit| hit.distance))
    }

    pub fn combat_wall(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        reach: f64,
    ) -> Result<Option<crate::collision_index::RayHit>, crate::collision_index::IndexError> {
        self.combat_rays.cast_ray_with_breakables(
            origin,
            direction,
            reach,
            self.weapon_terrain_category(),
            self.breakables.map(Arc::as_ref),
        )
    }

    pub fn combat_weapon_ray(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        reach: f64,
    ) -> Result<crate::collision_scene::WeaponRayHit, crate::collision_index::IndexError> {
        self.combat_rays.cast_weapon_ray(
            origin,
            direction,
            reach,
            self.weapon_terrain_category(),
            self.breakables.map(Arc::as_ref),
        )
    }

    pub fn mark_breakable(&self, placement: usize) {
        if let Some(breakables) = self.breakables {
            breakables.mark_broken(placement);
        }
    }

    pub fn break_in_sphere(&self, center: [f64; 3], radius: f64) {
        let Some(breakables) = self.breakables else {
            return;
        };
        for placement in
            self.combat_rays
                .breakables_in_sphere(center, radius, Some(breakables.as_ref()))
        {
            breakables.mark_broken(placement);
        }
    }

    fn weapon_terrain_category(&self) -> u16 {
        super::weapon_terrain_category(self.combat_rays)
    }

    #[cfg(any(test, feature = "inspector", feature = "test-support"))]
    pub fn combat_ray_geometry(&self) -> &'static str {
        if std::ptr::eq(self.combat_rays, self.ground) {
            "movement"
        } else {
            "expanded"
        }
    }

    #[cfg(any(test, feature = "inspector", feature = "test-support"))]
    pub fn combat_ray_source(
        &self,
        hit: crate::collision_index::RayHit,
    ) -> Option<crate::collision_scene::StaticRaySource> {
        self.combat_rays.ray_source(hit)
    }

    /// Resolve a terrain-only impact. Flights that also test actors and
    /// interceptors must probe first and commit only the winning surface.
    pub fn projectile_wall(
        &self,
        origin: Vec3,
        direction: Vec3,
        reach: f64,
        radius: f32,
    ) -> Result<Option<SurfaceHit>, IndexError> {
        let Some((hit, placement)) = self.projectile_surface(origin, direction, reach, radius)?
        else {
            return Ok(None);
        };
        if let Some(placement) = placement {
            self.mark_breakable(placement);
        }
        Ok(Some(hit))
    }

    /// Sweep terrain without breaking map breakables on the server (used for
    /// NPC projectiles whose impacts are not replicated as client break events).
    pub fn projectile_wall_readonly(
        &self,
        origin: Vec3,
        direction: Vec3,
        reach: f64,
        radius: f32,
    ) -> Result<Option<SurfaceHit>, IndexError> {
        Ok(self
            .projectile_surface(origin, direction, reach, radius)?
            .map(|(hit, _)| hit))
    }

    /// Return the placement from the same sweep or ray as the contact.
    /// A candidate alone never changes collision or fracture state.
    pub(crate) fn projectile_surface(
        &self,
        origin: Vec3,
        direction: Vec3,
        reach: f64,
        radius: f32,
    ) -> Result<Option<(SurfaceHit, Option<usize>)>, IndexError> {
        if reach <= 0.0 {
            return Ok(None);
        }
        if let Some(world) = self.combat_sweeps.filter(|_| radius > 0.0) {
            let start = origin.map(|axis| axis as f32);
            let end = along(origin, direction, reach).map(|axis| axis as f32);
            if !start.into_iter().chain(end).all(f32::is_finite) {
                return Err(IndexError::InvalidSweep);
            }
            return world
                .projectile_sweep_with_breakables(
                    MeshProbe {
                        points: &[[0.0; 3]],
                        radius,
                        start,
                        end,
                        category: self.weapon_terrain_category(),
                    },
                    self.breakables.map(Arc::as_ref),
                )
                .map(|hit| {
                    hit.map(|result| {
                        (
                            SurfaceHit {
                                distance: reach * f64::from(result.hit.fraction),
                                normal: result.hit.normal.map(f64::from),
                            },
                            world.shape_breakable_placement(result.shape),
                        )
                    })
                })
                .map_err(|_| IndexError::InvalidSweep);
        }
        self.combat_wall(origin, direction, reach).map(|hit| {
            hit.map(|hit| {
                (
                    SurfaceHit {
                        distance: hit.distance,
                        normal: hit.normal,
                    },
                    self.combat_rays.ray_hit_breakable_placement(hit),
                )
            })
        })
    }

    pub fn summoner_beam_contacts(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        reach: f64,
        targets: &[crate::script_enemy::EnemyTarget],
    ) -> [script_init::BeamContact; 2] {
        use crate::static_ray::capsule_entry_distance;
        let Ok(wall) = self.hitscan_wall(origin, direction, reach) else {
            return Default::default();
        };
        [0.0, 0.2].map(|radius| {
            let entity = targets
                .iter()
                .filter(|target| target.team == 0 && target.alive)
                .filter_map(|target| {
                    let [bottom, top] = target.pose.segment();
                    let contact = capsule_entry_distance(
                        origin,
                        direction,
                        reach,
                        bottom,
                        top,
                        target.pose.radius + radius,
                    )?;
                    wall.is_none_or(|wall| contact < wall)
                        .then_some((contact, target.entity))
                })
                .min_by(|(a, first), (b, second)| a.total_cmp(b).then_with(|| first.cmp(second)))
                .map(|(_, entity)| entity);
            script_init::BeamContact {
                entity,
                hit: entity.is_some() || wall.is_some(),
            }
        })
    }

    pub fn visible_aim(
        &self,
        origin: [f64; 3],
        target: crate::game_hitscan::TargetPose,
    ) -> Option<[f64; 3]> {
        use crate::static_ray::{capsule_entry_distance, norm};
        let [bottom, top] = target.segment();
        let [x, y, z] = target.feet;
        let aim = |point: [f64; 3]| {
            let delta = std::array::from_fn(|axis| point[axis] - origin[axis]);
            let distance = norm(delta);
            if distance <= 1e-9 {
                return None;
            }
            let direction = delta.map(|axis| axis / distance);
            let contact =
                capsule_entry_distance(origin, direction, distance, bottom, top, target.radius)?;
            self.hitscan_wall(origin, direction, contact)
                .is_ok_and(|wall| wall.is_none_or(|wall| wall >= contact))
                .then_some(direction)
        };
        let eye = [x, y + target.eye.min(target.height - 0.01), z];
        [eye, top, bottom].into_iter().find_map(aim).or_else(|| {
            let dx = x - origin[0];
            let dz = z - origin[2];
            let horizontal = dx.hypot(dz);
            if horizontal <= 1e-9 {
                return None;
            }
            let width = target.radius * 0.75 / horizontal;
            let middle = (bottom[1] + top[1]) * 0.5;
            aim([x + dz * width, middle, z - dx * width])
                .or_else(|| aim([x - dz * width, middle, z + dx * width]))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        collision_cache::{Mesh, Triangle},
        mover_settings::{MoverSettings, SOLDIER_BODY},
        navigation::{EdgeQuery, walk_edge},
    };
    use orpheus_collision::{
        contact_hull::box_hull,
        contact_math::ContactFrame,
        contact_world::{StaticGeometry, StaticShape},
    };
    use orpheus_physics::{nav_chunks::MapNavigation, nav_pathfinding::NavigationWorld};
    use serde_json::json;

    #[derive(Deserialize)]
    struct Room {
        mask: u16,
        half_span: f32,
        floors: [f32; 2],
        start: Vec3,
        above: Vec3,
        goal: Vec3,
        outside: Vec3,
        navigation: MapNavigation,
        center: [f32; 3],
        door: [f32; 3],
        sealed: [f32; 3],
    }

    fn fixture() -> (Room, serde_json::Value) {
        let case: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/navigation-door-v1.json"
        ))
        .unwrap();
        let room: Room = serde_json::from_value(case["input"].clone()).unwrap();
        assert_eq!(room.mask, MOVER_CATEGORY);
        (room, case["expected"].clone())
    }

    impl Room {
        fn ground(&self) -> CollisionScene {
            let r = self.half_span;
            let floors = self.floors.map(|y| Mesh {
                vertices: vec![[-r, y, -r], [-r, y, r], [r, y, r], [r, y, -r]],
                triangles: [[0, 1, 2], [2, 3, 0]]
                    .map(|corners| Triangle {
                        corners,
                        wings: [-1; 3],
                        mask: self.mask,
                        surface: 0,
                    })
                    .to_vec(),
            });
            let cache = CollisionCache {
                header: serde_json::from_value(json!({
                    "meshes": [[4, 2], [4, 2]], "hulls": 0, "models": 0,
                    "placements": 0, "identifiers": []
                }))
                .unwrap(),
                meshes: floors.into(),
                hulls: vec![],
                models: vec![],
                placements: vec![],
            };
            CollisionScene::movement_probe(&cache, &BTreeSet::new()).unwrap()
        }

        fn contacts(&self, half_extents: [f32; 3]) -> Arc<ContactWorld> {
            let door = StaticShape::new(
                StaticGeometry::Hull(Arc::new(box_hull(half_extents, self.mask))),
                Some(ContactFrame {
                    translation: self.center,
                    ..ContactFrame::IDENTITY
                }),
            )
            .unwrap();
            Arc::new(ContactWorld::new(vec![door]).unwrap())
        }
    }

    #[test]
    fn door_retries_recheck_every_smoothed_edge_and_discard_failed_routes() {
        let (room, expected) = fixture();
        let ground = room.ground();
        let nav = NavigationWorld::from_map_navigation(room.navigation.clone(), None);
        let settings = MoverSettings::default();
        let movers = MoverCatalog::with_entries([(SOLDIER_BODY, settings)]);
        let agent = settings.nav_agent(room.mask);
        let open = Arc::new(ContactWorld::new(vec![]).unwrap());
        let closed = room.contacts(room.door);
        let sealed = room.contacts(room.sealed);
        let mut outcomes = Vec::new();
        let frames = [&open, &closed, &sealed, &closed, &open];
        for (frame, contacts) in frames.into_iter().enumerate() {
            let queries = BotQueries::new(false, &movers, &ground, Some(contacts))
                .with_navigation(Some(&nav));
            if (1..=3).contains(&frame) {
                assert_eq!(
                    queries.tactical_walk(&agent, room.start, room.goal),
                    None,
                    "frame {frame}, shortcut and anchor must both be blocked"
                );
            }
            let plan = |goal| queries.plan_walk(SOLDIER_BODY, room.mask, room.start, goal);
            let outcome = match plan(room.goal) {
                PathQuery::Found(path) => {
                    assert_eq!(path.first(), Some(&room.start), "frame {frame}");
                    assert_eq!(path.last(), Some(&room.goal), "frame {frame}");
                    for pair in path.windows(2) {
                        assert_eq!(
                            walk_edge(
                                &ground,
                                Some(contacts),
                                &agent,
                                pair[0],
                                pair[1][0],
                                pair[1][2]
                            ),
                            EdgeQuery::Walkable(pair[1]),
                            "frame {frame}, invalid smoothed edge {pair:?}"
                        );
                    }
                    if path.len() == 2 { "direct" } else { "detour" }
                }
                PathQuery::NoPath => "no_path",
                other => panic!("frame {frame}, unexpected {other:?}"),
            };
            outcomes.push(outcome);
            if frame == 2 {
                assert_eq!(plan(room.outside), PathQuery::Unknown);
                assert_eq!(expected["outside"], "unknown");
            }
        }
        let verify = |sequence: &serde_json::Value| {
            assert_eq!(sequence.as_array().unwrap().len(), outcomes.len());
            outcomes
                .iter()
                .enumerate()
                .position(|(frame, outcome)| sequence[frame] != *outcome)
        };
        let mut stale = expected["sequence"].clone();
        stale[4] = stale[2].clone();
        assert_eq!(verify(&stale), Some(4));
        assert_eq!(verify(&expected["sequence"]), None, "{outcomes:?}");
    }

    #[test]
    fn a_shared_tactical_anchor_cannot_turn_a_lower_floor_loop_into_arrival_upstairs() {
        let (room, expected) = fixture();
        let ground = room.ground();
        let nav = NavigationWorld::from_map_navigation(room.navigation.clone(), None);
        let settings = MoverSettings::default();
        let movers = MoverCatalog::with_entries([(SOLDIER_BODY, settings)]);
        let open = Arc::new(ContactWorld::new(vec![]).unwrap());
        let queries = BotQueries::new(false, &movers, &ground, Some(&open));
        let plan =
            |q: &BotQueries<'_>| q.plan_walk(SOLDIER_BODY, room.mask, room.start, room.above);

        // Both endpoints are supported at identical XZ. The lower floor
        // has at most 9 x 9 grid points, below the 128-expansion limit.
        assert_eq!(room.start[0], room.above[0]);
        assert_eq!(room.start[2], room.above[2]);
        assert_eq!(queries.floor_below(room.start), Some(room.start[1]));
        assert_eq!(queries.floor_below(room.above), Some(room.above[1]));
        assert!(room.above[1] - room.start[1] > settings.step_up);
        assert_eq!(expected["cross_floor"], "no_path");
        assert_eq!(plan(&queries), PathQuery::NoPath);

        // A failed same-volume shortcut tries the lower-floor anchor next.
        // Reaching the destination's XZ via that anchor still lands downstairs.
        let route = nav.tactical_route(room.start, room.above).unwrap();
        assert!(route.same_volume);
        let anchor = nav.volume_anchor(0).unwrap();
        assert_ne!(anchor, room.start);
        assert_eq!(route.waypoints, [anchor, room.above]);
        let agent = settings.nav_agent(room.mask);
        let walk = |from, target: Vec3| {
            let edge = walk_edge(&ground, Some(&open), &agent, from, target[0], target[2]);
            let EdgeQuery::Walkable(landed) = edge else {
                panic!("edge {from:?} to {target:?}: {edge:?}");
            };
            landed
        };
        assert_eq!(walk(room.start, room.above), room.start);
        let via = walk(room.start, anchor);
        assert_eq!(via, anchor);
        let landed = walk(via, room.above);
        assert_eq!(landed, room.start);
        assert!((landed[1] - room.above[1]).abs() > agent.step_up);
        let queries = queries.with_navigation(Some(&nav));
        assert_eq!(queries.tactical_walk(&agent, room.start, room.above), None);
        assert_eq!(plan(&queries), PathQuery::NoPath);

        // A projected intermediate anchor remains a valid detour around the
        // closed door when both edges and the final landing are downstairs.
        let closed = room.contacts(room.door);
        let mut bypass = room.navigation.clone();
        bypass.volumes[0].floor = [3.0, room.above[1], 0.0];
        let bypass = NavigationWorld::from_map_navigation(bypass, None);
        let queries =
            BotQueries::new(false, &movers, &ground, Some(&closed)).with_navigation(Some(&bypass));
        let detour = PathQuery::Found(vec![room.start, [3.0, room.start[1], 0.0], room.goal]);
        assert_eq!(
            queries.tactical_walk(&agent, room.start, room.goal),
            Some(detour.clone())
        );
        assert_eq!(
            queries.plan_walk(SOLDIER_BODY, room.mask, room.start, room.goal),
            detour
        );
    }

    #[test]
    fn return_hits_recheck_implicit_and_late_edges_against_the_current_layer() {
        let (room, _) = fixture();
        let ground = room.ground();
        let settings = MoverSettings::default();
        let movers = MoverCatalog::with_entries([(SOLDIER_BODY, settings)]);
        let agent = settings.nav_agent(room.mask);
        let empty = Arc::new(ContactWorld::new(vec![]).unwrap());
        let sealed = room.contacts(room.sealed);
        let check = |contacts: &Arc<ContactWorld>, goal, path| {
            BotQueries::new(false, &movers, &ground, Some(contacts)).check_return_edges(
                &agent,
                room.start,
                goal,
                PathQuery::Found(path),
            )
        };
        let near = [room.start[0], room.start[1], room.start[2] + 0.25];
        assert_eq!(
            check(&empty, near, vec![room.start]),
            PathQuery::Found(vec![room.start, near])
        );
        assert_eq!(
            check(&empty, room.above, vec![room.start]),
            PathQuery::NoPath
        );
        let path = vec![room.start, near, room.goal];
        assert_eq!(
            check(&empty, room.goal, path.clone()),
            PathQuery::Found(path.clone())
        );
        assert_eq!(
            check(&sealed, near, path[..2].to_vec()),
            PathQuery::Found(path[..2].to_vec())
        );
        assert_eq!(check(&sealed, room.goal, path), PathQuery::NoPath);
    }
}
