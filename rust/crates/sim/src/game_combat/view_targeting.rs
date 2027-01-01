//! Visible body selection from one frozen room frame.

use serde_json::Value as Json;

use super::{RoomSpatialFrame, script_requests::ActorHealthSnapshot};
use crate::{
    contact_triangle::closest_segments,
    game_hitscan::{TargetPose, direction_for_angles},
    script_init::{ViewSightProfile, ViewTargetQuery},
    static_ray::{Vec3, along, capsule_entry_hit, norm, segment_distance},
};

struct Camera {
    eye: Vec3,
    origin: Vec3,
    forward: Vec3,
    right: Vec3,
    up: Vec3,
}

impl Camera {
    fn new(feet: Vec3, eye: Vec3, [yaw, pitch]: [i32; 2], offset: Vec3) -> Self {
        let forward = direction_for_angles(yaw, pitch);
        let right = direction_for_angles(yaw.wrapping_add(16_384), 0);
        let up = direction_for_angles(yaw, pitch.wrapping_sub(16_384));
        let origin = along(
            along(
                along(eye, right, offset[0]),
                up,
                offset[1] - (eye[1] - feet[1]),
            ),
            forward,
            offset[2],
        );
        Self {
            eye,
            origin,
            forward,
            right,
            up,
        }
    }

    fn screen_distance(&self, pose: TargetPose) -> f64 {
        let lower = delta(along(pose.feet, self.right, -pose.radius), self.eye);
        let upper = delta(
            along(
                along(pose.feet, self.right, pose.radius),
                [0.0, 1.0, 0.0],
                pose.height,
            ),
            self.eye,
        );
        let lower_depth = dot(lower, self.forward);
        let upper_depth = dot(upper, self.forward);
        if lower_depth <= 0.0 || upper_depth <= 0.0 {
            return 1.0;
        }
        let error = |axis| {
            let left = dot(lower, axis) / lower_depth;
            let right = dot(upper, axis) / upper_depth;
            left.min(right).max(-left.max(right)).max(0.0)
        };
        (error(self.right).hypot(error(self.up)) / 2.0_f64.sqrt()).min(1.0)
    }

    fn contains(&self, pose: TargetPose, range: f64, cosine: f64) -> bool {
        let [foot, head] = pose.segment();
        if segment_distance(self.origin, foot, head) > range + pose.radius {
            return false;
        }
        let rear = along(self.origin, self.forward, -range);
        let front = along(self.origin, self.forward, range);
        let contact_point = |point: Vec3| point.map(|coordinate| coordinate as f32);
        let (point, axis) = closest_segments(
            contact_point(foot),
            contact_point(head),
            contact_point(rear),
            contact_point(front),
        );
        let point = point.map(f64::from);
        let axis = axis.map(f64::from);
        let gap = norm(delta(axis, point));
        let surface = if gap > pose.radius {
            along(point, delta(axis, point), pose.radius / gap)
        } else {
            // aim axis already intersects capsule so cone error is zero
            axis
        };
        let direction = delta(surface, self.origin);
        dot(direction, self.forward) >= norm(direction) * cosine
    }
}

fn dot(a: Vec3, b: Vec3) -> f64 {
    a.into_iter().zip(b).map(|(left, right)| left * right).sum()
}

fn delta(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|axis| a[axis] - b[axis])
}

enum Metric {
    Screen,
    Distance,
    MissingHealth,
}

struct Score {
    metric: Metric,
    minimum: f64,
    span: f64,
    weight: f64,
}

impl Score {
    fn parse(row: &Json) -> Option<Self> {
        if row["$"] != crate::schema::classes::VIEW_TARGET_FILTER
            || !row.as_object()?.keys().all(|field| {
                matches!(
                    field.as_str(),
                    "$" | crate::schema::fields::VIEW_TARGET_PRIORITY | "m_weight"
                )
            })
        {
            return None;
        }
        let config = &row[crate::schema::fields::VIEW_TARGET_PRIORITY];
        let (metric, minimum_field, maximum_field) = match config["$"].as_str()? {
            crate::schema::classes::VIEW_TARGET_WEIGHT => (
                Metric::Screen,
                crate::schema::fields::VIEW_TARGET_RELATION,
                crate::schema::fields::VIEW_TARGET_RADIUS,
            ),
            crate::schema::classes::VIEW_TARGET_RULE => (
                Metric::Distance,
                crate::schema::fields::VIEW_TARGET_RELATION,
                crate::schema::fields::VIEW_TARGET_RADIUS,
            ),
            crate::schema::classes::VIEW_TARGET_QUERY => (
                Metric::MissingHealth,
                crate::schema::fields::VIEW_TARGET_WIDTH,
                crate::schema::fields::VIEW_TARGET_LOS,
            ),
            _ => return None,
        };
        if !config
            .as_object()?
            .keys()
            .all(|field| field == "$" || field == minimum_field || field == maximum_field)
        {
            return None;
        }
        let number = |config: &Json| {
            if !config.as_object()?.keys().all(|field| {
                matches!(
                    field.as_str(),
                    "$" | "m_value" | crate::schema::fields::CONFIG_VAR_MODIFIER
                )
            }) || !(config[crate::schema::fields::CONFIG_VAR_MODIFIER].is_null()
                || config[crate::schema::fields::CONFIG_VAR_MODIFIER] == 0)
            {
                return None;
            }
            match config["$"].as_str()? {
                "STUConfigVarInt" => config["m_value"].as_i64().map(|value| value as f64),
                "STUConfigVarFloat" => config["m_value"].as_f64().filter(|value| value.is_finite()),
                _ => None,
            }
        };
        let minimum = number(&config[minimum_field])?;
        let span = number(&config[maximum_field])? - minimum;
        let weight = number(&row["m_weight"])?;
        (span.is_finite() && span > 0.0 && weight.is_finite()).then_some(Self {
            metric,
            minimum,
            span,
            weight,
        })
    }

    fn evaluate(
        &self,
        camera: &Camera,
        pose: TargetPose,
        health: Option<ActorHealthSnapshot>,
    ) -> f64 {
        let value = match self.metric {
            Metric::Screen => camera.screen_distance(pose),
            Metric::Distance => norm(delta(pose.feet, camera.origin)),
            Metric::MissingHealth => {
                // native C9885F: max - current; missing component receives 100-point penalty
                let Some(health) = health else {
                    return 100.0;
                };
                health.max_total - health.total
            }
        };
        ((value - self.minimum) / self.span).clamp(0.0, 1.0) * self.weight
    }
}

impl RoomSpatialFrame {
    pub(crate) fn view_targets(&self, query: &ViewTargetQuery<'_>) -> Option<Vec<u32>> {
        if let Some(empty) = self.empty_view_targets(query) {
            return Some(empty);
        }
        let camera = if let Some(heading) = query.eye_heading {
            let yaw = (heading * (65_536.0 / 360.0)).round() as i32;
            let pitch = if let Some(pitch) = query.eye_pitch {
                (pitch * (65_536.0 / 360.0)).round() as i32
            } else if query.profile != 0 {
                self.actor_pose(query.source)?.1[1]
            } else {
                0
            };
            Camera::new(query.offset, query.offset, [yaw, pitch], [0.0; 3])
        } else {
            query.sight?;
            let (feet, angles) = self.actor_pose(query.source)?;
            let eye = self.actor_eye_position(query.source)?;
            Camera::new(feet, eye, angles, query.offset)
        };
        if !camera.origin.into_iter().all(f64::is_finite) {
            return None;
        }
        let scoring: Vec<_> = if query.ranking.is_null() {
            Vec::new()
        } else {
            let rows = query.ranking[crate::schema::fields::VIEW_TARGET_ANGLE].as_array()?;
            if rows.len() > 8 {
                return None;
            }
            rows.iter().map(Score::parse).collect::<Option<_>>()?
        };
        let [any, all, exclude] = query.masks;
        let cosine = (query.aperture.to_radians() * 0.5).cos();
        let mut ranked = Vec::new();
        for candidate in &self.candidates {
            let entity = candidate.entity;
            if entity == query.source {
                continue;
            }
            let Some((_, target)) = self.actor_sample(entity) else {
                continue;
            };
            let Some(flags) = self.actor_filter_flags(entity) else {
                continue;
            };
            if (any != 0 && flags & any == 0) || flags & all != all || flags & exclude != 0 {
                continue;
            }
            let pose = self.view_capsule(entity)?;
            if !camera.contains(pose, query.range, cosine) {
                continue;
            }
            if let Some(profile) = query.sight {
                if !self.view_visible(camera.origin, query.source, entity, pose, profile)? {
                    continue;
                }
            }
            let score: f64 = scoring
                .iter()
                .map(|term| term.evaluate(&camera, pose, target.health_snapshot))
                .sum();
            if !score.is_finite() {
                return None;
            }
            ranked.push((entity, score));
        }
        ranked.sort_by(|(a, distance_a), (b, distance_b)| {
            distance_a.total_cmp(distance_b).then(a.cmp(b))
        });
        Some(
            ranked
                .into_iter()
                .take(query.limit)
                .map(|(entity, _)| entity)
                .collect(),
        )
    }

    fn view_capsule(&self, entity: u32) -> Option<TargetPose> {
        let pose = *self.actor_capsules.as_ref()?.get(&entity)?;
        (pose.feet.into_iter().all(f64::is_finite)
            && pose.height.is_finite()
            && pose.height >= 0.0
            && pose.radius.is_finite()
            && pose.radius > 0.0)
            .then_some(pose)
    }

    fn view_visible(
        &self,
        origin: Vec3,
        source: u32,
        candidate: u32,
        pose: TargetPose,
        profile: &ViewSightProfile,
    ) -> Option<bool> {
        for &height in &profile.samples {
            let point = along(pose.feet, [0.0, 1.0, 0.0], pose.height * height);
            if !self.ground.segment_clear_with_breakables(
                origin,
                point,
                profile.static_mask,
                self.sight_breakables.as_deref(),
            )? {
                continue;
            }
            let ray = delta(point, origin);
            let distance = norm(ray);
            if distance == 0.0 || profile.block_actor_flags == 0 {
                return Some(true);
            }
            let mut blocked = false;
            let direction = ray.map(|axis| axis / distance);
            for actor in &self.candidates {
                if actor.entity == source || actor.entity == candidate {
                    continue;
                }
                let Some(flags) = self
                    .actor_sample(actor.entity)
                    .and_then(|(_, target)| target.filter_flags)
                else {
                    continue;
                };
                if flags & profile.block_actor_flags == 0 {
                    continue;
                }
                let occluder = self.view_capsule(actor.entity)?;
                let [bottom, top] = occluder.segment();
                if capsule_entry_hit(origin, direction, distance, bottom, top, occluder.radius)
                    .is_some()
                {
                    blocked = true;
                    break;
                }
            }
            if !blocked {
                return Some(true);
            }
        }
        Some(false)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod fracture_tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        collision_cache::{CollisionCache, Mesh, Placement, Shape, Triangle},
        collision_scene::{BreakableState, CollisionScene, StaticRaySource},
        game_combat::{RoomSimulation, tests::fixture_bots_at},
        match_scene::team_bit,
        mover_settings::{MoverCatalog, MoverSettings},
        scene_assets::MOVER_CATEGORY,
        script_graph::RoomSpatialNeeds,
    };

    #[derive(serde::Deserialize)]
    struct Layout {
        tick: u32,
        observers: [Vec3; 2],
        eye_height: f64,
        targets: [Vec3; 2],
        panel_z: f32,
        wall_z: f32,
        samples: Vec<f64>,
        static_mask: u16,
        other_mask: u16,
    }

    fn panel_and_wall(layout: &Layout) -> CollisionScene {
        let surface = |z| Mesh {
            vertices: vec![[-3., -1., z], [3., -1., z], [0., 4., z]],
            triangles: vec![Triangle {
                corners: [0, 1, 2],
                wings: [-1; 3],
                mask: MOVER_CATEGORY,
                surface: 0,
            }],
        };
        let cache = CollisionCache {
            header: serde_json::from_value(serde_json::json!({
                "meshes": [[3, 1]], "hulls": 0, "models": 1,
                "placements": 1, "identifiers": [],
                "breakable_model_shapes": {"0": [0]}
            }))
            .expect("collision header"),
            meshes: vec![surface(layout.wall_z)],
            hulls: vec![],
            models: vec![vec![Shape::Mesh {
                mesh: surface(0.),
                mask: MOVER_CATEGORY,
            }]],
            placements: vec![Placement {
                model: 0,
                group: 0,
                translation: [0., 0., layout.panel_z],
                rotation: [0., 0., 0., 1.],
                scale: [1.; 3],
            }],
        };
        CollisionScene::movement_probe(&cache, &Default::default()).expect("panel and solid mesh")
    }

    #[test]
    fn both_observers_see_past_the_panel_only_after_recapture_but_never_past_the_wall() {
        let fixture: Json = serde_json::from_str(include_str!(
            "../../../../../fixtures/behavior/view-fracture-frame-v1.json"
        ))
        .expect("fracture contract");
        assert_eq!(fixture["schema_version"], 1);
        let layout: Layout = serde_json::from_value(fixture["input"].clone()).expect("layout");
        let bots = fixture_bots_at(
            layout
                .observers
                .map(|p| (0, p))
                .into_iter()
                .chain(layout.targets.map(|p| (1, p))),
        );
        let observers = [bots[0].entity, bots[1].entity];
        let targets = [bots[2].entity, bots[3].entity];
        let mut room = RoomSimulation::new(bots).expect("room");
        let ground = Arc::new(panel_and_wall(&layout));
        room.enable_spatial_queries(false, Arc::clone(&ground), RoomSpatialNeeds::Queries);
        room.enable_spatial_actor_rays(Arc::new(MoverCatalog::with_entries([(
            2,
            MoverSettings::default(),
        )])));
        let live = Arc::new(BreakableState::with_zones(&[(0, (0, 1))].into()));
        room.set_breakables(Arc::clone(&live));

        let expected = |flags: &Json| {
            let visible: [bool; 2] = serde_json::from_value(flags.clone()).expect("visibility");
            targets
                .into_iter()
                .zip(visible)
                .filter_map(|(id, seen)| seen.then_some(id))
                .collect::<Vec<_>>()
        };
        let observe = |frame: &RoomSpatialFrame, static_mask| {
            let sight = ViewSightProfile {
                static_mask,
                block_actor_flags: 0,
                samples: layout.samples.clone(),
            };
            observers.map(|source| {
                let feet = frame.actor_pose(source).expect("viewer in snapshot").0;
                let query = ViewTargetQuery {
                    source,
                    offset: along(feet, [0., 1., 0.], layout.eye_height),
                    eye_heading: Some(0.),
                    eye_pitch: Some(0.),
                    range: 20.,
                    aperture: 34.,
                    limit: 2,
                    profile: 1,
                    masks: [1, team_bit(1).expect("target team"), 0],
                    ranking: &Json::Null,
                    sight: Some(&sight),
                };
                frame.view_targets(&query).expect("valid view query")
            })
        };
        let capture = || {
            room.capture_spatial_frame(layout.tick)
                .expect("capture")
                .expect("spatial frame")
        };
        let intact = capture();
        let mask = layout.static_mask;
        for seen in observe(&intact, mask) {
            assert_eq!(seen, expected(&fixture["expected"]["intact"]));
        }
        // Both targets pass the same camera and actor filters without this terrain layer.
        for seen in observe(&intact, layout.other_mask) {
            assert_eq!(seen, expected(&fixture["expected"]["other_mask"]));
        }
        intact.break_in_sphere([0., 1., f64::from(layout.panel_z)], 0.25);
        assert!(live.is_broken(0));
        let refreshed = capture();
        assert_eq!(intact.captured_tick, refreshed.captured_tick);
        for seen in observe(&intact, mask) {
            assert_eq!(seen, expected(&fixture["expected"]["frozen_after_break"]));
        }
        for seen in observe(&refreshed, mask) {
            let mut wrong = fixture["expected"]["recaptured_after_break"].clone();
            wrong[1] = Json::Bool(true);
            assert_ne!(
                seen,
                expected(&wrong),
                "a broken panel cannot erase the wall"
            );
            assert_eq!(
                seen,
                expected(&fixture["expected"]["recaptured_after_break"])
            );
        }

        // Independently identify the remaining obstruction and the old unmasked path.
        let origin = [0., layout.eye_height, 0.];
        let near = [0., layout.eye_height, layout.targets[0][2]];
        assert_eq!(ground.segment_clear(origin, near, mask), Some(false));
        assert_eq!(
            ground.segment_clear_with_breakables(origin, near, mask, Some(&live)),
            Some(true)
        );
        let wall = ground
            .cast_ray_with_breakables(
                origin,
                [0., 0., 1.],
                layout.targets[1][2],
                mask,
                refreshed.sight_breakables.as_deref(),
            )
            .expect("axis ray")
            .expect("solid wall");
        assert_eq!(
            ground.ray_source(wall),
            Some(StaticRaySource::Mesh { index: 0 })
        );
    }
}
