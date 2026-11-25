//! Quadratic 3×3 biquadratic Bezier patch tessellation for IBSP v47 `FaceType::Patch` surfaces.

use glam::{Vec2, Vec3, Vec4};

use crate::error::BspError;
use crate::types::BspDrawVert;

/// Default subdivision level per 3×3 biquadratic Bezier sub-patch.
pub const DEFAULT_PATCH_SUBDIVISIONS: usize = 6;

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

    let patches_x = (width - 1) / 2;
    let patches_y = (height - 1) / 2;

    let grid_width = patches_x
        .checked_mul(subdivisions)
        .and_then(|v| v.checked_add(1))
        .ok_or_else(|| BspError::InvalidPatch {
            reason: "tessellated grid width overflow".to_owned(),
        })?;
    let grid_height = patches_y
        .checked_mul(subdivisions)
        .and_then(|v| v.checked_add(1))
        .ok_or_else(|| BspError::InvalidPatch {
            reason: "tessellated grid height overflow".to_owned(),
        })?;

    let total_verts =
        grid_width
            .checked_mul(grid_height)
            .ok_or_else(|| BspError::InvalidPatch {
                reason: "tessellated vertex count overflow".to_owned(),
            })?;
    if total_verts > u32::MAX as usize {
        return Err(BspError::InvalidPatch {
            reason: format!("tessellated vertex count {total_verts} exceeds u32::MAX"),
        });
    }

    let mut vertices = vec![TessellatedVertex::default(); total_verts];
    let inv_sub = 1.0_f32 / (subdivisions as f32);

    for py in 0..patches_y {
        let base_row = py * 2;
        for px in 0..patches_x {
            let base_col = px * 2;

            // Gather the 3x3 control points for this biquadratic sub-patch.
            let mut ctrl = [[verts[0]; 3]; 3];
            for (r, row_arr) in ctrl.iter_mut().enumerate() {
                for (c, slot) in row_arr.iter_mut().enumerate() {
                    *slot = verts[(base_row + r) * width + (base_col + c)];
                }
            }

            let step_y_start = if py == 0 { 0 } else { 1 };
            let step_x_start = if px == 0 { 0 } else { 1 };

            for sy in step_y_start..=subdivisions {
                let v = (sy as f32) * inv_sub;
                let gy = py * subdivisions + sy;
                let row_ctrl = blend_v_row(&ctrl, v);

                for sx in step_x_start..=subdivisions {
                    let u = (sx as f32) * inv_sub;
                    let gx = px * subdivisions + sx;

                    vertices[gy * grid_width + gx] = evaluate_u(&row_ctrl, u);
                }
            }
        }
    }

    let quads_x = grid_width - 1;
    let quads_y = grid_height - 1;
    let mut indices = Vec::with_capacity(quads_x * quads_y * 6);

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
