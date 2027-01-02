//! Downward-pitch slam aim search guarded by `MapEnvironment::barred_query`.
//!
//! Provenance: adapted from `OpenWatch internal/game/placement/aim.go`
//! under `LicenseRef-OpenWatch-Snapshot-1.0`.

use std::f64::consts::{FRAC_PI_2, PI};

use super::{
    Cast, Filter, PlacementScene, Vec3f,
    math::{TINY_SPACING, ZERO_LENGTH2},
};
use crate::map_environment::MapEnvironment;

const AIM_FLOOR_Y: f64 = 0.71934;
const AIM_SKIN: f64 = 0.015;
const AIM_SIGHT_OVER: f64 = 0.1;
const AIM_NO_HEIGHT: f64 = 0.004;
const AIM_MAX_RAISES: usize = 10;
const AIM_NEAR_POINTS: usize = 2;
const AIM_FACE_REACH: f32 = 0.05;
const AIM_FACE_UP: f64 = 1.19209e-5;

/// Input parameters for [`find_aim`] (`STUStatescriptStateFindGround`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AimQuery {
    pub eye: Vec3f,
    pub view: Vec3f,
    /// When `true`, callers should fill `eye` from the drawn body position.
    pub from_drawn: bool,

    pub reach: f32,
    pub min_distance: f32,
    /// Pitch retry step in degrees (defaults to straight down when `<= 0`).
    pub raise_step: f32,
    pub radius: f32,
    pub lift: f32,
    pub spacing: f32,
    /// Half vertical FOV in radians bounding sample drop depth.
    pub depth_cone: f32,
    pub fit_height: f32,
    pub sight_low: f32,
    pub has_sight_low: bool,
    pub fit_width: f32,
    pub any_surface: bool,
    pub ceiling: f32,
    pub has_ceiling: bool,
}

/// Output of [`find_aim`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AimAnswer {
    pub point: Vec3f,
    pub found: bool,
    /// Moving-platform carrier entity (`0` for static map geometry).
    pub carrier: u32,
}

/// Finds a slam floor point without barred-volume filtering.
pub fn find_aim(scene: &dyn PlacementScene, query: &AimQuery) -> AimAnswer {
    find_aim_with_barred(scene, query, None)
}

/// Finds a slam floor point guarded by `env.barred_query` from `[F-M16]`.
pub fn find_aim_with_environment(
    scene: &dyn PlacementScene,
    query: &AimQuery,
    env: &MapEnvironment,
) -> AimAnswer {
    let barred = |from: [f64; 3], to: [f64; 3]| env.barred_query(from, to);
    find_aim_with_barred(scene, query, Some(&barred))
}

/// Finds a slam floor point with an optional barred-segment callback.
///
/// The callback truncates the initial view segment before the first sweep and
/// rejects candidate floor points inside barring volumes or below
/// `barred_height`.
type BarredFn<'a> = &'a dyn Fn([f64; 3], [f64; 3]) -> ([f64; 3], bool);

pub fn find_aim_with_barred(
    scene: &dyn PlacementScene,
    query: &AimQuery,
    barred: Option<BarredFn<'_>>,
) -> AimAnswer {
    let eye = V3::from_vec3f(query.eye);
    let mut reach = f64::from(query.reach);
    let Some(mut view) = V3::from_vec3f(query.view).unit() else {
        return AimAnswer::default();
    };
    if reach <= 0.0 || !reach.is_finite() {
        return AimAnswer::default();
    }

    let mut end = eye.add(view.scale(reach));
    if let Some(check) = barred {
        let (at, stop) = check([eye.x, eye.y, eye.z], [end.x, end.y, end.z]);
        if stop {
            end = V3::new(at[0], at[1], at[2]);
            reach = end.sub(eye).length();
        }
    }

    let mut finder = AimFinder {
        scene,
        query,
        barred,
        eye,
        view,
        radius: f64::from(query.radius) + AIM_SKIN,
        lift: f64::from(query.lift),
        reach,
    };

    let mut polar = FRAC_PI_2 - (view.y.clamp(-1.0, 1.0) as f32).asin() as f64;
    let mut step = f64::from(query.raise_step) * PI / 180.0;
    if step <= 0.0 {
        step = polar;
    }
    let mut steps = 0usize;
    let mut turn = 0.0_f64;
    if step > 0.0 {
        steps = (polar / step).abs().min(AIM_MAX_RAISES as f64) as usize;
        turn = step - (polar - (polar / step).trunc() * step);
    }
    let flat = V3::new(view.x, 0.0, view.z).unit();

    for attempt in 0.. {
        finder.view = view;
        match finder.aim(end) {
            AimVerdict::Found(floor) => {
                return AimAnswer {
                    point: floor.at.to_vec3f(),
                    found: true,
                    carrier: floor.carrier,
                };
            }
            AimVerdict::Walled => return AimAnswer::default(),
            AimVerdict::TooNear | AimVerdict::None => {
                let Some(flat_dir) = flat else {
                    return AimAnswer::default();
                };
                if attempt >= steps {
                    return AimAnswer::default();
                }
                polar += turn;
                turn = step;
                view = flat_dir
                    .scale(polar.sin())
                    .add(V3::new(0.0, polar.cos(), 0.0));
                end = eye.add(view.scale(reach));
            }
        }
    }
    AimAnswer::default()
}

struct AimFinder<'a> {
    scene: &'a dyn PlacementScene,
    query: &'a AimQuery,
    barred: Option<BarredFn<'a>>,
    eye: V3,
    view: V3,
    radius: f64,
    lift: f64,
    reach: f64,
}

#[derive(Clone, Copy)]
struct AimHit {
    point: V3,
    normal: V3,
    fraction: f64,
    not_ground: bool,
    entity: u32,
    object: bool,
}

#[derive(Clone, Copy)]
struct AimFloor {
    at: V3,
    carrier: u32,
}

enum AimVerdict {
    Found(AimFloor),
    TooNear,
    None,
    Walled,
}

impl<'a> AimFinder<'a> {
    fn sweep(&self, from: V3, to: V3, radius: f64, seg: V3) -> Option<AimHit> {
        self.sweep_as(from, to, radius, seg, false)
    }

    fn clear(&self, from: V3, to: V3, radius: f64) -> bool {
        self.sweep_as(from, to, radius, V3::default(), true)
            .is_none()
    }

    fn sweep_as(&self, from: V3, to: V3, radius: f64, seg: V3, pass_props: bool) -> Option<AimHit> {
        let hit = self.scene.sphere(&Cast {
            start: from.to_vec3f(),
            end: to.to_vec3f(),
            radius: radius as f32,
            segment: seg.to_vec3f(),
            filter: Filter::default(),
            ignore: &[],
            pass_props,
            pass_unscened: true,
        })?;
        Some(AimHit {
            point: V3::from_vec3f(hit.point),
            normal: V3::from_vec3f(hit.normal),
            fraction: f64::from(hit.fraction),
            not_ground: hit.not_walkable,
            entity: hit.entity,
            object: hit.object,
        })
    }

    fn view_sweep(&self, end: V3) -> Option<AimHit> {
        let hit = self.scene.sphere(&Cast {
            start: self.eye.to_vec3f(),
            end: end.to_vec3f(),
            radius: self.radius as f32,
            segment: [0.0; 3],
            filter: Filter::default(),
            ignore: &[],
            pass_props: true,
            pass_unscened: false,
        })?;
        Some(AimHit {
            point: V3::from_vec3f(hit.point),
            normal: V3::from_vec3f(hit.normal),
            fraction: f64::from(hit.fraction),
            not_ground: hit.not_walkable,
            entity: hit.entity,
            object: hit.object,
        })
    }

    fn on_object(&self, mut hit: AimHit, end: V3) -> AimHit {
        let way = end.sub(self.eye);
        let Some(direction) = way.unit() else {
            return hit;
        };
        let depth = hit.fraction * way.length() + self.radius + AIM_SKIN;
        let Some(ray) = self.ray(self.eye, self.eye.add(direction.scale(depth))) else {
            hit.point = self.eye.add(direction.scale(depth));
            return hit;
        };
        hit.point = ray.point;
        hit.normal = ray.normal;
        if let Some(stepped) = self.scene.stepped_sphere(&Cast {
            start: self.eye.to_vec3f(),
            end: end.to_vec3f(),
            radius: self.radius as f32,
            segment: [0.0; 3],
            filter: Filter::default(),
            ignore: &[],
            pass_props: true,
            pass_unscened: false,
        }) {
            if stepped.object {
                hit.point = V3::from_vec3f(stepped.point);
                hit.normal = V3::from_vec3f(stepped.normal);
            }
        }
        hit
    }

    fn ray(&self, from: V3, to: V3) -> Option<AimHit> {
        let hit = self.scene.ray(&Cast {
            start: from.to_vec3f(),
            end: to.to_vec3f(),
            radius: 0.0,
            segment: [0.0; 3],
            filter: Filter::default(),
            ignore: &[],
            pass_props: false,
            pass_unscened: true,
        })?;
        Some(AimHit {
            point: V3::from_vec3f(hit.point),
            normal: V3::from_vec3f(hit.normal),
            fraction: f64::from(hit.fraction),
            not_ground: hit.not_walkable,
            entity: hit.entity,
            object: hit.object,
        })
    }

    fn blocked(&self, from: V3, to: V3) -> bool {
        self.scene
            .ray(&Cast {
                start: from.to_vec3f(),
                end: to.to_vec3f(),
                radius: 0.0,
                segment: [0.0; 3],
                filter: Filter::default(),
                ignore: &[],
                pass_props: true,
                pass_unscened: false,
            })
            .is_some()
    }

    fn aim(&self, end: V3) -> AimVerdict {
        let (mut chosen, mut other) = (end, end);
        if let Some(mut hit) = self.view_sweep(end) {
            if hit.object {
                hit = self.on_object(hit, end);
            }
            let a = if hit.normal.y > AIM_FLOOR_Y {
                hit.point.add(V3::new(0.0, self.lift, 0.0))
            } else {
                hit.point.add(hit.normal.scale(self.lift))
            };
            let b = hit.point.sub(self.view.scale(self.lift));
            let mut start = self.eye.add(end.sub(self.eye).scale(hit.fraction));
            let back = self.eye.sub(start);
            if back.length2() >= AIM_SKIN * AIM_SKIN {
                if let Some(dir) = back.unit() {
                    start = start.add(dir.scale(AIM_SKIN));
                }
            }
            let a_blocked = !self.clear(start, a, self.radius - AIM_SKIN);
            let b_blocked = !self.clear(start, b, self.radius - AIM_SKIN);
            match (a_blocked, b_blocked) {
                (true, true) => return AimVerdict::Walled,
                (false, false) => {
                    chosen = a;
                    other = b;
                }
                (false, true) => {
                    chosen = a;
                    other = a;
                }
                (true, false) => {
                    chosen = b;
                    other = b;
                }
            }
        }
        let near = square32(self.query.min_distance);
        if chosen.sub(self.eye).length2() < near {
            chosen = other;
        } else if other.sub(self.eye).length2() < near {
            other = chosen;
        }
        if chosen.sub(self.eye).length2() < near {
            return AimVerdict::TooNear;
        }
        self.samples(chosen, other)
    }

    fn samples(&self, a: V3, b: V3) -> AimVerdict {
        let spacing = f64::from(self.query.spacing).abs();
        if spacing <= f64::from(TINY_SPACING) {
            return AimVerdict::None;
        }
        let way_a = self.eye.sub(a);
        let near_a = way_a.length();
        let Some(dir_a) = way_a.unit() else {
            return AimVerdict::None;
        };
        let way_b = self.eye.sub(b);
        let near_b = way_b.length();
        let Some(dir_b) = way_b.unit() else {
            return AimVerdict::None;
        };
        let far_count = (near_b / spacing + 0.5) as usize;
        let far_step = if far_count > 0 {
            near_b / far_count as f64
        } else {
            spacing
        };
        let near_count = if self.lift > 0.0 {
            ((near_a / self.lift + 0.5).min(AIM_NEAR_POINTS as f64)) as usize
        } else {
            0
        };

        let mut found = Vec::new();
        for i in 0..near_count {
            if let AimVerdict::Found(floor) = self.sample(i, a, dir_a, near_a, self.lift, false) {
                found.push(floor);
                break;
            }
        }
        let mut end = far_count;
        let mut i = 0;
        while i < end {
            if let AimVerdict::Found(floor) = self.sample(i, b, dir_b, near_b, far_step, true) {
                found.push(floor);
                end = end.min(i + 3);
            }
            i += 1;
        }
        if found.is_empty() {
            return AimVerdict::None;
        }
        let forward = dir_a.scale(-1.0);
        let Some(right) = forward.cross(V3::new(0.0, 1.0, 0.0)).unit() else {
            return AimVerdict::Found(found[0]);
        };
        let up = right.cross(forward);
        let mut best: Option<usize> = None;
        let mut best_off = f64::from(f32::MAX);
        for (idx, floor) in found.iter().enumerate() {
            let rel = floor.at.sub(self.eye);
            let depth = rel.dot(forward);
            if depth.abs() < f64::from(ZERO_LENGTH2) {
                continue;
            }
            let off = (rel.dot(up) / depth).abs();
            if off < best_off {
                best = Some(idx);
                best_off = off;
            }
        }
        match best {
            Some(idx) => AimVerdict::Found(found[idx]),
            None => AimVerdict::None,
        }
    }

    fn sample(
        &self,
        i: usize,
        start: V3,
        dir: V3,
        from_eye: f64,
        spacing: f64,
        sweep: bool,
    ) -> AimVerdict {
        let p = start.add(dir.scale(i as f64 * spacing));
        let toward: f64 = if dir.y < 0.0 { -1.0 } else { 1.0 };
        let seg = if sweep && !(toward < 0.0 && i == 0) {
            start.add(dir.scale((i as f64 + toward) * spacing)).sub(p)
        } else {
            V3::default()
        };
        let down = self.depth(from_eye - i as f64 * spacing) + self.lift;
        let hit = if seg.is_zero() {
            self.ray(p, p.sub(V3::new(0.0, down, 0.0)))
        } else {
            self.sweep(p, p.sub(V3::new(0.0, down, 0.0)), self.radius, seg)
        };
        let Some(hit) = hit else {
            return AimVerdict::None;
        };
        if !self.is_floor(hit) {
            return AimVerdict::None;
        }
        let floor = hit.point;
        if let Some(check) = self.barred {
            let pt = [floor.x, floor.y, floor.z];
            if check(pt, pt).1 {
                return AimVerdict::None;
            }
        }
        if floor.sub(self.eye).length2() < square32(self.query.min_distance) {
            return AimVerdict::TooNear;
        }
        let lifted = floor.add(V3::new(0.0, (down * hit.fraction).min(AIM_SKIN), 0.0));
        if self.query.has_ceiling && lifted.y > f64::from(self.query.ceiling) {
            return AimVerdict::None;
        }
        if !self.seen(lifted) || !self.fits(lifted) {
            return AimVerdict::None;
        }
        AimVerdict::Found(AimFloor {
            at: floor,
            carrier: hit.entity,
        })
    }

    fn is_floor(&self, hit: AimHit) -> bool {
        let walkable = |not_ground: bool| !not_ground || self.query.any_surface;
        if hit.entity != 0 {
            return hit.normal.y > AIM_FLOOR_Y && walkable(hit.not_ground);
        }
        let Some(faces) = self.scene.faces_near(hit.point.to_vec3f(), AIM_FACE_REACH) else {
            return hit.normal.y > AIM_FLOOR_Y && walkable(hit.not_ground);
        };
        if faces.is_empty() {
            return hit.normal.y > AIM_FLOOR_Y && walkable(hit.not_ground);
        }
        let mut floor = false;
        let mut best = 1000.0_f64;
        for face in faces {
            let limit = if floor {
                best - AIM_FACE_UP
            } else {
                best + AIM_FACE_UP
            };
            if face.distance2 > limit || face.up_y < AIM_FACE_UP {
                continue;
            }
            let up = face.up_y > AIM_FLOOR_Y;
            floor = up && walkable(face.not_walkable);
            if up {
                best = face.distance2;
            }
        }
        floor
    }

    fn depth(&self, from_eye: f64) -> f64 {
        let cone = f64::from(self.query.depth_cone);
        let angle = (PI - cone) - (1.0 - self.view.y) * FRAC_PI_2;
        if angle <= 0.0 {
            return self.reach;
        }
        (from_eye * cone.sin() / angle.sin()).min(self.reach)
    }

    fn seen(&self, floor: V3) -> bool {
        let half = f64::from(self.query.fit_height) * 0.5;
        let high = half.abs() > AIM_NO_HEIGHT;
        let low = floor.add(V3::new(0.0, f64::from(self.query.sight_low), 0.0));
        let top = if high {
            floor.add(V3::new(0.0, half + AIM_SIGHT_OVER, 0.0))
        } else {
            low
        };
        if self.blocked(top, self.eye) || self.blocked(self.eye, top) {
            return false;
        }
        !(high && self.query.has_sight_low && self.blocked(self.eye, low))
    }

    fn fits(&self, floor: V3) -> bool {
        let r = f64::from(self.query.fit_width) * 0.5;
        let rise = f64::from(self.query.fit_height) - r;
        if rise <= 0.0 {
            return true;
        }
        let from = floor.add(V3::new(0.0, r + AIM_SIGHT_OVER, 0.0));
        self.clear(from, from.add(V3::new(0.0, rise, 0.0)), r)
    }
}

#[inline]
fn square32(x: f32) -> f64 {
    f64::from(x * x)
}

#[derive(Clone, Copy, Default)]
struct V3 {
    x: f64,
    y: f64,
    z: f64,
}

impl V3 {
    #[inline]
    const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    fn from_vec3f(v: Vec3f) -> Self {
        Self::new(f64::from(v[0]), f64::from(v[1]), f64::from(v[2]))
    }

    #[inline]
    fn to_vec3f(self) -> Vec3f {
        [self.x as f32, self.y as f32, self.z as f32]
    }

    #[inline]
    fn is_zero(self) -> bool {
        self.x == 0.0 && self.y == 0.0 && self.z == 0.0
    }

    #[inline]
    fn add(self, w: Self) -> Self {
        Self::new(self.x + w.x, self.y + w.y, self.z + w.z)
    }

    #[inline]
    fn sub(self, w: Self) -> Self {
        Self::new(self.x - w.x, self.y - w.y, self.z - w.z)
    }

    #[inline]
    fn scale(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[inline]
    fn dot(self, w: Self) -> f64 {
        self.x * w.x + self.y * w.y + self.z * w.z
    }

    #[inline]
    fn length2(self) -> f64 {
        self.dot(self)
    }

    #[inline]
    fn length(self) -> f64 {
        self.length2().sqrt()
    }

    #[inline]
    fn cross(self, w: Self) -> Self {
        Self::new(
            self.y * w.z - self.z * w.y,
            self.z * w.x - self.x * w.z,
            self.x * w.y - self.y * w.x,
        )
    }

    #[inline]
    fn unit(self) -> Option<Self> {
        let len = self.length();
        if len > 0.0 && len.is_finite() {
            Some(self.scale(1.0 / len))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{map_environment::EnvironmentCatalog, placement::Hit};

    #[derive(Default)]
    struct FlatScene {
        first_end: RefCell<Option<Vec3f>>,
    }

    impl PlacementScene for FlatScene {
        fn ray(&self, _cast: &Cast<'_>) -> Option<Hit> {
            None
        }

        fn sphere(&self, cast: &Cast<'_>) -> Option<Hit> {
            if self.first_end.borrow().is_none() {
                *self.first_end.borrow_mut() = Some(cast.end);
            }
            if cast.start[1] <= 0.0 || cast.end[1] > 0.0 {
                return None;
            }
            let t = cast.start[1] / (cast.start[1] - cast.end[1]);
            let point = [
                cast.start[0] + (cast.end[0] - cast.start[0]) * t,
                0.0,
                cast.start[2] + (cast.end[2] - cast.start[2]) * t,
            ];
            Some(Hit {
                point,
                normal: [0.0, 1.0, 0.0],
                fraction: t,
                ..Hit::default()
            })
        }

        fn capsule(&self, _cast: &Cast<'_>) -> bool {
            false
        }
    }

    /// Flat floor `y = 0` that only extends to `max_z`.
    struct NearFloor {
        max_z: f32,
    }

    impl PlacementScene for NearFloor {
        fn ray(&self, _cast: &Cast<'_>) -> Option<Hit> {
            None
        }

        fn sphere(&self, cast: &Cast<'_>) -> Option<Hit> {
            if cast.start[1] <= 0.0 || cast.end[1] > 0.0 {
                return None;
            }
            let t = cast.start[1] / (cast.start[1] - cast.end[1]);
            let z = cast.start[2] + (cast.end[2] - cast.start[2]) * t;
            if z > self.max_z {
                return None;
            }
            let x = cast.start[0] + (cast.end[0] - cast.start[0]) * t;
            Some(Hit {
                point: [x, 0.0, z],
                normal: [0.0, 1.0, 0.0],
                fraction: t,
                ..Hit::default()
            })
        }

        fn capsule(&self, _cast: &Cast<'_>) -> bool {
            false
        }
    }

    fn base_aim_query() -> AimQuery {
        AimQuery {
            eye: [0.0, 5.0, 0.0],
            view: [0.0, -0.6, 0.8],
            reach: 30.0,
            radius: 0.1,
            lift: 0.5,
            spacing: 1.0,
            depth_cone: 0.5,
            fit_height: 1.5,
            fit_width: 0.8,
            raise_step: 1.0,
            ..AimQuery::default()
        }
    }

    #[test]
    fn barred_callback_rejects_floor_and_truncates_first_sweep() {
        let free = find_aim(&FlatScene::default(), &base_aim_query());
        assert!(free.found);

        let floor_barred = |from: [f64; 3], to: [f64; 3]| (to, from == to && from[1] < 0.1);
        let rejected = find_aim_with_barred(
            &FlatScene::default(),
            &base_aim_query(),
            Some(&floor_barred),
        );
        assert!(!rejected.found, "floor in barred place must be rejected");

        let stop = [0.0, 2.0, 4.0];
        let seg_barred = |from: [f64; 3], to: [f64; 3]| (stop, from != to);
        let scene = FlatScene::default();
        let _answer = find_aim_with_barred(&scene, &base_aim_query(), Some(&seg_barred));
        assert_eq!(*scene.first_end.borrow(), Some([0.0, 2.0, 4.0]));
    }

    #[test]
    fn find_aim_retries_downward_pitch_to_hit_near_floor() {
        let scene = NearFloor { max_z: 6.0 };
        let mut q = base_aim_query();
        q.view = [0.0, -0.1, 0.995];
        q.raise_step = 10.0;
        let answer = find_aim(&scene, &q);
        assert!(
            answer.found,
            "downward pitch retry must locate the nearby floor"
        );
        assert!(answer.point[2] <= 6.0);
        assert_eq!(answer.point[1], 0.0);
    }

    #[test]
    fn find_aim_with_environment_rejects_below_barred_height_and_inside_volume() {
        let below_doc = serde_json::json!({
            "version": 1,
            "maps": {
                "0x0800000000000001": {
                    "barred_height": 0.5,
                    "lethal_volumes": []
                }
            }
        });
        let below = EnvironmentCatalog::from_json(&below_doc.to_string())
            .unwrap()
            .for_map(0x0800_0000_0000_0001);
        let rejected_height =
            find_aim_with_environment(&FlatScene::default(), &base_aim_query(), &below);
        assert!(
            !rejected_height.found,
            "floor below barred_height must be rejected"
        );

        let volume_doc = serde_json::json!({
            "version": 1,
            "maps": {
                "0x0800000000000002": {
                    "lethal_volumes": [
                        {"min": [-5.0, -1.0, 0.0], "max": [5.0, 1.0, 20.0]}
                    ]
                }
            }
        });
        let volume_env = EnvironmentCatalog::from_json(&volume_doc.to_string())
            .unwrap()
            .for_map(0x0800_0000_0000_0002);
        let rejected_volume =
            find_aim_with_environment(&FlatScene::default(), &base_aim_query(), &volume_env);
        assert!(
            !rejected_volume.found,
            "floor inside barring volume must be rejected"
        );
    }
}
