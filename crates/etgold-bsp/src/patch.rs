//! Quadratic 3×3 biquadratic Bezier patch tessellation for IBSP v47 `FaceType::Patch` surfaces.

use glam::{Vec2, Vec3, Vec4};

use crate::error::BspError;
use crate::types::BspDrawVert;

/// Default subdivision level per 3×3 biquadratic Bezier sub-patch.
pub const DEFAULT_PATCH_SUBDIVISIONS: usize = 6;
/// Maximum control-point grid dimension along either axis (matching `etgold-physics` bounds).
pub const MAX_PATCH_DIM: usize = 65;
/// Maximum number of tessellated vertices permitted for a single Bezier patch.
pub const MAX_PATCH_TESSELLATED_VERTS: usize = 262_144;

/// A tessellated Bezier patch vertex with smooth normal, tangent, dual UVs, and RGBA8 color.
///
/// Coordinates and vectors remain in native id Tech 3 **Z-up `f32`** space.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TessellatedVertex {
    /// Vertex position in native Z-up coordinates.
    pub position: Vec3,
    /// Smooth unit surface normal in native Z-up coordinates.
    pub normal: Vec3,
    /// Orthonormal surface tangent (`xyz`) and bitangent handedness sign (`w` ∈ `{-1.0, +1.0}`).
    pub tangent: Vec4,
    /// Primary shader texture coordinates (`UV_0`).
    pub uv0: Vec2,
    /// Lightmap texture coordinates (`UV_1`).
    pub uv1: Vec2,
    /// Interpolated vertex RGBA8 color.
    pub color: [u8; 4],
}

/// Output triangle mesh produced by [`tessellate_patch`].
#[derive(Debug, Clone, PartialEq)]
pub struct TessellatedPatch {
    /// Welded grid of tessellated vertices.
    pub vertices: Vec<TessellatedVertex>,
    /// Counter-clockwise front-face triangle indices (`3 * 2 * quads`).
    pub indices: Vec<u32>,
    /// Number of vertices along the U (width) axis of the tessellated grid.
    pub grid_width: usize,
    /// Number of vertices along the V (height) axis of the tessellated grid.
    pub grid_height: usize,
}

/// Tessellate a Quake 3 / Wolfenstein: Enemy Territory biquadratic Bezier patch.
///
/// The control-point grid must satisfy:
/// - `width >= 3` and `height >= 3`,
/// - both `width` and `height` are odd (`width = 2 * patches_x + 1`, `height = 2 * patches_y + 1`),
/// - `verts.len() == width * height`,
/// - `subdivisions >= 1` (use [`DEFAULT_PATCH_SUBDIVISIONS`] = `6` by default).
///
/// Adjacent 3×3 sub-patches share boundary vertices seamlessly, producing:
/// - `grid_width = ((width - 1) / 2) * subdivisions + 1`
/// - `grid_height = ((height - 1) / 2) * subdivisions + 1`
/// - `vertices.len() == grid_width * grid_height`
/// - `indices.len() == (grid_width - 1) * (grid_height - 1) * 6`
pub fn tessellate_patch(
    verts: &[BspDrawVert],
    width: usize,
    height: usize,
    subdivisions: usize,
) -> Result<TessellatedPatch, BspError> {
    let (patches_x, patches_y) = validate_patch(verts, width, height, subdivisions)?;
    let u_levels = vec![subdivisions; patches_x];
    let v_levels = vec![subdivisions; patches_y];
    tessellate_with_levels(verts, width, &u_levels, &v_levels)
}

/// Curvature-adaptive variant of [`tessellate_patch`].
///
/// A column (row) of 3×3 sub-patches whose control points are a pure *translation* along U (V)
/// — every control row is linear in that direction (middle point = midpoint of its ends) and
/// all rows share the same end-to-end delta for position, UVs, normal and colour — describes an
/// extruded surface whose position, UVs, tangent frame, normal and colour are affine in that
/// parameter. Such columns (rows) are emitted with a single subdivision instead of
/// `subdivisions`: the rasterised surface and every interpolated attribute are identical, while
/// flat trim drops from `49` to `4` vertices per sub-patch and extruded arches from `49` to `14`.
/// Curved directions keep the full `subdivisions` level, and levels are shared across a whole
/// column / row so neighbouring sub-patches stay crack-free.
pub fn tessellate_patch_adaptive(
    verts: &[BspDrawVert],
    width: usize,
    height: usize,
    subdivisions: usize,
) -> Result<TessellatedPatch, BspError> {
    let (patches_x, patches_y) = validate_patch(verts, width, height, subdivisions)?;
    let (u_levels, v_levels) =
        adaptive_patch_levels(verts, width, patches_x, patches_y, subdivisions);
    tessellate_with_levels(verts, width, &u_levels, &v_levels)
}

/// Per-column (`U`) and per-row (`V`) subdivision levels chosen by [`tessellate_patch_adaptive`].
///
/// The control grid must already be validated (see [`tessellate_patch`]).
#[must_use]
pub fn adaptive_patch_levels(
    verts: &[BspDrawVert],
    width: usize,
    patches_x: usize,
    patches_y: usize,
    subdivisions: usize,
) -> (Vec<usize>, Vec<usize>) {
    let mut u_levels = vec![1_usize; patches_x];
    let mut v_levels = vec![1_usize; patches_y];
    for (py, v_level) in v_levels.iter_mut().enumerate() {
        for (px, u_level) in u_levels.iter_mut().enumerate() {
            let ctrl = sub_patch_ctrl(verts, width, px, py);
            if !is_translational(&ctrl, true) {
                *u_level = subdivisions;
            }
            if !is_translational(&ctrl, false) {
                *v_level = subdivisions;
            }
        }
    }
    (u_levels, v_levels)
}

/// Validates a control grid, returning `(patches_x, patches_y)`.
fn validate_patch(
    verts: &[BspDrawVert],
    width: usize,
    height: usize,
    subdivisions: usize,
) -> Result<(usize, usize), BspError> {
    if subdivisions == 0 {
        return Err(BspError::InvalidPatch {
            reason: "subdivisions must be at least 1".to_owned(),
        });
    }
    if width < 3 || height < 3 || width.is_multiple_of(2) || height.is_multiple_of(2) {
        return Err(BspError::InvalidPatch {
            reason: format!("patch dimensions must be odd and >= 3, got {width}x{height}"),
        });
    }
    if width > MAX_PATCH_DIM || height > MAX_PATCH_DIM {
        return Err(BspError::InvalidPatch {
            reason: format!(
                "patch dimensions {width}x{height} exceed maximum {MAX_PATCH_DIM}x{MAX_PATCH_DIM}"
            ),
        });
    }
    let expected_verts = width
        .checked_mul(height)
        .ok_or_else(|| BspError::InvalidPatch {
            reason: format!("patch dimensions overflow: {width}x{height}"),
        })?;
    if verts.len() != expected_verts {
        return Err(BspError::InvalidPatch {
            reason: format!(
                "expected {expected_verts} control points for {width}x{height} patch, got {}",
                verts.len()
            ),
        });
    }
    Ok(((width - 1) / 2, (height - 1) / 2))
}

/// Gathers the 3×3 control points (`[row][column]`) of sub-patch `(px, py)`.
fn sub_patch_ctrl(
    verts: &[BspDrawVert],
    width: usize,
    px: usize,
    py: usize,
) -> [[BspDrawVert; 3]; 3] {
    let base_row = py * 2;
    let base_col = px * 2;
    std::array::from_fn(|r| std::array::from_fn(|c| verts[(base_row + r) * width + base_col + c]))
}

/// Absolute tolerance for position / normal comparisons (Quake units / unit vectors).
const TRANSLATION_POS_EPSILON: f32 = 1e-3;
/// Absolute tolerance for texture / lightmap coordinate comparisons.
const TRANSLATION_UV_EPSILON: f32 = 1e-5;
/// Absolute tolerance for RGBA8 colour comparisons (`0..=255` scale).
const TRANSLATION_COLOR_EPSILON: f32 = 0.5;

/// Returns `true` when `ctrl` is a pure translation along U (`along_u`) or V.
fn is_translational(ctrl: &[[BspDrawVert; 3]; 3], along_u: bool) -> bool {
    let line = |k: usize| -> [BspDrawVert; 3] {
        if along_u {
            ctrl[k]
        } else {
            [ctrl[0][k], ctrl[1][k], ctrl[2][k]]
        }
    };
    let color = |v: &BspDrawVert| Vec4::from_array(v.color.map(f32::from));
    let first = line(0);
    let ref_pos = first[2].position - first[0].position;
    let ref_normal = first[2].normal - first[0].normal;
    let ref_uv0 = first[2].uv0 - first[0].uv0;
    let ref_uv1 = first[2].uv1 - first[0].uv1;
    let ref_color = color(&first[2]) - color(&first[0]);

    (0..3).all(|k| {
        let [a, m, b] = line(k);
        let vec3_ok = |x: Vec3, y: Vec3| x.abs_diff_eq(y, TRANSLATION_POS_EPSILON);
        let uv_ok = |x: Vec2, y: Vec2| x.abs_diff_eq(y, TRANSLATION_UV_EPSILON);
        let color_ok = |x: Vec4, y: Vec4| x.abs_diff_eq(y, TRANSLATION_COLOR_EPSILON);
        let (ca, cm, cb) = (color(&a), color(&m), color(&b));
        // Linear along the line: the middle control point is the midpoint of its ends.
        vec3_ok(m.position, (a.position + b.position) * 0.5)
            && vec3_ok(m.normal, (a.normal + b.normal) * 0.5)
            && uv_ok(m.uv0, (a.uv0 + b.uv0) * 0.5)
            && uv_ok(m.uv1, (a.uv1 + b.uv1) * 0.5)
            && color_ok(cm, (ca + cb) * 0.5)
            // Same end-to-end delta on every line: a translation, so the tangent frame and the
            // attribute slopes are constant along the line.
            && vec3_ok(b.position - a.position, ref_pos)
            && vec3_ok(b.normal - a.normal, ref_normal)
            && uv_ok(b.uv0 - a.uv0, ref_uv0)
            && uv_ok(b.uv1 - a.uv1, ref_uv1)
            && color_ok(cb - ca, ref_color)
    })
}

/// Tessellates with per-column (`u_levels[px]`) and per-row (`v_levels[py]`) subdivisions.
fn tessellate_with_levels(
    verts: &[BspDrawVert],
    width: usize,
    u_levels: &[usize],
    v_levels: &[usize],
) -> Result<TessellatedPatch, BspError> {
    let height = v_levels.len().saturating_mul(2).saturating_add(1);
    if width > MAX_PATCH_DIM || height > MAX_PATCH_DIM {
        return Err(BspError::InvalidPatch {
            reason: format!(
                "patch dimensions {width}x{height} exceed maximum {MAX_PATCH_DIM}x{MAX_PATCH_DIM}"
            ),
        });
    }
    let sum_levels = |levels: &[usize], axis: &str| {
        levels
            .iter()
            .try_fold(1_usize, |acc, &l| acc.checked_add(l))
            .ok_or_else(|| BspError::InvalidPatch {
                reason: format!("tessellated grid {axis} overflow"),
            })
    };
    let grid_width = sum_levels(u_levels, "width")?;
    let grid_height = sum_levels(v_levels, "height")?;

    let total_verts =
        grid_width
            .checked_mul(grid_height)
            .ok_or_else(|| BspError::InvalidPatch {
                reason: "tessellated vertex count overflow".to_owned(),
            })?;
    if total_verts > MAX_PATCH_TESSELLATED_VERTS {
        return Err(BspError::InvalidPatch {
            reason: format!(
                "patch vertex count {total_verts} exceeds max {MAX_PATCH_TESSELLATED_VERTS}"
            ),
        });
    }

    let quads_x = grid_width - 1;
    let quads_y = grid_height - 1;
    let index_count = quads_x
        .checked_mul(quads_y)
        .and_then(|q| q.checked_mul(6))
        .ok_or_else(|| BspError::InvalidPatch {
            reason: "tessellated index count overflow".to_owned(),
        })?;

    let mut vertices = vec![TessellatedVertex::default(); total_verts];

    let mut gy_base = 0_usize;
    for (py, &sub_y) in v_levels.iter().enumerate() {
        let inv_sub_y = 1.0_f32 / (sub_y as f32);
        let mut gx_base = 0_usize;
        for (px, &sub_x) in u_levels.iter().enumerate() {
            let inv_sub_x = 1.0_f32 / (sub_x as f32);

            // Gather the 3x3 control points for this biquadratic sub-patch.
            let ctrl = sub_patch_ctrl(verts, width, px, py);

            let step_y_start = if py == 0 { 0 } else { 1 };
            let step_x_start = if px == 0 { 0 } else { 1 };

            for sy in step_y_start..=sub_y {
                let v = (sy as f32) * inv_sub_y;
                let gy = gy_base + sy;
                let row_ctrl = blend_v_row(&ctrl, v);

                for sx in step_x_start..=sub_x {
                    let u = (sx as f32) * inv_sub_x;
                    let gx = gx_base + sx;

                    vertices[gy * grid_width + gx] = evaluate_u(&row_ctrl, u);
                }
            }
            gx_base += sub_x;
        }
        gy_base += sub_y;
    }

    let mut indices = Vec::with_capacity(index_count);

    for row in 0..quads_y {
        for col in 0..quads_x {
            let i00 = (row * grid_width + col) as u32;
            let i10 = (row * grid_width + col + 1) as u32;
            let i01 = ((row + 1) * grid_width + col) as u32;
            let i11 = ((row + 1) * grid_width + col + 1) as u32;

            // Right-handed CCW winding matching dP/du × dP/dv outward normal.
            indices.push(i00);
            indices.push(i10);
            indices.push(i11);

            indices.push(i00);
            indices.push(i11);
            indices.push(i01);
        }
    }

    Ok(TessellatedPatch {
        vertices,
        indices,
        grid_width,
        grid_height,
    })
}

/// Quadratic Bernstein basis functions `[B0(t), B1(t), B2(t)]`.
#[inline]
fn bernstein_quad(t: f32) -> [f32; 3] {
    let omt = 1.0 - t;
    [omt * omt, 2.0 * omt * t, t * t]
}

/// First derivatives of quadratic Bernstein basis functions `[B0'(t), B1'(t), B2'(t)]`.
#[inline]
fn bernstein_quad_deriv(t: f32) -> [f32; 3] {
    [-2.0 * (1.0 - t), 2.0 * (1.0 - 2.0 * t), 2.0 * t]
}

/// One column of a 3×3 control grid blended along V for a fixed `v` parameter.
#[derive(Clone, Copy)]
struct BlendedColumn {
    position: Vec3,
    dp_dv: Vec3,
    uv0: Vec2,
    duv0_dv: Vec2,
    uv1: Vec2,
    normal: Vec3,
    color: [f32; 4],
}

/// Blend the 3 rows of `ctrl` along V once per `sy`, producing 3 column control points for U.
#[inline]
fn blend_v_row(ctrl: &[[BspDrawVert; 3]; 3], v: f32) -> [BlendedColumn; 3] {
    let bv = bernstein_quad(v);
    let dbv = bernstein_quad_deriv(v);

    std::array::from_fn(|c| {
        let v0 = &ctrl[0][c];
        let v1 = &ctrl[1][c];
        let v2 = &ctrl[2][c];

        let position = v0.position * bv[0] + v1.position * bv[1] + v2.position * bv[2];
        let dp_dv = v0.position * dbv[0] + v1.position * dbv[1] + v2.position * dbv[2];
        let uv0 = v0.uv0 * bv[0] + v1.uv0 * bv[1] + v2.uv0 * bv[2];
        let duv0_dv = v0.uv0 * dbv[0] + v1.uv0 * dbv[1] + v2.uv0 * dbv[2];
        let uv1 = v0.uv1 * bv[0] + v1.uv1 * bv[1] + v2.uv1 * bv[2];
        let normal = v0.normal * bv[0] + v1.normal * bv[1] + v2.normal * bv[2];
        let color = std::array::from_fn(|ch| {
            f32::from(v0.color[ch]) * bv[0]
                + f32::from(v1.color[ch]) * bv[1]
                + f32::from(v2.color[ch]) * bv[2]
        });

        BlendedColumn {
            position,
            dp_dv,
            uv0,
            duv0_dv,
            uv1,
            normal,
            color,
        }
    })
}

/// Evaluate position, derivatives, smooth normal, UV-aligned tangent, UVs, and color from
/// V-blended column control points at parameter `u`.
#[inline]
fn evaluate_u(row_ctrl: &[BlendedColumn; 3], u: f32) -> TessellatedVertex {
    let bu = bernstein_quad(u);
    let dbu = bernstein_quad_deriv(u);

    let c0 = &row_ctrl[0];
    let c1 = &row_ctrl[1];
    let c2 = &row_ctrl[2];

    let position = c0.position * bu[0] + c1.position * bu[1] + c2.position * bu[2];
    let dp_du = c0.position * dbu[0] + c1.position * dbu[1] + c2.position * dbu[2];
    let dp_dv = c0.dp_dv * bu[0] + c1.dp_dv * bu[1] + c2.dp_dv * bu[2];

    let uv0 = c0.uv0 * bu[0] + c1.uv0 * bu[1] + c2.uv0 * bu[2];
    let duv0_du = c0.uv0 * dbu[0] + c1.uv0 * dbu[1] + c2.uv0 * dbu[2];
    let duv0_dv = c0.duv0_dv * bu[0] + c1.duv0_dv * bu[1] + c2.duv0_dv * bu[2];

    let uv1 = c0.uv1 * bu[0] + c1.uv1 * bu[1] + c2.uv1 * bu[2];
    let n_ctrl = c0.normal * bu[0] + c1.normal * bu[1] + c2.normal * bu[2];

    let color_f = [
        c0.color[0] * bu[0] + c1.color[0] * bu[1] + c2.color[0] * bu[2],
        c0.color[1] * bu[0] + c1.color[1] * bu[1] + c2.color[1] * bu[2],
        c0.color[2] * bu[0] + c1.color[2] * bu[1] + c2.color[2] * bu[2],
        c0.color[3] * bu[0] + c1.color[3] * bu[1] + c2.color[3] * bu[2],
    ];

    // Prefer analytical geometric normal dP/du × dP/dv; fall back to interpolated control normal
    // at degenerate poles (e.g. collapsed dome apexes) so normals remain unit-length and smooth.
    let n_geom = dp_du.cross(dp_dv);
    let normal = if n_geom.length_squared() > 1e-10 {
        n_geom.normalize()
    } else if n_ctrl.length_squared() > 1e-10 {
        n_ctrl.normalize()
    } else {
        Vec3::Z
    };

    // Compute UV-aligned tangent and bitangent handedness from parametric derivatives.
    let det = duv0_du.x * duv0_dv.y - duv0_dv.x * duv0_du.y;
    let (raw_t, raw_b) = if det.abs() > 1e-10 {
        let inv_det = 1.0 / det;
        (
            (dp_du * duv0_dv.y - dp_dv * duv0_du.y) * inv_det,
            (dp_dv * duv0_du.x - dp_du * duv0_dv.x) * inv_det,
        )
    } else {
        (dp_du, dp_dv)
    };

    let t_ortho = raw_t - normal * normal.dot(raw_t);
    let t_dir = if t_ortho.length_squared() > 1e-10 {
        t_ortho.normalize()
    } else {
        let ref_axis = if normal.z.abs() < 0.9 {
            Vec3::Z
        } else {
            Vec3::X
        };
        ref_axis.cross(normal).normalize()
    };

    let handedness = if normal.cross(t_dir).dot(raw_b) < 0.0 {
        -1.0
    } else {
        1.0
    };

    let color = [
        color_f[0].round().clamp(0.0, 255.0) as u8,
        color_f[1].round().clamp(0.0, 255.0) as u8,
        color_f[2].round().clamp(0.0, 255.0) as u8,
        color_f[3].round().clamp(0.0, 255.0) as u8,
    ];

    TessellatedVertex {
        position,
        normal,
        tangent: Vec4::new(t_dir.x, t_dir.y, t_dir.z, handedness),
        uv0,
        uv1,
        color,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vert(p: [f32; 3], uv: [f32; 2]) -> BspDrawVert {
        BspDrawVert {
            position: Vec3::from_array(p),
            uv0: Vec2::from_array(uv),
            uv1: Vec2::from_array(uv) * 0.25,
            normal: Vec3::Z,
            color: [255, 255, 255, 255],
        }
    }

    /// 3×3 grid; `bulge_u` lifts the middle column so the patch curves along U only.
    fn grid(bulge_u: f32) -> Vec<BspDrawVert> {
        let mut verts = Vec::with_capacity(9);
        for r in 0..3 {
            for c in 0..3 {
                let z = if c == 1 { bulge_u } else { 0.0 };
                verts.push(vert(
                    [c as f32 * 32.0, r as f32 * 32.0, z],
                    [c as f32 * 0.5, r as f32 * 0.5],
                ));
            }
        }
        verts
    }

    #[test]
    fn adaptive_tessellation_collapses_flat_patches_to_one_quad() {
        let flat = grid(0.0);
        let full = tessellate_patch(&flat, 3, 3, DEFAULT_PATCH_SUBDIVISIONS).unwrap();
        assert_eq!(full.vertices.len(), 49);
        let adaptive = tessellate_patch_adaptive(&flat, 3, 3, DEFAULT_PATCH_SUBDIVISIONS).unwrap();
        assert_eq!((adaptive.grid_width, adaptive.grid_height), (2, 2));
        assert_eq!(adaptive.vertices.len(), 4);
        assert_eq!(adaptive.indices.len(), 6);
        // Corners are bit-identical to the full-resolution grid corners.
        assert_eq!(adaptive.vertices[0], full.vertices[0]);
        assert_eq!(adaptive.vertices[3], full.vertices[48]);
    }

    #[test]
    fn adaptive_tessellation_keeps_curved_direction_and_matches_full_grid() {
        let arch = grid(8.0);
        let full = tessellate_patch(&arch, 3, 3, DEFAULT_PATCH_SUBDIVISIONS).unwrap();
        let adaptive = tessellate_patch_adaptive(&arch, 3, 3, DEFAULT_PATCH_SUBDIVISIONS).unwrap();
        // Curved along U (7 columns), extruded along V (2 rows).
        assert_eq!((adaptive.grid_width, adaptive.grid_height), (7, 2));
        // Each adaptive row equals the first / last row of the full grid exactly.
        for col in 0..7 {
            assert_eq!(adaptive.vertices[col], full.vertices[col]);
            assert_eq!(adaptive.vertices[7 + col], full.vertices[6 * 7 + col]);
        }
        // A fully curved (bowl) patch keeps the full level in both directions.
        let mut bowl = grid(8.0);
        bowl[3].position.z = 8.0;
        bowl[5].position.z = 8.0;
        bowl[4].position.z = 16.0;
        let bowl = tessellate_patch_adaptive(&bowl, 3, 3, DEFAULT_PATCH_SUBDIVISIONS).unwrap();
        assert_eq!(bowl.vertices.len(), 49);
    }

    #[test]
    fn adaptive_levels_are_shared_across_sub_patch_columns() {
        // 5×3 control grid = two sub-patches side by side; only the left one is curved along V.
        let mut verts = Vec::with_capacity(15);
        for r in 0..3 {
            for c in 0..5 {
                let z = if r == 1 && c < 2 { 6.0 } else { 0.0 };
                verts.push(vert(
                    [c as f32 * 32.0, r as f32 * 32.0, z],
                    [c as f32 * 0.25, r as f32 * 0.5],
                ));
            }
        }
        let (u_levels, v_levels) = adaptive_patch_levels(&verts, 5, 2, 1, 6);
        // The shared V level follows the curved left sub-patch (crack-free shared edge).
        assert_eq!(v_levels, vec![6]);
        assert_eq!(u_levels.len(), 2);
        let patch = tessellate_patch_adaptive(&verts, 5, 3, 6).unwrap();
        assert_eq!(
            patch.grid_width,
            u_levels.iter().sum::<usize>() + 1,
            "grid width follows per-column levels"
        );
        assert_eq!(patch.grid_height, 7);
    }

    #[test]
    fn oversized_patch_is_rejected_without_allocating() {
        let oversized_dim = tessellate_patch(&[], MAX_PATCH_DIM + 2, 3, DEFAULT_PATCH_SUBDIVISIONS);
        assert!(matches!(oversized_dim, Err(BspError::InvalidPatch { .. })));

        let small = grid(0.0);
        let oversized_verts = tessellate_patch(&small, 3, 3, 1_000);
        assert!(matches!(
            oversized_verts,
            Err(BspError::InvalidPatch { .. })
        ));
    }
}
