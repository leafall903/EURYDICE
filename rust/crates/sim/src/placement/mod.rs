//! Generic placement validation and downward-pitch slam aim queries.
//!
//! Works alongside EURYDICE's capsule clearance solve
//! (`crate::game_combat::clearance`), which retains the ceiling-bounded
//! vertical cast and 3-step grown-capsule sweep with wall-tunnel guard.
//!
//! Provenance: `compute` and `find_aim` are adapted from
//! `OpenWatch internal/game/placement/{query,scene,compute,aim,math}.go`
//! under `LicenseRef-OpenWatch-Snapshot-1.0`. Filter asset GUIDs are caller-
//! supplied so zero STU hash or map/hero GUID literals reside in this module.

mod aim;
mod compute;
mod math;

pub use aim::{AimAnswer, AimQuery, find_aim, find_aim_with_barred, find_aim_with_environment};
pub use compute::compute;

/// Single-precision world position or direction `[x, y (up), z]`.
pub type Vec3f = [f32; 3];

/// Query parameters for [`compute`] (`STUStatescriptStateValidatePlacement`).
///
/// Filter fields carry caller-supplied asset GUIDs (`0` = none / generic scene).
#[derive(Clone, Debug, Default)]
pub struct PlacementQuery {
    pub origin: Vec3f,
    pub dir: Vec3f,
    pub reference: Vec3f,
    pub length: f32,
    /// Distance of the four outer cross samples from the centre (`<= tiny` = centre only).
    pub sample_spacing: f32,
    /// Lateral offset of the four side-ray endpoints on the hit plane.
    pub side_spacing: f32,
    /// Preferred surface-plane axis for the side rays.
    pub facing: Vec3f,
    /// Normal reference for slope validation; zero accepts any slope.
    pub up: Vec3f,
    pub slope_degrees: f32,
    /// Maximum angle between a side ray's normal and the centre hit's normal.
    pub side_degrees: f32,
    /// Maximum height over the centre plane allowed for a steeper side hit.
    pub step_height: f32,

    /// Accept non-walkable footing hits.
    pub any_footing: bool,
    pub footing_diameter: f32,
    pub footing_spacing: f32,
    pub footing_up: f32,
    pub footing_down: f32,
    /// Snap the validated position onto a short downward ray when `true`.
    pub snap: bool,

    /// Clearance capsule dimensions over the validated point.
    pub body_height: f32,
    pub body_radius: f32,

    /// Use the team-based filter for the second line-of-sight check.
    pub fallback: bool,
    /// Caller-supplied filter asset IDs (`0` = none).
    pub cast_filter: u64,
    pub query_filter: u64,
    pub sight_filter: u64,
    pub snap_filter: u64,
    pub strict_sight_filter: u64,

    pub self_entity: u32,
    pub ignore: Vec<u32>,
    pub sight_entity: u32,
    pub hard_point: u64,

    /// Optional second cast (`m_clientInitialFindCast`) whose hit replaces
    /// placement fields without overwriting the search's `valid` verdict.
    pub has_preview: bool,
    pub preview_origin: Vec3f,
    pub preview_dir: Vec3f,
    pub preview_length: f32,
}

/// Output of [`compute`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlacementAnswer {
    pub position: Vec3f,
    pub normal: Vec3f,
    pub tangent: Vec3f,
    /// Hit point of the first sample (or preview) ray, or its endpoint on miss.
    pub first: Vec3f,
    /// Owning entity ID (`0` for static map geometry).
    pub entity: u32,
    /// Verdict from the 5-point cross search (never overwritten by preview).
    pub valid: bool,
    /// True if the first sample ray hit, any sample was valid, or preview hit.
    pub hit: bool,
}

/// Filter describing what a [`PlacementScene`] cast intersects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub asset: u64,
    pub by_team: bool,
    pub team: i32,
}

impl Filter {
    #[inline]
    pub const fn asset(asset: u64) -> Self {
        Self {
            asset,
            by_team: false,
            team: 0,
        }
    }

    #[inline]
    pub const fn by_team(team: i32) -> Self {
        Self {
            asset: 0,
            by_team: true,
            team,
        }
    }
}

/// Single cast request sent to a [`PlacementScene`].
#[derive(Clone, Debug, Default)]
pub struct Cast<'a> {
    pub start: Vec3f,
    pub end: Vec3f,
    pub radius: f32,
    /// Non-zero axis sweeps a capsule instead of a sphere.
    pub segment: Vec3f,
    pub filter: Filter,
    pub ignore: &'a [u32],
    /// Pass standing breakable props.
    pub pass_props: bool,
    /// Pass breakable props that omit the scene collision category.
    pub pass_unscened: bool,
}

/// Intersection result from a [`PlacementScene`] cast.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hit {
    pub point: Vec3f,
    pub normal: Vec3f,
    pub fraction: f32,
    pub entity: u32,
    pub not_walkable: bool,
    /// Hit a non-carrying map object (for `AimFinder::on_object`).
    pub object: bool,
}

/// Nearby triangle face returned by [`PlacementScene::faces_near`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Face {
    pub up_y: f64,
    pub not_walkable: bool,
    pub distance2: f64,
}

/// State of the optional entity line-of-sight check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SightState {
    #[default]
    NoSight,
    MissingSight,
    SeenEntity,
}

/// Line-of-sight target supplied alongside [`PlacementQuery`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sight {
    pub state: SightState,
    pub entity: u32,
    pub team: i32,
    pub target: Vec3f,
}

/// Geometry query abstraction used by [`compute`] and [`find_aim`].
pub trait PlacementScene {
    fn ray(&self, cast: &Cast<'_>) -> Option<Hit>;
    fn sphere(&self, cast: &Cast<'_>) -> Option<Hit>;
    fn capsule(&self, cast: &Cast<'_>) -> bool;

    /// Optional stepped sphere sweep for posed non-carrying map objects.
    fn stepped_sphere(&self, _cast: &Cast<'_>) -> Option<Hit> {
        None
    }

    /// Optional nearby triangle probe used by `find_aim`'s floor test.
    fn faces_near(&self, _at: Vec3f, _radius: f32) -> Option<Vec<Face>> {
        None
    }
}
