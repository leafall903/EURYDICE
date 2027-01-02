//! Float32 vector helpers matching the ValidatePlacement search math.
//!
//! Provenance: adapted from `OpenWatch internal/game/placement/math.go`
//! under `LicenseRef-OpenWatch-Snapshot-1.0`.

use super::Vec3f;

/// Squared length below which a direction or offset is treated as zero.
pub(crate) const ZERO_LENGTH2: f32 = f32::from_bits(0x03C8_0000);
/// Directions whose `|dot|` is within this distance of `1.0` are parallel.
pub(crate) const PARALLEL_ROOM: f32 = f32::from_bits(0x35A0_0000);
/// Spacings at or below this magnitude collapse to a single sample.
pub(crate) const TINY_SPACING: f32 = f32::from_bits(0x3400_0000);
/// Radians per degree in IEEE-754 `f32`.
pub(crate) const PER_DEGREE: f32 = f32::from_bits(0x3C8E_FA35);
/// Multiplier on the centre ray distance used to bound side-ray reach (~1.05).
pub(crate) const SIDE_STRETCH: f32 = f32::from_bits(0x3F86_6666);
/// Surface normal lift (~0.05 m) for clearance capsule and sight-ray endpoints.
pub(crate) const SURFACE_LIFT: f32 = f32::from_bits(0x3D4C_CCCD);
/// Length of the downward footing snap ray (~0.15 m).
pub(crate) const SNAP_REACH: f32 = f32::from_bits(0x3E19_999A);

#[inline]
pub(crate) fn add(v: Vec3f, w: Vec3f) -> Vec3f {
    [v[0] + w[0], v[1] + w[1], v[2] + w[2]]
}

#[inline]
pub(crate) fn sub(v: Vec3f, w: Vec3f) -> Vec3f {
    [v[0] - w[0], v[1] - w[1], v[2] - w[2]]
}

#[inline]
pub(crate) fn scale(v: Vec3f, s: f32) -> Vec3f {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
pub(crate) fn madd(s: f32, v: Vec3f, w: Vec3f) -> Vec3f {
    add(scale(v, s), w)
}

/// Adds `z` last to `(y + x)` to match the client's dot-product summation order.
#[inline]
pub(crate) fn dot(v: Vec3f, w: Vec3f) -> f32 {
    let x = v[0] * w[0];
    let y = v[1] * w[1];
    let z = v[2] * w[2];
    (y + x) + z
}

#[inline]
pub(crate) fn cross(a: Vec3f, b: Vec3f) -> Vec3f {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Treats both near-zero and NaN vectors as zero.
#[inline]
pub(crate) fn is_zero(v: Vec3f) -> bool {
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    !(dot(v, v) >= ZERO_LENGTH2)
}

/// Normalises a non-zero vector; returns `v` unchanged when degenerate.
#[inline]
pub(crate) fn normalise(v: Vec3f) -> Vec3f {
    let len_sq = dot(v, v);
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    if !(len_sq >= ZERO_LENGTH2) {
        return v;
    }
    scale(v, 1.0 / len_sq.sqrt())
}

#[inline]
pub(crate) fn cos_degrees(degrees: f32) -> f32 {
    (f64::from(degrees * PER_DEGREE)).cos() as f32
}

/// Returns `true` when two unit vectors are not parallel (NaN returns `false`).
#[inline]
pub(crate) fn apart(v: Vec3f, w: Vec3f) -> bool {
    (dot(v, w).abs() - 1.0).abs() > PARALLEL_ROOM
}

/// 5-point cross pattern: centre followed by four points `r` away.
#[inline]
pub(crate) fn cross_of(r: f32) -> [[f32; 2]; 5] {
    [[0.0, 0.0], [r, 0.0], [0.0, r], [-r, 0.0], [0.0, -r]]
}

/// Offset of a pattern point along two basis axes.
#[inline]
pub(crate) fn spread(at: [f32; 2], first: Vec3f, second: Vec3f) -> Vec3f {
    madd(at[1], second, scale(first, at[0]))
}

/// Orthonormal pair orthogonal to cast direction `d`, with `first` also
/// orthogonal to reference `r`.
pub(crate) fn pattern_basis(d: Vec3f, r: Vec3f) -> Option<(Vec3f, Vec3f)> {
    if is_zero(d) || is_zero(r) {
        return None;
    }
    let d = normalise(d);
    let r = normalise(r);
    if !apart(r, d) {
        return None;
    }
    let first = normalise(cross(r, d));
    Some((first, normalise(cross(d, first))))
}

/// Orthonormal pair in the plane of normal `n`: `u` orthogonal to reference `r`
/// and `v` the projection of `r` onto the plane.
pub(crate) fn surface_basis(r: Vec3f, n: Vec3f) -> Option<(Vec3f, Vec3f)> {
    if is_zero(r) || is_zero(n) {
        return None;
    }
    let r = normalise(r);
    let n = normalise(n);
    if !apart(r, n) {
        return None;
    }
    let u = normalise(cross(n, r));
    Some((u, normalise(cross(u, n))))
}
