//! Coordinate system bridge between id Tech 3 / Wolfenstein: Enemy Territory (Z-up)
//! and Bevy (Y-up).
//!
//! Both coordinate systems are right-handed:
//! - id Tech 3 / W:ET: `+X` East, `+Y` North, `+Z` Up
//! - Bevy: `+X` Right (East), `+Y` Up, `-Z` Forward (North)
//!
//! The basis change `M(x, y, z) = (x, z, -y)` is a proper rotation of `-90°` around `+X`
//! with `det(M) = +1`, preserving right-handedness, triangle winding order, and cross products.

use bevy::prelude::{Mat3, Quat, Vec3 as BevyVec3};

/// Convert a position or displacement vector from id Tech 3 Z-up (`glam::Vec3`)
/// to Bevy Y-up (`bevy::prelude::Vec3`).
#[inline]
#[must_use]
pub fn et_to_bevy_pos(v: glam::Vec3) -> BevyVec3 {
    BevyVec3::new(v.x, v.z, -v.y)
}

/// Convert a position or displacement vector from Bevy Y-up (`bevy::prelude::Vec3`)
/// back to id Tech 3 Z-up (`glam::Vec3`).
#[inline]
#[must_use]
pub fn bevy_to_et_pos(v: BevyVec3) -> glam::Vec3 {
    glam::Vec3::new(v.x, -v.z, v.y)
}

/// Convert a direction or surface normal vector from id Tech 3 Z-up (`glam::Vec3`)
/// to a normalized Bevy Y-up vector (`bevy::prelude::Vec3`).
#[inline]
#[must_use]
pub fn et_to_bevy_normal(n: glam::Vec3) -> BevyVec3 {
    BevyVec3::new(n.x, n.z, -n.y).normalize_or_zero()
}

/// Convert a direction or surface normal vector from Bevy Y-up (`bevy::prelude::Vec3`)
/// back to a normalized id Tech 3 Z-up vector (`glam::Vec3`).
#[inline]
#[must_use]
pub fn bevy_to_et_normal(n: BevyVec3) -> glam::Vec3 {
    glam::Vec3::new(n.x, -n.z, n.y).normalize_or_zero()
}

/// Convert a tangent vector `(tx, ty, tz, handedness)` from id Tech 3 Z-up to Bevy Y-up.
///
/// Because the basis transform has determinant `+1`, bitangent handedness (`w`) is preserved.
#[inline]
#[must_use]
pub fn et_to_bevy_tangent(t: glam::Vec4) -> [f32; 4] {
    let dir = BevyVec3::new(t.x, t.z, -t.y).normalize_or_zero();
    [dir.x, dir.y, dir.z, t.w]
}

/// Convert Wolfenstein: Enemy Territory Euler angles `[pitch, yaw, roll]` in degrees
/// (following id Tech 3 `AngleVectors` conventions) into a Bevy Y-up orientation [`Quat`].
///
/// Convention:
/// - `pitch > 0` looks downward, `pitch < 0` looks upward
/// - `yaw = 0°` faces `+X` (East), `yaw = 90°` faces `+Y` (North, Bevy `-Z`),
///   `yaw = 180°` faces `-X` (West), `yaw = 270°` faces `-Y` (South, Bevy `+Z`)
/// - `roll > 0` banks clockwise around the forward axis
///
/// A Bevy entity with the returned rotation faces along `-Z` in local space, so
/// `quat * Vec3::NEG_Z` equals `et_to_bevy_normal(forward_et)`.
#[must_use]
pub fn et_angles_to_bevy_quat(angles_deg: glam::Vec3) -> Quat {
    let (sp, cp) = angles_deg.x.to_radians().sin_cos();
    let (sy, cy) = angles_deg.y.to_radians().sin_cos();
    let (sr, cr) = angles_deg.z.to_radians().sin_cos();

    // Exact id Tech 3 AngleVectors basis in Z-up space.
    let forward_et = glam::Vec3::new(cp * cy, cp * sy, -sp);
    let right_et = glam::Vec3::new(-sr * sp * cy + cr * sy, -sr * sp * sy - cr * cy, -sr * cp);
    let up_et = glam::Vec3::new(cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp);

    // Map into Bevy right-handed local axes: +X = right, +Y = up, +Z = back (-forward).
    let bevy_right = et_to_bevy_pos(right_et);
    let bevy_up = et_to_bevy_pos(up_et);
    let bevy_back = -et_to_bevy_pos(forward_et);

    Quat::from_mat3(&Mat3::from_cols(bevy_right, bevy_up, bevy_back)).normalize()
}

/// Smooth Hermite interpolation in `[0.0, 1.0]` between `edge0` and `edge1`.
#[inline]
#[must_use]
pub(crate) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let span = edge1 - edge0;
    if span.abs() <= 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / span).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Zero-allocation ASCII case-insensitive suffix check.
#[inline]
#[must_use]
pub(crate) fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1e-5;

    #[test]
    fn basis_matrix_preserves_handedness_and_orthonormality() {
        // Columns: images of the id Tech 3 basis vectors (+X East, +Y North, +Z Up).
        let m = Mat3::from_cols(
            et_to_bevy_pos(glam::Vec3::X),
            et_to_bevy_pos(glam::Vec3::Y),
            et_to_bevy_pos(glam::Vec3::Z),
        );
        assert!(
            (m.determinant() - 1.0).abs() < EPS,
            "basis matrix determinant must be +1, got {}",
            m.determinant()
        );

        let prod = m.transpose() * m;
        assert!((prod.x_axis - BevyVec3::X).length() < EPS);
        assert!((prod.y_axis - BevyVec3::Y).length() < EPS);
        assert!((prod.z_axis - BevyVec3::Z).length() < EPS);

        // Cross product preservation verifies right-handedness.
        let a = glam::Vec3::new(1.5, -2.0, 0.75);
        let b = glam::Vec3::new(-0.5, 3.25, 4.0);
        let lhs = et_to_bevy_pos(a.cross(b));
        let rhs = et_to_bevy_pos(a).cross(et_to_bevy_pos(b));
        assert!((lhs - rhs).length() < EPS);
    }

    #[test]
    fn position_and_normal_roundtrip_invertibility() {
        let samples = [
            glam::Vec3::ZERO,
            glam::Vec3::new(128.0, -256.5, 64.25),
            glam::Vec3::new(-4096.0, 1024.0, -512.0),
            glam::Vec3::new(0.25, 0.5, -0.75),
        ];

        for v in samples {
            let bevy = et_to_bevy_pos(v);
            let roundtrip = bevy_to_et_pos(bevy);
            assert!(
                (roundtrip - v).length() < EPS,
                "roundtrip mismatch for {v:?}: got {roundtrip:?}"
            );

            if v.length_squared() > 0.0 {
                let n = v.normalize();
                let n_bevy = et_to_bevy_normal(n);
                assert!((n_bevy.length() - 1.0).abs() < EPS);
                let n_rt = bevy_to_et_normal(n_bevy);
                assert!((n_rt - n).length() < EPS);
            }
        }
    }

    #[test]
    fn cardinal_directions_map_correctly() {
        // +X East -> +X
        assert!((et_to_bevy_pos(glam::Vec3::X) - BevyVec3::X).length() < EPS);
        // +Y North -> -Z
        assert!((et_to_bevy_pos(glam::Vec3::Y) - BevyVec3::NEG_Z).length() < EPS);
        // +Z Up -> +Y
        assert!((et_to_bevy_pos(glam::Vec3::Z) - BevyVec3::Y).length() < EPS);

        // Inverse cardinals
        assert!((bevy_to_et_pos(BevyVec3::X) - glam::Vec3::X).length() < EPS);
        assert!((bevy_to_et_pos(BevyVec3::NEG_Z) - glam::Vec3::Y).length() < EPS);
        assert!((bevy_to_et_pos(BevyVec3::Y) - glam::Vec3::Z).length() < EPS);
    }

    #[test]
    fn et_angles_map_to_expected_bevy_orientations() {
        // Yaw = 90° faces North (+Y in ET -> -Z in Bevy), matching Bevy identity forward.
        let q_north = et_angles_to_bevy_quat(glam::Vec3::new(0.0, 90.0, 0.0));
        assert!((q_north * BevyVec3::NEG_Z - BevyVec3::NEG_Z).length() < EPS);
        assert!((q_north * BevyVec3::Y - BevyVec3::Y).length() < EPS);
        assert!((q_north * BevyVec3::X - BevyVec3::X).length() < EPS);

        // Yaw = 0° faces East (+X in ET -> +X in Bevy).
        let q_east = et_angles_to_bevy_quat(glam::Vec3::new(0.0, 0.0, 0.0));
        assert!((q_east * BevyVec3::NEG_Z - BevyVec3::X).length() < EPS);
        assert!((q_east * BevyVec3::Y - BevyVec3::Y).length() < EPS);

        // Yaw = 180° faces West (-X in ET -> -X in Bevy).
        let q_west = et_angles_to_bevy_quat(glam::Vec3::new(0.0, 180.0, 0.0));
        assert!((q_west * BevyVec3::NEG_Z - BevyVec3::NEG_X).length() < EPS);

        // Pitch = -45° looks upward 45° while facing North.
        let q_up = et_angles_to_bevy_quat(glam::Vec3::new(-45.0, 90.0, 0.0));
        let fwd_up = q_up * BevyVec3::NEG_Z;
        let expected = BevyVec3::new(
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            -std::f32::consts::FRAC_1_SQRT_2,
        );
        assert!((fwd_up - expected).length() < EPS);

        // Pitch = +45° looks downward 45° while facing East.
        let q_down = et_angles_to_bevy_quat(glam::Vec3::new(45.0, 0.0, 0.0));
        let fwd_down = q_down * BevyVec3::NEG_Z;
        let expected_down = BevyVec3::new(
            std::f32::consts::FRAC_1_SQRT_2,
            -std::f32::consts::FRAC_1_SQRT_2,
            0.0,
        );
        assert!((fwd_down - expected_down).length() < EPS);
    }
}
