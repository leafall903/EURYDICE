//! 5-point cross placement search with preview cast verdict preservation.
//!
//! Provenance: adapted from `OpenWatch internal/game/placement/compute.go`
//! under `LicenseRef-OpenWatch-Snapshot-1.0`.

use super::{
    Cast, Filter, Hit, PlacementAnswer, PlacementQuery, PlacementScene, Sight, SightState, Vec3f,
    math::{
        SIDE_STRETCH, SNAP_REACH, SURFACE_LIFT, TINY_SPACING, add, cos_degrees, cross, cross_of,
        dot, is_zero, madd, normalise, pattern_basis, scale, spread, sub, surface_basis,
    },
};

/// Evaluates up to 5 cross-patterned samples for `query` against `scene`.
///
/// The returned `position`, `normal`, `tangent`, and `entity` reflect the last
/// sample whose centre ray passed (even if footing/clearance/LOS failed),
/// matching client state semantics. When `query.has_preview` is set, the
/// preview cast updates those geometry fields (if its centre ray passes),
/// replaces `first`, and may set `hit = true`, while preserving `valid`.
pub fn compute(
    scene: &dyn PlacementScene,
    query: &PlacementQuery,
    sight: Sight,
) -> PlacementAnswer {
    let mut ignore_self = Vec::with_capacity(query.ignore.len() + 1);
    ignore_self.extend_from_slice(&query.ignore);
    ignore_self.push(query.self_entity);

    let mut search = Search {
        scene,
        query,
        sight,
        ignore_self,
        out: PlacementAnswer::default(),
    };
    search.run();
    if query.has_preview {
        search.preview();
    }
    search.out
}

struct Search<'a> {
    scene: &'a dyn PlacementScene,
    query: &'a PlacementQuery,
    sight: Sight,
    ignore_self: Vec<u32>,
    out: PlacementAnswer,
}

impl<'a> Search<'a> {
    fn run(&mut self) {
        let Some((first, second)) = pattern_basis(self.query.dir, self.query.reference) else {
            return;
        };
        let pattern = cross_of(self.query.sample_spacing);
        let samples = if self.query.sample_spacing.abs() <= TINY_SPACING {
            &pattern[..1]
        } else {
            &pattern[..]
        };

        let mut valid = false;
        for (i, &at) in samples.iter().enumerate() {
            let offset = spread(at, first, second);
            if i > 0 && is_zero(offset) {
                continue;
            }
            let start = add(offset, self.query.origin);
            let end = madd(self.query.length, self.query.dir, start);
            let (passed, met) = self.centre(start, end, i == 0);
            if i == 0 && met {
                self.out.hit = true;
            }
            valid = passed
                && self.footing()
                && self.body()
                && self.seen(Filter::asset(self.query.sight_filter))
                && self.seen(self.second_filter());
            if valid {
                self.out.hit = true;
                break;
            }
        }
        self.out.valid = valid;
    }

    fn preview(&mut self) {
        let mut p = Search {
            scene: self.scene,
            query: self.query,
            sight: self.sight,
            ignore_self: self.ignore_self.clone(),
            out: PlacementAnswer::default(),
        };
        let end = madd(
            self.query.preview_length,
            self.query.preview_dir,
            self.query.preview_origin,
        );
        let (ok, flag) = p.centre(self.query.preview_origin, end, true);
        if ok {
            self.out.position = p.out.position;
            self.out.normal = p.out.normal;
            self.out.tangent = p.out.tangent;
            self.out.entity = p.out.entity;
        }
        self.out.first = p.out.first;
        if flag {
            self.out.hit = true;
        }
    }

    fn ray(&self, start: Vec3f, end: Vec3f, filter: Filter, ignore: &[u32]) -> Option<Hit> {
        self.scene.ray(&Cast {
            start,
            end,
            radius: 0.0,
            segment: [0.0; 3],
            filter,
            ignore,
            pass_props: false,
            pass_unscened: false,
        })
    }

    fn centre(&mut self, start: Vec3f, end: Vec3f, is_first: bool) -> (bool, bool) {
        let filter = Filter::asset(self.query.cast_filter);
        let Some(hit) = self.ray(start, end, filter, &self.ignore_self) else {
            if is_first {
                self.out.first = end;
            }
            return (false, false);
        };
        if is_first {
            self.out.first = hit.point;
        }
        let n = hit.normal;
        // Negated >= ensures NaN fails the slope gate.
        if !is_zero(self.query.up)
            && !(dot(n, normalise(self.query.up)).abs() >= cos_degrees(self.query.slope_degrees))
        {
            return (false, true);
        }
        let Some((u, v)) =
            surface_basis(self.query.facing, n).or_else(|| surface_basis(self.query.reference, n))
        else {
            return (false, true);
        };
        let beyond = madd(SIDE_STRETCH, sub(hit.point, start), start);
        let pattern = cross_of(self.query.side_spacing);
        let side_cos = cos_degrees(self.query.side_degrees);
        for &at in &pattern[1..] {
            let Some(side) = self.ray(
                start,
                add(beyond, spread(at, u, v)),
                filter,
                &self.ignore_self,
            ) else {
                return (false, true);
            };
            if dot(side.normal, n).abs() >= side_cos {
                continue;
            }
            let height = -dot(n, hit.point) + dot(n, side.point);
            if height > self.query.step_height {
                return (false, true);
            }
        }
        self.out.position = hit.point;
        self.out.normal = normalise(n);
        self.out.tangent = normalise(v);
        self.out.entity = hit.entity;
        (true, true)
    }

    fn footing(&mut self) -> bool {
        if is_zero(self.out.normal) || is_zero(self.out.tangent) {
            return false;
        }
        let n = normalise(self.out.normal);
        let t = normalise(self.out.tangent);
        let c = cross(n, t);
        if is_zero(c) {
            return false;
        }
        let c = normalise(c);
        if !(self.query.footing_spacing.abs() > TINY_SPACING) {
            return false;
        }
        let radius = self.query.footing_diameter * 0.5;
        let filter = Filter::asset(self.query.query_filter);
        for at in cross_of(self.query.footing_spacing) {
            let start = madd(
                self.query.footing_up,
                n,
                add(spread(at, c, t), self.out.position),
            );
            let end = sub(start, scale(n, self.query.footing_down));
            let Some(hit) = self.scene.sphere(&Cast {
                start,
                end,
                radius,
                segment: [0.0; 3],
                filter,
                ignore: &self.ignore_self,
                pass_props: false,
                pass_unscened: false,
            }) else {
                return false;
            };
            if hit.not_walkable && !self.query.any_footing {
                return false;
            }
        }
        if self.query.snap {
            let raised = madd(SNAP_REACH, self.out.normal, self.out.position);
            let down = sub(raised, scale(self.out.normal, SNAP_REACH));
            if let Some(hit) = self.ray(
                raised,
                down,
                Filter::asset(self.query.snap_filter),
                &self.ignore_self,
            ) {
                self.out.position = hit.point;
            }
        }
        true
    }

    fn body(&self) -> bool {
        let raw_axis = self.query.body_height - 2.0 * self.query.body_radius;
        let axis = if raw_axis > 0.0 { raw_axis } else { 0.0 };
        let n = self.out.normal;
        let low = madd(
            SURFACE_LIFT,
            n,
            madd(self.query.body_radius, n, self.out.position),
        );
        !self.scene.capsule(&Cast {
            start: low,
            end: madd(axis, n, low),
            radius: self.query.body_radius,
            segment: [0.0; 3],
            filter: Filter::asset(self.query.query_filter),
            ignore: &self.ignore_self,
            pass_props: false,
            pass_unscened: false,
        })
    }

    fn second_filter(&self) -> Filter {
        if self.query.fallback {
            Filter::by_team(self.sight.team)
        } else {
            Filter::asset(self.query.strict_sight_filter)
        }
    }

    fn seen(&self, filter: Filter) -> bool {
        match self.sight.state {
            SightState::NoSight => true,
            SightState::MissingSight => false,
            SightState::SeenEntity => {
                let from = madd(SURFACE_LIFT, self.out.normal, self.out.position);
                let mut return_ignore;
                let ignore: &[u32] = if let Some(hit) =
                    self.ray(from, self.sight.target, filter, &self.query.ignore)
                {
                    if hit.entity == 0 || hit.entity != self.sight.entity {
                        return false;
                    }
                    return_ignore = Vec::with_capacity(self.query.ignore.len() + 1);
                    return_ignore.extend_from_slice(&self.query.ignore);
                    return_ignore.push(self.sight.entity);
                    &return_ignore
                } else {
                    &self.query.ignore
                };
                self.ray(self.sight.target, from, filter, ignore).is_none()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Floor `y = 0` and vertical wall `x = wall` (facing `-x`).
    struct Planes {
        wall: f32,
    }

    impl PlacementScene for Planes {
        fn ray(&self, cast: &Cast<'_>) -> Option<Hit> {
            let d = sub(cast.end, cast.start);
            let mut best = 2.0_f32;
            let mut hit = Hit::default();
            if d[1] < 0.0 && cast.start[1] >= 0.0 {
                let f = cast.start[1] / -d[1];
                if f <= 1.0 {
                    best = f;
                    hit = Hit {
                        point: madd(f, d, cast.start),
                        normal: [0.0, 1.0, 0.0],
                        fraction: f,
                        ..Hit::default()
                    };
                }
            }
            if d[0] > 0.0 && cast.start[0] <= self.wall {
                let f = (self.wall - cast.start[0]) / d[0];
                if f <= 1.0 && f < best {
                    best = f;
                    hit = Hit {
                        point: madd(f, d, cast.start),
                        normal: [-1.0, 0.0, 0.0],
                        fraction: f,
                        not_walkable: true,
                        ..Hit::default()
                    };
                }
            }
            (best <= 1.0).then_some(hit)
        }

        fn sphere(&self, cast: &Cast<'_>) -> Option<Hit> {
            if cast.start[1] - cast.radius >= 0.0 && cast.end[1] - cast.radius <= 0.0 {
                return Some(Hit {
                    point: [cast.start[0], 0.0, cast.start[2]],
                    normal: [0.0, 1.0, 0.0],
                    ..Hit::default()
                });
            }
            None
        }

        fn capsule(&self, _cast: &Cast<'_>) -> bool {
            false
        }
    }

    /// Floor with a hole around the origin so only offset cross samples succeed.
    struct HoleAtOrigin {
        hole_half_extent: f32,
    }

    impl PlacementScene for HoleAtOrigin {
        fn ray(&self, cast: &Cast<'_>) -> Option<Hit> {
            let d = sub(cast.end, cast.start);
            if d[1] >= 0.0 || cast.start[1] < 0.0 {
                return None;
            }
            let f = cast.start[1] / -d[1];
            if f > 1.0 {
                return None;
            }
            let pt = madd(f, d, cast.start);
            if pt[0].abs() < self.hole_half_extent && pt[2].abs() < self.hole_half_extent {
                return None;
            }
            Some(Hit {
                point: pt,
                normal: [0.0, 1.0, 0.0],
                fraction: f,
                ..Hit::default()
            })
        }

        fn sphere(&self, cast: &Cast<'_>) -> Option<Hit> {
            if cast.start[0].abs() < self.hole_half_extent
                && cast.start[2].abs() < self.hole_half_extent
            {
                return None;
            }
            if cast.start[1] - cast.radius >= 0.0 && cast.end[1] - cast.radius <= 0.0 {
                return Some(Hit {
                    point: [cast.start[0], 0.0, cast.start[2]],
                    normal: [0.0, 1.0, 0.0],
                    ..Hit::default()
                });
            }
            None
        }

        fn capsule(&self, _cast: &Cast<'_>) -> bool {
            false
        }
    }

    fn base_query() -> PlacementQuery {
        PlacementQuery {
            origin: [0.0, 1.0, 0.0],
            dir: [0.0, -1.0, 0.0],
            reference: [0.0, 0.0, 1.0],
            length: 3.0,
            side_spacing: 0.1,
            up: [0.0, 1.0, 0.0],
            slope_degrees: 10.0,
            side_degrees: 10.0,
            step_height: 0.05,
            footing_diameter: 0.1,
            footing_spacing: 0.2,
            footing_up: 0.1,
            footing_down: 0.2,
            ..PlacementQuery::default()
        }
    }

    #[test]
    fn preview_floor_hit_moves_position_and_preserves_verdict() {
        let mut q = base_query();
        q.has_preview = true;
        q.preview_origin = [2.0, 1.0, 3.0];
        q.preview_dir = [0.0, -1.0, 0.0];
        q.preview_length = 3.0;

        let a = compute(&Planes { wall: 100.0 }, &q, Sight::default());
        assert!(a.valid && a.hit);
        assert_eq!(a.position, [2.0, 0.0, 3.0]);
        assert_eq!(a.first, [2.0, 0.0, 3.0]);
        assert!((a.normal[1] - 1.0).abs() < 1e-6);

        q.has_preview = false;
        let b = compute(&Planes { wall: 100.0 }, &q, Sight::default());
        assert_eq!(b.position, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn failed_preview_keeps_search_position_and_updates_first() {
        let mut q = base_query();
        q.has_preview = true;
        q.preview_origin = [0.0, 1.0, 0.0];
        q.preview_dir = [0.0, 1.0, 0.0];
        q.preview_length = 2.0;

        let miss = compute(&Planes { wall: 100.0 }, &q, Sight::default());
        assert!(miss.valid);
        assert_eq!(miss.position, [0.0, 0.0, 0.0]);
        assert_eq!(miss.first, [0.0, 3.0, 0.0]);

        q.preview_dir = [1.0, 0.0, 0.0];
        let wall = compute(&Planes { wall: 1.0 }, &q, Sight::default());
        assert!(wall.valid && wall.hit);
        assert_eq!(wall.position, [0.0, 0.0, 0.0]);
        assert_eq!(wall.first, [1.0, 1.0, 0.0]);
    }

    #[test]
    fn cross_search_finds_adjacent_valid_sample_when_origin_is_blocked() {
        let scene = HoleAtOrigin {
            hole_half_extent: 0.4,
        };
        let mut q = base_query();
        q.sample_spacing = 0.0;
        let centre_only = compute(&scene, &q, Sight::default());
        assert!(!centre_only.valid);
        assert!(!centre_only.hit);
        assert_eq!(centre_only.first, [0.0, -2.0, 0.0]);

        q.sample_spacing = 1.0;
        let cross = compute(&scene, &q, Sight::default());
        assert!(cross.valid);
        assert!(cross.hit);
        // First sample still records the miss endpoint while position is the adjacent valid hit.
        assert_eq!(cross.first, [0.0, -2.0, 0.0]);
        assert!((cross.position[0] - 1.0).abs() < 1e-6 || (cross.position[0] + 1.0).abs() < 1e-6);
        assert_eq!(cross.position[1], 0.0);
    }

    #[test]
    fn preview_does_not_turn_invalid_search_valid() {
        let scene = HoleAtOrigin {
            hole_half_extent: 10.0,
        };
        let mut q = base_query();
        q.sample_spacing = 1.0;
        q.has_preview = true;
        q.preview_origin = [20.0, 1.0, 0.0];
        q.preview_dir = [0.0, -1.0, 0.0];
        q.preview_length = 3.0;

        let answer = compute(&scene, &q, Sight::default());
        assert!(!answer.valid, "preview hit must not flip valid verdict");
        assert!(answer.hit, "preview hit sets hit byte");
        assert_eq!(answer.position, [20.0, 0.0, 0.0]);
        assert_eq!(answer.first, [20.0, 0.0, 0.0]);
    }
}
