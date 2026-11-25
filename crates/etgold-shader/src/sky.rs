//! CPU reference math for Wolfenstein: Enemy Territory skies (ET:Legacy `tr_sky.c`).
//!
//! All vectors are in native id Tech 3 **Z-up** space. The renderer's `q3_sky.wgsl` mirrors
//! these functions per fragment so the sky can be drawn analytically from the view direction:
//! - [`skybox_uv`]: which `skyParms` farbox image (`_rt`, `_bk`, `_lf`, `_ft`, `_up`, `_dn`) and
//!   texel a direction hits (`MakeSkyVec` / `sky_texorder` inverted).
//! - [`cloud_tex_coord`]: the curved cloud-layer texture coordinates of `R_InitSkyTexCoords`
//!   (a sphere of radius `4096 + cloudHeight` centred `4096` units below the viewer), to which
//!   the sky shader's stage `tcMod`s (`scale`, `scroll`, `transform`) are then applied.
//! - [`sky_fog_factor`]: `skyfogvars` exponential fog over ET's 5-unit fogged sky box.

use glam::{Vec2, Vec3};

/// Farbox / nearbox image suffixes in ET:Legacy `ParseSkyParms` order.
pub const SKYBOX_SUFFIXES: [&str; 6] = ["rt", "bk", "lf", "ft", "up", "dn"];

/// ET `sky_texorder`: image index (into [`SKYBOX_SUFFIXES`]) drawn on `MakeSkyVec` side `i`.
pub const SKY_SIDE_IMAGE: [usize; 6] = [0, 2, 1, 3, 4, 5];

/// Radius of the planet sphere used for the cloud dome (`radiusWorld` in `R_InitSkyTexCoords`).
pub const SKY_CLOUD_RADIUS: f32 = 4096.0;

/// Size of ET's sky box while `skyfogvars` is active (`R_SetFog(FOG_SKY, 0, 5, ...)`).
pub const SKY_FOG_BOX_SIZE: f32 = 5.0;

/// Default `skyParms` cloud height when `-` is given.
pub const DEFAULT_CLOUD_HEIGHT: f32 = 128.0;

/// Returns the six farbox image base paths (`<base>_rt` ... `<base>_dn`, without extension) in
/// [`SKYBOX_SUFFIXES`] order.
#[must_use]
pub fn skybox_face_paths(base: &str) -> [String; 6] {
    let base = base.trim().trim_end_matches('/');
    SKYBOX_SUFFIXES.map(|suffix| format!("{base}_{suffix}"))
}

/// Maps a Z-up view direction to its `MakeSkyVec` sky box side (`0..6`) and the side-local
/// `(s, t)` coordinates in `[-1, 1]`.
///
/// Side axes (ET `st_to_vec`): `0` = `+X`, `1` = `-X`, `2` = `+Y`, `3` = `-Y`, `4` = up (`+Z`),
/// `5` = down (`-Z`). Returns side `4` with `(0, 0)` for a zero vector.
#[must_use]
pub fn sky_side_and_st(dir: Vec3) -> (usize, Vec2) {
    let a = dir.abs();
    if a.x >= a.y && a.x >= a.z && a.x > 0.0 {
        if dir.x > 0.0 {
            (0, Vec2::new(-dir.y / a.x, dir.z / a.x))
        } else {
            (1, Vec2::new(dir.y / a.x, dir.z / a.x))
        }
    } else if a.y >= a.z && a.y > 0.0 {
        if dir.y > 0.0 {
            (2, Vec2::new(dir.x / a.y, dir.z / a.y))
        } else {
            (3, Vec2::new(-dir.x / a.y, dir.z / a.y))
        }
    } else if dir.z < 0.0 {
        (5, Vec2::new(-dir.y / a.z, dir.x / a.z))
    } else if a.z > 0.0 {
        (4, Vec2::new(-dir.y / a.z, -dir.x / a.z))
    } else {
        (4, Vec2::ZERO)
    }
}

/// Maps a Z-up view direction to `(image_index, uv)`: the [`SKYBOX_SUFFIXES`] image of the
/// farbox it hits and the texel coordinates in `[0, 1]` (row 0 = top of the image), exactly as
/// ET's `DrawSkyBox` texture coordinates (`s = (s + 1) / 2`, `t = 1 - (t + 1) / 2`).
#[must_use]
pub fn skybox_uv(dir: Vec3) -> (usize, Vec2) {
    let (side, st) = sky_side_and_st(dir);
    let u = ((st.x + 1.0) * 0.5).clamp(0.0, 1.0);
    let v = (1.0 - (st.y + 1.0) * 0.5).clamp(0.0, 1.0);
    (SKY_SIDE_IMAGE[side], Vec2::new(u, v))
}

/// Position of farbox image `image_index` inside a 3×2 atlas (`(column, row)`).
#[must_use]
pub const fn skybox_atlas_cell(image_index: usize) -> (u32, u32) {
    ((image_index % 3) as u32, (image_index / 3 % 2) as u32)
}

/// Converts a per-face `uv` into 3×2 atlas coordinates, insetting by `inset` (in face UV
/// units, e.g. half a texel) to avoid bilinear bleeding between faces.
#[must_use]
pub fn skybox_atlas_uv(image_index: usize, uv: Vec2, inset: f32) -> Vec2 {
    let inset = inset.clamp(0.0, 0.5);
    let uv = uv.clamp(Vec2::splat(inset), Vec2::splat(1.0 - inset));
    let (col, row) = skybox_atlas_cell(image_index);
    Vec2::new((col as f32 + uv.x) / 3.0, (row as f32 + uv.y) / 2.0)
}

/// ET:Legacy `R_InitSkyTexCoords`: base cloud-layer texture coordinates for a Z-up view
/// direction and `skyParms` cloud height (before the stage's `tcMod`s).
///
/// The direction need not be normalized. Returns `(acos(v.x), acos(v.y))` of the normalized
/// cloud-sphere intersection, so the zenith maps to `(π/2, π/2)`.
#[must_use]
pub fn cloud_tex_coord(dir: Vec3, cloud_height: f32) -> Vec2 {
    let r = SKY_CLOUD_RADIUS;
    let h = if cloud_height > 0.0 {
        cloud_height
    } else {
        DEFAULT_CLOUD_HEIGHT
    };
    let dd = dir.length_squared();
    if dd <= f32::EPSILON {
        return Vec2::splat(std::f32::consts::FRAC_PI_2);
    }
    let disc = dir.z * dir.z * r * r + dd * (2.0 * r * h + h * h);
    let p = (-2.0 * dir.z * r + 2.0 * disc.max(0.0).sqrt()) / (2.0 * dd);
    let v = (dir * p + Vec3::new(0.0, 0.0, r)).normalize_or_zero();
    Vec2::new(v.x.clamp(-1.0, 1.0).acos(), v.y.clamp(-1.0, 1.0).acos())
}

/// Returns `true` if ET draws cloud layers in direction `dir` (every side but the bottom).
#[must_use]
pub fn cloud_layer_covers(dir: Vec3) -> bool {
    sky_side_and_st(dir).0 != 5
}

/// `skyfogvars` blend factor towards the fog colour for a view direction: `GL_EXP` fog
/// (`1 - e^(-density * z)`) evaluated over ET's 5-unit fogged sky box.
#[must_use]
pub fn sky_fog_factor(dir: Vec3, density: f32) -> f32 {
    let a = dir.abs();
    let major = a.x.max(a.y).max(a.z);
    if major <= f32::EPSILON || density <= 0.0 {
        return 0.0;
    }
    let z = SKY_FOG_BOX_SIZE * dir.length() / major;
    (1.0 - (-density.min(1.0) * z).exp()).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::FRAC_PI_2;

    #[test]
    fn skybox_face_paths_use_et_suffix_order() {
        let paths = skybox_face_paths("textures/skies_sd/wurzburg_env/sky");
        assert_eq!(paths[0], "textures/skies_sd/wurzburg_env/sky_rt");
        assert_eq!(paths[1], "textures/skies_sd/wurzburg_env/sky_bk");
        assert_eq!(paths[4], "textures/skies_sd/wurzburg_env/sky_up");
        assert_eq!(paths[5], "textures/skies_sd/wurzburg_env/sky_dn");
    }

    #[test]
    fn skybox_lookup_inverts_make_sky_vec() {
        // Straight axes hit the centre of their face.
        let cases = [
            (Vec3::X, 0),
            (Vec3::NEG_X, 2),
            (Vec3::Y, 1),
            (Vec3::NEG_Y, 3),
            (Vec3::Z, 4),
            (Vec3::NEG_Z, 5),
        ];
        for (dir, image) in cases {
            let (idx, uv) = skybox_uv(dir);
            assert_eq!(idx, image, "dir {dir:?}");
            assert!((uv - Vec2::splat(0.5)).length() < 1e-6);
        }
        // +X side: looking slightly up hits the upper half (smaller v), slightly towards -Y
        // moves right (larger u, since s = -y).
        let (idx, uv) = skybox_uv(Vec3::new(1.0, -0.5, 0.5));
        assert_eq!(idx, 0);
        assert!((uv - Vec2::new(0.75, 0.25)).length() < 1e-6);
        // Edge continuity: the +X / +Y edge maps to the right edge of `rt` and left edge of `bk`.
        let (a, uva) = skybox_uv(Vec3::new(1.0, 0.999, 0.0));
        let (b, uvb) = skybox_uv(Vec3::new(0.999, 1.0, 0.0));
        assert_eq!((a, b), (0, 1));
        assert!(uva.x < 0.01 && uvb.x > 0.99);
    }

    #[test]
    fn skybox_atlas_places_faces_in_3x2_grid_with_inset() {
        assert_eq!(skybox_atlas_cell(0), (0, 0));
        assert_eq!(skybox_atlas_cell(4), (1, 1));
        let uv = skybox_atlas_uv(5, Vec2::ONE, 0.01);
        assert!((uv - Vec2::new(2.99 / 3.0, 1.99 / 2.0)).length() < 1e-6);
    }

    #[test]
    fn cloud_tex_coords_match_r_init_sky_tex_coords() {
        // Zenith maps to (π/2, π/2) for any cloud height.
        let z = cloud_tex_coord(Vec3::Z, 512.0);
        assert!((z - Vec2::splat(FRAC_PI_2)).length() < 1e-5);

        // Horizon: intersection at sqrt(2Rh + h²) along +X, `R` up, on a sphere of radius R + h.
        let h = 512.0;
        let p = (2.0 * SKY_CLOUD_RADIUS * h + h * h).sqrt();
        let expected = (p / (SKY_CLOUD_RADIUS + h)).acos();
        let tc = cloud_tex_coord(Vec3::new(10.0, 0.0, 0.0), h);
        assert!((tc.x - expected).abs() < 1e-4, "{tc:?} vs {expected}");
        assert!((tc.y - FRAC_PI_2).abs() < 1e-5);

        // Direction length does not matter; lower clouds curve more towards the horizon.
        let a = cloud_tex_coord(Vec3::new(1.0, 0.3, 0.2), 200.0);
        let b = cloud_tex_coord(Vec3::new(5.0, 1.5, 1.0), 200.0);
        assert!((a - b).length() < 1e-5);
        let low = cloud_tex_coord(Vec3::X, 128.0).x;
        let high = cloud_tex_coord(Vec3::X, 1024.0).x;
        assert!(low > high);

        // The stock horizon mask (`tcMod scale 0.956`, `transform ... -1 -1`) centres on 0.5.
        let masked = z * 0.956 - Vec2::ONE;
        assert!((masked - Vec2::splat(0.5017)).length() < 1e-3);
        assert!(cloud_layer_covers(Vec3::X) && !cloud_layer_covers(Vec3::NEG_Z));
    }

    #[test]
    fn cloud_scroll_drifts_linearly_with_time() {
        // `tcMod scale 5 5` + `tcMod scroll 0.0015 -0.003` (goldrush clouds) after 100 s.
        let base = cloud_tex_coord(Vec3::new(0.3, 0.2, 1.0), 512.0);
        let at = |t: f32| base * 5.0 + Vec2::new(0.0015, -0.003) * t;
        let drift = at(100.0) - at(0.0);
        assert!((drift - Vec2::new(0.15, -0.3)).length() < 1e-5);
    }

    #[test]
    fn sky_fog_factor_is_exponential_over_the_fog_box() {
        assert_eq!(sky_fog_factor(Vec3::Z, 0.0), 0.0);
        let zenith = sky_fog_factor(Vec3::Z, 0.2);
        assert!((zenith - (1.0 - (-1.0_f32).exp())).abs() < 1e-5);
        // Box corners are farther away and therefore foggier.
        assert!(sky_fog_factor(Vec3::new(1.0, 1.0, 1.0), 0.2) > zenith);
        assert!(sky_fog_factor(Vec3::X, 1.0) > 0.99);
    }
}
