use std::collections::HashMap;

use bevy::prelude::*;

/// Strict per-map vertex budget cap for adaptive visual-only water mesh subdivision.
pub const MAX_ADAPTIVE_WATER_VERTICES: usize = 65_536;

/// Minimum `|normal.y|` in Bevy Y-up space for a water triangle/vertex to be treated as horizontal
/// (skips vertical and steeply angled waterfalls).
pub(super) const WATER_HORIZONTAL_NORMAL_Y_MIN: f32 = 0.85;

/// Maximum per-triangle uniform subdivision factor (caps any single giant ocean triangle from
/// consuming the entire map budget).
const MAX_TRIANGLE_SUBDIV_LEVEL: usize = 16;

/// Mutable view of a water mesh batch's geometry buffers for visual-only subdivision.
pub struct WaterSubdivGeometry<'a> {
    pub positions: &'a mut Vec<[f32; 3]>,
    pub normals: &'a mut Vec<[f32; 3]>,
    pub uv0s: &'a mut Vec<[f32; 2]>,
    pub uv1s: &'a mut Vec<[f32; 2]>,
    pub colors: &'a mut Vec<[f32; 4]>,
    pub tangents: &'a mut Vec<[f32; 4]>,
    pub indices: &'a mut Vec<u32>,
}

/// Target sub-triangle edge length (Quake units) for a `r_expWaterTessellation` tier.
#[must_use]
const fn water_tessellation_target_edge(tier: u8) -> Option<f32> {
    match tier {
        0 => None,
        1 => Some(56.0),
        _ => Some(28.0),
    }
}

/// Smooth Hermite interpolation in `[0.0, 1.0]`.
#[inline]
#[must_use]
pub(super) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() <= 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Returns `true` if the triangle `(p0, p1, p2)` with vertex normals `(n0, n1, n2)` in Bevy Y-up
/// space is horizontal (`|normal.y| > WATER_HORIZONTAL_NORMAL_Y_MIN`).
#[inline]
#[must_use]
pub(super) fn is_horizontal_water_triangle(
    p0: Vec3,
    p1: Vec3,
    p2: Vec3,
    n0: Vec3,
    n1: Vec3,
    n2: Vec3,
) -> bool {
    let geom_n = (p1 - p0).cross(p2 - p0);
    let geom_len_sq = geom_n.length_squared();
    if geom_len_sq <= 1e-6 || !geom_len_sq.is_finite() {
        return false;
    }
    if (geom_n.y.abs() / geom_len_sq.sqrt()) <= WATER_HORIZONTAL_NORMAL_Y_MIN {
        return false;
    }
    let avg_n = n0 + n1 + n2;
    let avg_len_sq = avg_n.length_squared();
    !(avg_len_sq > 1e-6 && (avg_n.y.abs() / avg_len_sq.sqrt()) <= WATER_HORIZONTAL_NORMAL_Y_MIN)
}

/// Maximum new vertices needed (before shared-edge deduplication) to uniformly subdivide one
/// triangle into `n * n` sub-triangles.
#[inline]
#[must_use]
const fn subdiv_new_vertex_upper_bound(n: usize) -> usize {
    (n + 1) * (n + 2) / 2 - 3
}

/// Subdivides horizontal (`|normal.y| > 0.85`) triangles of a water mesh batch into uniform
/// sub-triangles at map load, respecting the shared per-map `remaining_budget`.
///
/// Returns the exact number of newly added vertices (strictly `<=` initial `*remaining_budget`).
/// Vertical/angled waterfall triangles are preserved untouched.
pub fn subdivide_horizontal_water_mesh(
    geom: &mut WaterSubdivGeometry<'_>,
    tier: u8,
    remaining_budget: &mut usize,
) -> usize {
    let Some(target_edge) = water_tessellation_target_edge(tier) else {
        return 0;
    };
    if *remaining_budget < 3 || geom.indices.len() < 3 || geom.positions.is_empty() {
        return 0;
    }

    let orig_vert_count = geom.positions.len();
    let has_uv0 = geom.uv0s.len() == orig_vert_count;
    let has_uv1 = geom.uv1s.len() == orig_vert_count;
    let has_colors = geom.colors.len() == orig_vert_count;
    let has_tangents = geom.tangents.len() == orig_vert_count;
    if geom.normals.len() != orig_vert_count {
        return 0;
    }

    let old_indices = std::mem::take(geom.indices);
    let mut new_indices: Vec<u32> = Vec::with_capacity(old_indices.len());
    // Canonical shared-edge vertex cache: `(min_v, max_v, step_from_min, n) -> vertex_idx`.
    let mut edge_cache: HashMap<(u32, u32, usize, usize), u32> = HashMap::new();
    let mut added_total: usize = 0;

    for tri in old_indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0], tri[1], tri[2]);
        let (u0, u1, u2) = (i0 as usize, i1 as usize, i2 as usize);
        if u0 >= orig_vert_count || u1 >= orig_vert_count || u2 >= orig_vert_count {
            continue;
        }
        let p0 = Vec3::from_array(geom.positions[u0]);
        let p1 = Vec3::from_array(geom.positions[u1]);
        let p2 = Vec3::from_array(geom.positions[u2]);
        let n0 = Vec3::from_array(geom.normals[u0]);
        let n1 = Vec3::from_array(geom.normals[u1]);
        let n2 = Vec3::from_array(geom.normals[u2]);

        if !p0.is_finite()
            || !p1.is_finite()
            || !p2.is_finite()
            || !is_horizontal_water_triangle(p0, p1, p2, n0, n1, n2)
        {
            new_indices.extend_from_slice(&[i0, i1, i2]);
            continue;
        }

        let max_edge = (p1 - p0)
            .length()
            .max((p2 - p1).length())
            .max((p0 - p2).length());
        let mut n = ((max_edge / target_edge).ceil() as usize).clamp(1, MAX_TRIANGLE_SUBDIV_LEVEL);
        while n > 1 && subdiv_new_vertex_upper_bound(n) > *remaining_budget {
            n -= 1;
        }
        if n <= 1 {
            new_indices.extend_from_slice(&[i0, i1, i2]);
            continue;
        }

        let inv_n = 1.0 / (n as f32);
        let grid_verts = (n + 1) * (n + 2) / 2;
        let mut grid: Vec<u32> = Vec::with_capacity(grid_verts);
        let row_offset = |b: usize| -> usize { b * (n + 1) - (b * b.saturating_sub(1)) / 2 };

        let mut push_interp = |a: usize, b: usize| -> u32 {
            // Corners reuse the original vertices.
            if a == 0 && b == 0 {
                return i0;
            }
            if a == n && b == 0 {
                return i1;
            }
            if a == 0 && b == n {
                return i2;
            }

            // Boundary edges deduplicate across adjacent triangles with matching subdivision `n`.
            let edge_key = if b == 0 {
                let (lo, hi, step) = if i0 < i1 {
                    (i0, i1, a)
                } else {
                    (i1, i0, n - a)
                };
                Some((lo, hi, step, n))
            } else if a == 0 {
                let (lo, hi, step) = if i0 < i2 {
                    (i0, i2, b)
                } else {
                    (i2, i0, n - b)
                };
                Some((lo, hi, step, n))
            } else if a + b == n {
                let (lo, hi, step) = if i1 < i2 {
                    (i1, i2, b)
                } else {
                    (i2, i1, n - b)
                };
                Some((lo, hi, step, n))
            } else {
                None
            };

            if let Some(key) = edge_key
                && let Some(&existing) = edge_cache.get(&key)
            {
                return existing;
            }

            let w1 = a as f32 * inv_n;
            let w2 = b as f32 * inv_n;
            let w0 = (1.0 - w1 - w2).max(0.0);

            let pos = p0 * w0 + p1 * w1 + p2 * w2;
            let nrm = (n0 * w0 + n1 * w1 + n2 * w2).normalize_or(Vec3::Y);
            let idx = geom.positions.len() as u32;
            geom.positions.push(pos.to_array());
            geom.normals.push(nrm.to_array());
            if has_uv0 {
                let uv0 = Vec2::from_array(geom.uv0s[u0]) * w0
                    + Vec2::from_array(geom.uv0s[u1]) * w1
                    + Vec2::from_array(geom.uv0s[u2]) * w2;
                geom.uv0s.push(uv0.to_array());
            }
            if has_uv1 {
                let uv1 = Vec2::from_array(geom.uv1s[u0]) * w0
                    + Vec2::from_array(geom.uv1s[u1]) * w1
                    + Vec2::from_array(geom.uv1s[u2]) * w2;
                geom.uv1s.push(uv1.to_array());
            }
            if has_colors {
                let c0 = Vec4::from_array(geom.colors[u0]);
                let c1 = Vec4::from_array(geom.colors[u1]);
                let c2 = Vec4::from_array(geom.colors[u2]);
                geom.colors.push((c0 * w0 + c1 * w1 + c2 * w2).to_array());
            }
            if has_tangents {
                geom.tangents.push([0.0; 4]);
            }
            added_total += 1;
            *remaining_budget = remaining_budget.saturating_sub(1);
            if let Some(key) = edge_key {
                edge_cache.insert(key, idx);
            }
            idx
        };

        for b in 0..=n {
            for a in 0..=(n - b) {
                grid.push(push_interp(a, b));
            }
        }

        // Emit `n * n` sub-triangles preserving the original winding order.
        for b in 0..n {
            let r0 = row_offset(b);
            let r1 = row_offset(b + 1);
            let cols = n - b;
            for a in 0..cols {
                let v00 = grid[r0 + a];
                let v10 = grid[r0 + a + 1];
                let v01 = grid[r1 + a];
                new_indices.extend_from_slice(&[v00, v10, v01]);
                if a + 1 < cols {
                    let v11 = grid[r1 + a + 1];
                    new_indices.extend_from_slice(&[v10, v11, v01]);
                }
            }
        }
    }

    *geom.indices = new_indices;
    added_total
}
