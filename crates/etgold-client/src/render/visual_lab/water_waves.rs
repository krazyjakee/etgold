//! Visual Lab water mesh subdivision & vertex-animated surface waves (`#308`).
//!
//! - **Visual-Only Subdivision (`r_expWaterTessellation`):** At map load, large horizontal
//!   (`|normal.y| > 0.85` in Bevy Y-up) BSP water triangles (`is_water`) are uniformly subdivided
//!   into sub-triangles within a strict per-map budget ([`MAX_ADAPTIVE_WATER_VERTICES`]). Vertical
//!   and angled waterfalls are skipped, and `etgold-physics::ClipMap` collision volumes are never
//!   modified.
//! - **Vertex Surface Waves (`r_expWaterWaves`):** Visible, in-range horizontal water meshes are
//!   displaced with smooth multi-octave Gerstner/sinusoidal surface waves and synchronized
//!   analytical vertex normals. Boundary edges are pinned (`0.0`) and small indoor pools/troughs
//!   are attenuated so water never clips through pool rims, docks, or floors. Toggling off,
//!   setting `r_waterQuality 0`, or switching to `VisualPreset::Classic` restores exact rest
//!   positions and normals bit-for-bit.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use bevy::camera::primitives::Aabb;
use bevy::mesh::VertexAttributeValues;
use bevy::prelude::*;

use super::{CachedEffectiveVisualLab, VisualLabConfig};
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::presets::RenderSettings;

/// Strict per-map vertex budget cap for adaptive visual-only water mesh subdivision (`#308`).
pub const MAX_ADAPTIVE_WATER_VERTICES: usize = 65_536;

/// Minimum `|normal.y|` in Bevy Y-up space for a water triangle/vertex to be treated as horizontal
/// (skips vertical and steeply angled waterfalls).
pub const WATER_HORIZONTAL_NORMAL_Y_MIN: f32 = 0.85;

/// Conservative per-axis displacement bound (Quake units) used to pad water wave batch bounds
/// (inserted alongside `NoAutoAabb`).
pub const WATER_WAVES_MAX_OFFSET: f32 = 5.0;

/// Water batches farther than this from every active camera (Quake units) skip per-frame wave
/// vertex updates.
pub const WATER_WAVES_MAX_DISTANCE: f32 = 3072.0;

/// Minimum time step between CPU wave mesh uploads for near water batches (~60 Hz, `#350`).
const WATER_WAVES_NEAR_UPDATE_INTERVAL: f32 = 1.0 / 60.0;

/// Minimum time step between CPU wave mesh uploads for distant water batches (~30 Hz, `#350`).
const WATER_WAVES_FAR_UPDATE_INTERVAL: f32 = 1.0 / 30.0;

/// Distance threshold (Quake units) beyond which wave updates drop from 60 Hz to 30 Hz.
const WATER_WAVES_FAR_DISTANCE: f32 = 1024.0;

/// Minimum squared vertex displacement delta (Quake units^2) required before calling
/// `Assets<Mesh>::get_mut` and triggering a GPU vertex/index re-upload (`#350`).
const WATER_WAVES_MIN_DELTA_SQ: f32 = 1e-6;

/// Distance inward from a water mesh boundary edge (Quake units) over which wave amplitude ramps
/// smoothly from `0.0` (pinned edge) to `1.0` (open water).
const SHORE_DAMP_DISTANCE: f32 = 48.0;

/// Maximum per-triangle uniform subdivision factor (caps any single giant ocean triangle from
/// consuming the entire map budget).
const MAX_TRIANGLE_SUBDIV_LEVEL: usize = 16;

/// Mutable view of a water mesh batch's geometry buffers for visual-only subdivision (`#308`).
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
pub const fn water_tessellation_target_edge(tier: u8) -> Option<f32> {
    match tier {
        0 => None,
        1 => Some(56.0),
        _ => Some(28.0),
    }
}

/// Smooth Hermite interpolation in `[0.0, 1.0]`.
#[inline]
#[must_use]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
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
fn is_horizontal_water_triangle(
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
/// sub-triangles at map load (`#308`), respecting the shared per-map `remaining_budget`.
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

/// Rest-pose vertex buffer and edge/basin damping weights attached to horizontal `is_water` world
/// batches for Visual Lab vertex-animated surface waves (`#308`).
#[derive(Component, Debug, Clone)]
pub struct VisualLabWaterWaves {
    /// Undeformed Bevy Y-up vertex positions.
    pub rest_positions: Vec<[f32; 3]>,
    /// Undeformed Bevy Y-up vertex normals.
    pub rest_normals: Vec<[f32; 3]>,
    /// Per-vertex wave amplitude scale in `[0.0, 1.0]` (`0.0` at mesh boundary edges, vertical
    /// waterfall vertices, and attenuated on small indoor pools/troughs).
    pub edge_damping: Vec<f32>,
    /// Whether the mesh currently holds displaced wave vertices/normals.
    pub displaced: bool,
    /// Elapsed simulation time of the last GPU mesh upload (`f64::NEG_INFINITY` when unuploaded).
    pub last_update_time: f64,
    /// Mesh-space rest bounds `(min, max)`.
    pub rest_bounds: (Vec3, Vec3),
}

impl VisualLabWaterWaves {
    /// Captures rest geometry and computes per-vertex shoreline/boundary & small-pool damping
    /// weights for a water batch. Returns `None` if the batch has no horizontal water triangles
    /// (e.g., a pure vertical/angled waterfall) or if all vertices are pinned
    /// (`edge_damping <= 1e-4`, such as unsubdivided water quads and tiny indoor troughs, `#350`).
    #[must_use]
    pub fn from_geometry(
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
        indices: &[u32],
    ) -> Option<Self> {
        let count = positions.len();
        if count == 0 || normals.len() != count || indices.len() < 3 {
            return None;
        }

        // Quantize positions to 1/4 Quake unit so vertices split by UV/lightmap seams along an
        // interior shared edge are still recognized as shared.
        let mut q_map: HashMap<[i32; 3], usize> = HashMap::with_capacity(count);
        let mut vert_to_q: Vec<usize> = Vec::with_capacity(count);
        let mut q_positions: Vec<Vec3> = Vec::new();
        for p in positions {
            let v = Vec3::from_array(*p);
            let key = if v.is_finite() {
                [
                    (v.x * 4.0).round() as i32,
                    (v.y * 4.0).round() as i32,
                    (v.z * 4.0).round() as i32,
                ]
            } else {
                [0, 0, 0]
            };
            let qid = *q_map.entry(key).or_insert_with(|| {
                let id = q_positions.len();
                q_positions.push(if v.is_finite() { v } else { Vec3::ZERO });
                id
            });
            vert_to_q.push(qid);
        }

        // Collect horizontal water triangles and undirected quantized edge incidence counts.
        let mut horiz_edges: HashMap<(usize, usize), u32> = HashMap::new();
        let mut q_adj: Vec<Vec<(usize, f32)>> = vec![Vec::new(); q_positions.len()];
        let mut horiz_vert_mask = vec![false; count];
        let mut horiz_tri_count = 0usize;
        let mut horiz_min = Vec3::splat(f32::INFINITY);
        let mut horiz_max = Vec3::splat(f32::NEG_INFINITY);

        for tri in indices.as_chunks::<3>().0 {
            let (u0, u1, u2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if u0 >= count || u1 >= count || u2 >= count {
                continue;
            }
            let p0 = Vec3::from_array(positions[u0]);
            let p1 = Vec3::from_array(positions[u1]);
            let p2 = Vec3::from_array(positions[u2]);
            let n0 = Vec3::from_array(normals[u0]);
            let n1 = Vec3::from_array(normals[u1]);
            let n2 = Vec3::from_array(normals[u2]);
            if !p0.is_finite()
                || !p1.is_finite()
                || !p2.is_finite()
                || !is_horizontal_water_triangle(p0, p1, p2, n0, n1, n2)
            {
                continue;
            }
            horiz_tri_count += 1;
            for &u in &[u0, u1, u2] {
                if normals[u][1].abs() > WATER_HORIZONTAL_NORMAL_Y_MIN {
                    horiz_vert_mask[u] = true;
                }
                let p = Vec3::from_array(positions[u]);
                horiz_min = horiz_min.min(p);
                horiz_max = horiz_max.max(p);
            }
            let q = [vert_to_q[u0], vert_to_q[u1], vert_to_q[u2]];
            for &(a, b) in &[(q[0], q[1]), (q[1], q[2]), (q[2], q[0])] {
                if a == b {
                    continue;
                }
                let key = if a < b { (a, b) } else { (b, a) };
                *horiz_edges.entry(key).or_insert(0) += 1;
                let len = (q_positions[a] - q_positions[b]).xz().length();
                q_adj[a].push((b, len));
                q_adj[b].push((a, len));
            }
        }

        if horiz_tri_count == 0 {
            return None;
        }

        // Small indoor pool / trough attenuation based on horizontal extent.
        let extent_x = (horiz_max.x - horiz_min.x).max(0.0);
        let extent_z = (horiz_max.z - horiz_min.z).max(0.0);
        let min_extent = extent_x.min(extent_z);
        let pool_scale = smoothstep(48.0, 224.0, min_extent);

        // Multi-source Dijkstra over the horizontal mesh graph from every boundary edge vertex
        // (quantized edges with incidence == 1) to compute distance inward from shorelines/rims.
        let mut q_dist: Vec<u32> = vec![u32::MAX; q_positions.len()];
        let mut heap: BinaryHeap<Reverse<(u32, usize)>> = BinaryHeap::new();
        for (&(a, b), &inc) in &horiz_edges {
            if inc == 1 {
                for v in [a, b] {
                    if q_dist[v] != 0 {
                        q_dist[v] = 0;
                        heap.push(Reverse((0, v)));
                    }
                }
            }
        }
        while let Some(Reverse((d, u))) = heap.pop() {
            if d > q_dist[u] {
                continue;
            }
            for &(v, edge_len) in &q_adj[u] {
                let step = (edge_len * 16.0).round().clamp(1.0, 1_000_000.0) as u32;
                let nd = d.saturating_add(step);
                if nd < q_dist[v] {
                    q_dist[v] = nd;
                    heap.push(Reverse((nd, v)));
                }
            }
        }

        let mut edge_damping = Vec::with_capacity(count);
        for (i, &is_horiz) in horiz_vert_mask.iter().enumerate() {
            if !is_horiz || normals[i][1].abs() <= WATER_HORIZONTAL_NORMAL_Y_MIN {
                edge_damping.push(0.0);
                continue;
            }
            let d_fixed = q_dist[vert_to_q[i]];
            let shore_factor = if d_fixed == 0 {
                0.0
            } else if d_fixed == u32::MAX {
                1.0
            } else {
                let dist_units = (d_fixed as f32) / 16.0;
                smoothstep(0.0, SHORE_DAMP_DISTANCE, dist_units)
            };
            edge_damping.push((shore_factor * pool_scale).clamp(0.0, 1.0));
        }

        if !edge_damping.iter().any(|&d| d > 1e-4) {
            return None;
        }

        let rest_bounds = positions
            .iter()
            .map(|p| Vec3::from_array(*p))
            .filter(|p| p.is_finite())
            .fold(None, |acc: Option<(Vec3, Vec3)>, p| {
                Some(acc.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
            })
            .unwrap_or((Vec3::ZERO, Vec3::ZERO));

        Some(Self {
            rest_positions: positions.to_vec(),
            rest_normals: normals.to_vec(),
            edge_damping,
            displaced: false,
            last_update_time: f64::NEG_INFINITY,
            rest_bounds,
        })
    }

    /// `true` if at least one vertex has non-negligible wave amplitude (`> 1e-4`).
    #[inline]
    #[must_use]
    pub fn has_movable_vertices(&self) -> bool {
        !self.rest_positions.is_empty()
            && self.rest_normals.len() == self.rest_positions.len()
            && self.edge_damping.len() == self.rest_positions.len()
            && self.edge_damping.iter().any(|&d| d > 1e-4)
    }

    /// Conservative mesh-space bounds covering every displaced wave pose (insert alongside
    /// `NoAutoAabb`).
    #[must_use]
    pub fn padded_aabb(&self) -> Aabb {
        let pad = Vec3::splat(WATER_WAVES_MAX_OFFSET);
        Aabb::from_min_max(self.rest_bounds.0 - pad, self.rest_bounds.1 + pad)
    }

    /// Squared distance from `point` (mesh space) to the rest bounds.
    fn distance_squared_to(&self, point: Vec3) -> f32 {
        let (lo, hi) = self.rest_bounds;
        (point.clamp(lo, hi) - point).length_squared()
    }
}

/// Returns the minimum upload interval (seconds) for a visible water batch at squared camera
/// distance `min_eye_d2`. When Visual Lab `r_expSmoothAnimations` is enabled, the 60 Hz
/// near-field throttle is lifted (`0.0`) so 144–360+ Hz displays get continuous sub-frame waves,
/// while distant batches beyond [`WATER_WAVES_FAR_DISTANCE`] keep the 30 Hz budget (`#376`).
#[inline]
#[must_use]
pub fn water_wave_update_interval(min_eye_d2: f32, smooth_animations: bool) -> f64 {
    let far_d2 = WATER_WAVES_FAR_DISTANCE * WATER_WAVES_FAR_DISTANCE;
    if min_eye_d2 > far_d2 {
        f64::from(WATER_WAVES_FAR_UPDATE_INTERVAL)
    } else if smooth_animations {
        0.0
    } else {
        f64::from(WATER_WAVES_NEAR_UPDATE_INTERVAL)
    }
}

/// Evaluates the multi-octave Gerstner/sinusoidal wave displacement and synchronized analytical
/// surface normal in Bevy Y-up space for a rest vertex at `(x, z)` at `time_sec`.
#[inline]
#[must_use]
pub fn evaluate_water_wave(
    x: f32,
    z: f32,
    time_sec: f32,
    damping: f32,
    rest_normal: Vec3,
) -> (Vec3, Vec3) {
    evaluate_water_wave_f64(x, z, f64::from(time_sec), damping, rest_normal)
}

/// Full-precision `f64` clock version of [`evaluate_water_wave`]: wraps each octave's temporal
/// phase modulo `TAU` in `f64` before `sin_cos` so long matches never suffer `f32` wave drift
/// (`#376`).
#[inline]
#[must_use]
pub fn evaluate_water_wave_f64(
    x: f32,
    z: f32,
    time_sec: f64,
    damping: f32,
    rest_normal: Vec3,
) -> (Vec3, Vec3) {
    if !damping.is_finite() || damping <= 1e-4 || !x.is_finite() || !z.is_finite() {
        return (Vec3::ZERO, rest_normal);
    }
    let w = damping.clamp(0.0, 1.0);
    let t = if time_sec.is_finite() { time_sec } else { 0.0 };

    // Four balanced cross-directional wave octaves (two crossed swells + two fine chop octaves)
    // so displaced ocean vertices stay organic without a single dominant parallel swell axis
    // (total vertical amplitude 4.10 < `WATER_WAVES_MAX_OFFSET`, #5):
    // `(dir_x, dir_z, freq, speed, amplitude, horiz_chop)`.
    const OCTAVES: [(f32, f32, f32, f32, f32, f32); 4] = [
        (0.84, 0.54, 0.019, 1.45, 1.55, 0.28),
        (-0.62, 0.78, 0.029, 1.95, 1.15, 0.24),
        (0.38, -0.92, 0.049, 2.55, 0.85, 0.18),
        (-0.93, -0.37, 0.078, 3.15, 0.55, 0.14),
    ];

    let mut dx = 0.0_f32;
    let mut dy = 0.0_f32;
    let mut dz = 0.0_f32;
    let mut dh_dx = 0.0_f32;
    let mut dh_dz = 0.0_f32;

    for &(dir_x, dir_z, freq, speed, amp, chop) in &OCTAVES {
        let kx = dir_x * freq;
        let kz = dir_z * freq;
        let time_phase = (f64::from(speed) * t).rem_euclid(std::f64::consts::TAU) as f32;
        let phase = kx * x + kz * z + time_phase;
        let (s, c) = phase.sin_cos();
        let a = amp * w;
        dy += a * s;
        let h_shift = a * chop * c;
        dx += dir_x * h_shift;
        dz += dir_z * h_shift;
        dh_dx += a * kx * c;
        dh_dz += a * kz * c;
    }

    let up_sign = if rest_normal.y < 0.0 { -1.0 } else { 1.0 };
    let normal = (Vec3::new(-dh_dx, 1.0, -dh_dz) * up_sign).normalize_or(rest_normal);
    (Vec3::new(dx, dy, dz), normal)
}

/// Displaces visible, within-distance horizontal water meshes with smooth multi-octave surface
/// waves and synchronized analytical normals when Visual Lab `r_expWaterWaves` is active, and
/// restores exact rest geometry bit-for-bit when toggled off, `r_waterQuality 0`, or Classic
/// (`#308`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_water_waves_system(
    mut commands: Commands,
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    mut meshes: ResMut<Assets<Mesh>>,
    cameras: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    mut query: Query<(
        Entity,
        &mut VisualLabWaterWaves,
        &Mesh3d,
        Option<&Visibility>,
        Option<&InheritedVisibility>,
        Option<&ViewVisibility>,
        Option<&GlobalTransform>,
        Option<&PvsCluster>,
    )>,
    mut eyes: Local<Vec<Vec3>>,
    mut pos_scratch: Local<Vec<[f32; 3]>>,
    mut normal_scratch: Local<Vec<[f32; 3]>>,
    mut was_active: Local<bool>,
) {
    if query.is_empty() {
        return;
    }
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let active = eff.water_waves && settings.water_quality() > 0.05;
    if !active && !*was_active {
        return;
    }
    *was_active = active;
    let raw_t = time.elapsed_secs_f64();
    let t = if raw_t.is_finite() { raw_t } else { 0.0 };

    eyes.clear();
    if active {
        eyes.extend(
            cameras
                .iter()
                .filter(|(cam, _)| cam.is_active)
                .map(|(_, tf)| tf.translation()),
        );
    }
    let max_d2 = WATER_WAVES_MAX_DISTANCE * WATER_WAVES_MAX_DISTANCE;

    for (entity, mut waves, mesh_handle, vis, inherited_vis, view_vis, global_tf, _pvs) in
        &mut query
    {
        if !active {
            if waves.displaced {
                let needs_restore = meshes.get(&mesh_handle.0).is_some_and(|mesh| {
                    let pos_differs = matches!(
                        mesh.attribute(Mesh::ATTRIBUTE_POSITION),
                        Some(VertexAttributeValues::Float32x3(pos))
                            if pos.len() == waves.rest_positions.len()
                                && pos.as_slice() != waves.rest_positions.as_slice()
                    );
                    let nrm_differs = matches!(
                        mesh.attribute(Mesh::ATTRIBUTE_NORMAL),
                        Some(VertexAttributeValues::Float32x3(nrm))
                            if nrm.len() == waves.rest_normals.len()
                                && nrm.as_slice() != waves.rest_normals.as_slice()
                    );
                    pos_differs || nrm_differs
                });
                if needs_restore && let Some(mut mesh) = meshes.get_mut(&mesh_handle.0) {
                    if let Some(VertexAttributeValues::Float32x3(pos)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
                        && pos.len() == waves.rest_positions.len()
                    {
                        pos.copy_from_slice(&waves.rest_positions);
                    }
                    if let Some(VertexAttributeValues::Float32x3(nrm)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
                        && nrm.len() == waves.rest_normals.len()
                    {
                        nrm.copy_from_slice(&waves.rest_normals);
                    }
                }
                waves.displaced = false;
                waves.last_update_time = f64::NEG_INFINITY;
            }
            continue;
        }

        // Remove any 100%-pinned / invalid water wave component before touching `Assets<Mesh>`.
        if !waves.has_movable_vertices() {
            if !waves.displaced {
                commands.entity(entity).remove::<VisualLabWaterWaves>();
            }
            continue;
        }

        if matches!(vis, Some(Visibility::Hidden))
            || inherited_vis.is_some_and(|v| !v.get())
            || view_vis.is_some_and(|v| !v.get())
        {
            continue;
        }
        let min_eye_d2 = if eyes.is_empty() {
            0.0_f32
        } else {
            // Fast identity path for BSP world batches skips a 3x3 affine inverse per frame (#337).
            let to_local = global_tf
                .filter(|tf| **tf != GlobalTransform::IDENTITY)
                .map(|tf| tf.affine().inverse());
            let nearest = eyes
                .iter()
                .map(|&eye| {
                    let local = to_local.map_or(eye, |inv| inv.transform_point3(eye));
                    waves.distance_squared_to(local)
                })
                .fold(f32::INFINITY, f32::min);
            if nearest > max_d2 {
                continue;
            }
            nearest
        };
        let update_interval = water_wave_update_interval(min_eye_d2, eff.smooth_animations);
        if waves.displaced
            && (t == waves.last_update_time || (t - waves.last_update_time).abs() < update_interval)
        {
            continue;
        }

        // Validate attributes read-only and compute displaced buffers before `get_mut` so
        // `AssetEvent::Modified` is never emitted redundantly (`#350`).
        let count = waves.rest_positions.len();
        let max_delta_sq = {
            let Some(mesh) = meshes.get(&mesh_handle.0) else {
                continue;
            };
            let Some(VertexAttributeValues::Float32x3(cur_pos)) =
                mesh.attribute(Mesh::ATTRIBUTE_POSITION)
            else {
                continue;
            };
            if cur_pos.len() != count {
                continue;
            }
            pos_scratch.clear();
            pos_scratch.reserve(count);
            normal_scratch.clear();
            normal_scratch.reserve(count);
            let mut max_d_sq = 0.0_f32;
            for i in 0..count {
                let rest_p = waves.rest_positions[i];
                let damp = waves.edge_damping[i];
                if damp <= 1e-4 {
                    if cur_pos[i] != rest_p {
                        let dx = rest_p[0] - cur_pos[i][0];
                        let dy = rest_p[1] - cur_pos[i][1];
                        let dz = rest_p[2] - cur_pos[i][2];
                        let d_sq = dx * dx + dy * dy + dz * dz;
                        if d_sq > max_d_sq {
                            max_d_sq = d_sq;
                        }
                    }
                    pos_scratch.push(rest_p);
                    normal_scratch.push(waves.rest_normals[i]);
                    continue;
                }
                let rest_n = Vec3::from_array(waves.rest_normals[i]);
                let (disp, nrm) = evaluate_water_wave_f64(rest_p[0], rest_p[2], t, damp, rest_n);
                let next_p = [rest_p[0] + disp.x, rest_p[1] + disp.y, rest_p[2] + disp.z];
                let dx = next_p[0] - cur_pos[i][0];
                let dy = next_p[1] - cur_pos[i][1];
                let dz = next_p[2] - cur_pos[i][2];
                let d_sq = dx * dx + dy * dy + dz * dz;
                if d_sq > max_d_sq {
                    max_d_sq = d_sq;
                }
                pos_scratch.push(next_p);
                normal_scratch.push(nrm.to_array());
            }
            max_d_sq
        };

        if max_delta_sq <= WATER_WAVES_MIN_DELTA_SQ {
            waves.last_update_time = t;
            continue;
        }

        if let Some(mut mesh) = meshes.get_mut(&mesh_handle.0) {
            let mut wrote_positions = false;
            if let Some(VertexAttributeValues::Float32x3(pos)) =
                mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
                && pos.len() == pos_scratch.len()
            {
                pos.copy_from_slice(&pos_scratch);
                wrote_positions = true;
            }
            if wrote_positions {
                if let Some(VertexAttributeValues::Float32x3(nrm)) =
                    mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
                    && nrm.len() == normal_scratch.len()
                {
                    nrm.copy_from_slice(&normal_scratch);
                }
                waves.displaced = true;
                waves.last_update_time = t;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::asset::{AssetPlugin, RenderAssetUsages};
    use bevy::mesh::{Indices, PrimitiveTopology};
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspDrawVert, BspFace, BspHeader, BspLeaf,
        BspMap, BspModel, BspNode, BspPlane, BspShader, BspVisData, FaceType, LUMP_COUNT,
        LightGrid, LumpDirEntry,
    };
    use etgold_physics::{CONTENTS_SOLID, CONTENTS_WATER, ClipMap, MASK_WATER};

    use super::*;
    use crate::render::presets::VisualPreset;

    fn make_quad(
        size: f32,
        normal: [f32; 3],
    ) -> (
        Vec<[f32; 3]>,
        Vec<[f32; 3]>,
        Vec<[f32; 2]>,
        Vec<[f32; 2]>,
        Vec<[f32; 4]>,
        Vec<[f32; 4]>,
        Vec<u32>,
    ) {
        let positions = if normal[1].abs() > 0.5 {
            vec![
                [0.0, 0.0, 0.0],
                [size, 0.0, 0.0],
                [size, 0.0, size],
                [0.0, 0.0, size],
            ]
        } else {
            vec![
                [0.0, 0.0, 0.0],
                [size, 0.0, 0.0],
                [size, size, 0.0],
                [0.0, size, 0.0],
            ]
        };
        let normals = vec![normal; 4];
        let uv0s = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let uv1s = uv0s.clone();
        let colors = vec![[1.0, 1.0, 1.0, 1.0]; 4];
        let tangents = vec![[0.0; 4]; 4];
        let indices = vec![0, 2, 1, 0, 3, 2];
        (positions, normals, uv0s, uv1s, colors, tangents, indices)
    }

    #[test]
    fn water_subdivision_enforces_vertex_budget_and_skips_waterfalls() {
        // Horizontal 512x512 ocean quad subdivides cleanly at tier 1 & tier 2 with finite attrs.
        let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) =
            make_quad(512.0, [0.0, 1.0, 0.0]);
        let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
        let added = subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut p,
                normals: &mut n,
                uv0s: &mut uv0,
                uv1s: &mut uv1,
                colors: &mut c,
                tangents: &mut t,
                indices: &mut idx,
            },
            1,
            &mut budget,
        );
        assert!(added > 0, "horizontal quad should subdivide at tier 1");
        assert_eq!(budget, MAX_ADAPTIVE_WATER_VERTICES - added);
        assert_eq!(p.len(), 4 + added);
        assert_eq!(n.len(), p.len());
        assert_eq!(uv0.len(), p.len());
        assert!(p.iter().all(|v| Vec3::from_array(*v).is_finite()));
        assert!(n.iter().all(|v| Vec3::from_array(*v).is_finite()));

        // Vertical waterfall quad is skipped untouched.
        let (mut wp, mut wn, mut wuv0, mut wuv1, mut wc, mut wt, mut widx) =
            make_quad(512.0, [0.0, 0.0, 1.0]);
        let mut wf_budget = MAX_ADAPTIVE_WATER_VERTICES;
        let wf_added = subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut wp,
                normals: &mut wn,
                uv0s: &mut wuv0,
                uv1s: &mut wuv1,
                colors: &mut wc,
                tangents: &mut wt,
                indices: &mut widx,
            },
            2,
            &mut wf_budget,
        );
        assert_eq!(wf_added, 0, "vertical waterfall must never be subdivided");
        assert_eq!(wp.len(), 4);
        assert!(VisualLabWaterWaves::from_geometry(&wp, &wn, &widx).is_none());

        // Strict budget cap: many huge ocean quads can never exceed MAX_ADAPTIVE_WATER_VERTICES.
        let mut cap_budget = 256usize;
        let mut total_added = 0usize;
        for _ in 0..40 {
            let (mut gp, mut gn, mut gu0, mut gu1, mut gc, mut gt, mut gidx) =
                make_quad(1024.0, [0.0, 1.0, 0.0]);
            total_added += subdivide_horizontal_water_mesh(
                &mut WaterSubdivGeometry {
                    positions: &mut gp,
                    normals: &mut gn,
                    uv0s: &mut gu0,
                    uv1s: &mut gu1,
                    colors: &mut gc,
                    tangents: &mut gt,
                    indices: &mut gidx,
                },
                2,
                &mut cap_budget,
            );
        }
        assert!(
            total_added <= 256,
            "added {total_added} exceeded budget 256"
        );
    }

    #[test]
    fn edge_and_small_pool_damping_pin_boundaries_and_attenuate_basins() {
        // Large subdivided ocean quad: boundary vertices pinned (0.0), interior vertices > 0.5.
        let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) =
            make_quad(512.0, [0.0, 1.0, 0.0]);
        let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
        subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut p,
                normals: &mut n,
                uv0s: &mut uv0,
                uv1s: &mut uv1,
                colors: &mut c,
                tangents: &mut t,
                indices: &mut idx,
            },
            2,
            &mut budget,
        );
        let ocean = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("ocean waves");
        let max_ocean_damp = ocean.edge_damping.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            max_ocean_damp > 0.9,
            "ocean center should have full wave amplitude"
        );
        for (pos, &damp) in ocean.rest_positions.iter().zip(&ocean.edge_damping) {
            let on_border = pos[0] <= 0.1 || pos[0] >= 511.9 || pos[2] <= 0.1 || pos[2] >= 511.9;
            if on_border {
                assert_eq!(damp, 0.0, "boundary vertex at {pos:?} must be pinned");
            }
        }

        // Small indoor basin (64x64): strongly attenuated even at center.
        let (mut sp, mut sn, mut suv0, mut suv1, mut sc, mut st, mut sidx) =
            make_quad(64.0, [0.0, 1.0, 0.0]);
        let mut sbudget = MAX_ADAPTIVE_WATER_VERTICES;
        subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut sp,
                normals: &mut sn,
                uv0s: &mut suv0,
                uv1s: &mut suv1,
                colors: &mut sc,
                tangents: &mut st,
                indices: &mut sidx,
            },
            2,
            &mut sbudget,
        );
        let pool = VisualLabWaterWaves::from_geometry(&sp, &sn, &sidx).expect("small pool");
        let max_pool_damp = pool.edge_damping.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            max_pool_damp < 0.05,
            "small indoor basin should be strongly attenuated, got {max_pool_damp}"
        );
    }

    #[test]
    fn water_waves_animate_live_and_restore_bit_for_bit_on_classic_or_water_quality_zero() {
        let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) =
            make_quad(512.0, [0.0, 1.0, 0.0]);
        let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
        subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut p,
                normals: &mut n,
                uv0s: &mut uv0,
                uv1s: &mut uv1,
                colors: &mut c,
                tangents: &mut t,
                indices: &mut idx,
            },
            1,
            &mut budget,
        );
        let waves = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("waves");
        let rest_pos = waves.rest_positions.clone();
        let rest_nrm = waves.rest_normals.clone();

        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, p)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, n);
        mesh.insert_indices(Indices::U32(idx));

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Mesh>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<LoadedMapAssets>()
            .init_resource::<VisualLabConfig>()
            .add_systems(Update, update_water_waves_system);

        let mesh_handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        app.world_mut().spawn((waves, Mesh3d(mesh_handle.clone())));

        // Enable water waves and advance time.
        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.enabled = true;
            cfg.water_waves = true;
        }
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(500));
        app.update();

        let displaced_pos = match app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh_handle)
            .unwrap()
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .unwrap()
        {
            VertexAttributeValues::Float32x3(v) => v.clone(),
            _ => panic!("expected Float32x3"),
        };
        assert_ne!(
            displaced_pos, rest_pos,
            "interior water vertices must displace"
        );
        assert!(
            displaced_pos
                .iter()
                .all(|v| Vec3::from_array(*v).is_finite()),
            "all displaced water positions must be finite"
        );

        // Classic preset restores exact rest positions & normals bit-for-bit.
        app.world_mut()
            .insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
        app.update();
        let mesh_ref = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh_handle)
            .unwrap();
        let restored_pos = match mesh_ref.attribute(Mesh::ATTRIBUTE_POSITION).unwrap() {
            VertexAttributeValues::Float32x3(v) => v,
            _ => panic!("expected Float32x3"),
        };
        let restored_nrm = match mesh_ref.attribute(Mesh::ATTRIBUTE_NORMAL).unwrap() {
            VertexAttributeValues::Float32x3(v) => v,
            _ => panic!("expected Float32x3"),
        };
        assert_eq!(restored_pos, &rest_pos);
        assert_eq!(restored_nrm, &rest_nrm);

        // Re-enable Enhanced, then verify `r_waterQuality 0` also restores bit-for-bit.
        app.world_mut()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold));
        app.update();
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .water_quality = Some(0);
        app.update();
        let mesh_ref = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh_handle)
            .unwrap();
        let restored_pos_wq0 = match mesh_ref.attribute(Mesh::ATTRIBUTE_POSITION).unwrap() {
            VertexAttributeValues::Float32x3(v) => v,
            _ => panic!("expected Float32x3"),
        };
        assert_eq!(restored_pos_wq0, &rest_pos);
    }

    #[test]
    fn synthetic_ibsp_water_subdivision_leaves_clipmap_invariant() {
        // Synthetic IBSP with a water brush volume [0..512, 0..512, -128..0].
        let planes = vec![
            BspPlane {
                normal: glam::Vec3::X,
                dist: 0.0,
            },
            BspPlane {
                normal: glam::Vec3::X,
                dist: 512.0,
            },
            BspPlane {
                normal: -glam::Vec3::X,
                dist: 0.0,
            },
            BspPlane {
                normal: glam::Vec3::Y,
                dist: 512.0,
            },
            BspPlane {
                normal: -glam::Vec3::Y,
                dist: 0.0,
            },
            BspPlane {
                normal: glam::Vec3::Z,
                dist: 0.0,
            },
            BspPlane {
                normal: -glam::Vec3::Z,
                dist: 128.0,
            },
        ];
        let brush_sides: Vec<BspBrushSide> = (1..=6)
            .map(|plane_num| BspBrushSide {
                plane_num,
                shader_num: 0,
            })
            .collect();
        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/liquids/ocean".to_owned(),
                surface_flags: 0,
                content_flags: (CONTENTS_WATER | CONTENTS_SOLID) as i32,
            }],
            planes,
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-1024, -1024, -1024],
                maxs: [1024, 1024, 1024],
            }],
            leaves: vec![
                BspLeaf {
                    cluster: 0,
                    area: 0,
                    mins: [0, -1024, -1024],
                    maxs: [1024, 1024, 1024],
                    first_leaf_face: 0,
                    num_leaf_faces: 1,
                    first_leaf_brush: 0,
                    num_leaf_brushes: 1,
                },
                BspLeaf {
                    cluster: 1,
                    area: 0,
                    mins: [-1024, -1024, -1024],
                    maxs: [0, 1024, 1024],
                    first_leaf_face: 0,
                    num_leaf_faces: 1,
                    first_leaf_brush: 0,
                    num_leaf_brushes: 1,
                },
            ],
            leaf_faces: vec![0],
            leaf_brushes: vec![0],
            models: vec![BspModel {
                mins: glam::Vec3::splat(-1024.0),
                maxs: glam::Vec3::splat(1024.0),
                first_face: 0,
                num_faces: 1,
                first_brush: 0,
                num_brushes: 1,
            }],
            brushes: vec![BspBrush {
                first_side: 0,
                num_sides: 6,
                shader_num: 0,
            }],
            brush_sides,
            draw_verts: vec![
                BspDrawVert {
                    position: glam::Vec3::new(0.0, 0.0, 0.0),
                    uv0: glam::Vec2::ZERO,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::Z,
                    color: [255; 4],
                },
                BspDrawVert {
                    position: glam::Vec3::new(512.0, 0.0, 0.0),
                    uv0: glam::Vec2::X,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::Z,
                    color: [255; 4],
                },
                BspDrawVert {
                    position: glam::Vec3::new(512.0, 512.0, 0.0),
                    uv0: glam::Vec2::ONE,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::Z,
                    color: [255; 4],
                },
                BspDrawVert {
                    position: glam::Vec3::new(0.0, 512.0, 0.0),
                    uv0: glam::Vec2::Y,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::Z,
                    color: [255; 4],
                },
            ],
            draw_indexes: vec![0, 1, 2, 0, 2, 3],
            fogs: Vec::new(),
            faces: vec![BspFace {
                shader_num: 0,
                fog_num: -1,
                face_type: FaceType::Planar,
                first_vert: 0,
                num_verts: 4,
                first_index: 0,
                num_indexes: 6,
                lightmap_num: -1,
                lightmap_x: 0,
                lightmap_y: 0,
                lightmap_width: 0,
                lightmap_height: 0,
                lightmap_origin: glam::Vec3::ZERO,
                lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
                patch_width: 0,
                patch_height: 0,
            }],
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };

        let clip_before = ClipMap::from_bsp(&bsp);
        let trace_before = clip_before.box_trace(
            glam::Vec3::new(256.0, 256.0, 64.0),
            glam::Vec3::new(256.0, 256.0, -64.0),
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_WATER,
        );

        // Perform visual-only subdivision on extracted Bevy vertices (never mutates `bsp`).
        let mut p: Vec<[f32; 3]> = bsp
            .draw_verts
            .iter()
            .map(|v| crate::render::coords::et_to_bevy_pos(v.position).to_array())
            .collect();
        let mut n: Vec<[f32; 3]> = bsp
            .draw_verts
            .iter()
            .map(|v| crate::render::coords::et_to_bevy_normal(v.normal).to_array())
            .collect();
        let mut uv0 = vec![[0.0; 2]; 4];
        let mut uv1 = vec![[0.0; 2]; 4];
        let mut colors = vec![[1.0; 4]; 4];
        let mut tangents = vec![[0.0; 4]; 4];
        let mut idx = vec![0u32, 1, 2, 0, 2, 3];
        let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
        let added = subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut p,
                normals: &mut n,
                uv0s: &mut uv0,
                uv1s: &mut uv1,
                colors: &mut colors,
                tangents: &mut tangents,
                indices: &mut idx,
            },
            2,
            &mut budget,
        );
        assert!(added > 0);

        let clip_after = ClipMap::from_bsp(&bsp);
        let trace_after = clip_after.box_trace(
            glam::Vec3::new(256.0, 256.0, 64.0),
            glam::Vec3::new(256.0, 256.0, -64.0),
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_WATER,
        );
        assert_eq!(trace_before, trace_after);
        assert_eq!(clip_before.brush_count(), clip_after.brush_count());
    }

    #[test]
    fn fully_pinned_water_returns_none_and_paused_or_culled_water_emits_no_uploads() {
        use bevy::ecs::message::MessageReader;

        #[derive(Resource, Default)]
        struct WaterMeshModifiedCount(usize);

        fn count_mesh_mods(
            mut events: MessageReader<AssetEvent<Mesh>>,
            mut count: ResMut<WaterMeshModifiedCount>,
        ) {
            count.0 += events
                .read()
                .filter(|e| matches!(e, AssetEvent::Modified { .. }))
                .count();
        }

        // Unsubdivided 4-vertex horizontal quad: all vertices lie on boundary edges (100% pinned).
        let (up, un, _, _, _, _, uidx) = make_quad(512.0, [0.0, 1.0, 0.0]);
        assert!(
            VisualLabWaterWaves::from_geometry(&up, &un, &uidx).is_none(),
            "100%-pinned unsubdivided water quad must return None"
        );

        // Tiny 32x32 indoor trough (pool_scale == 0.0 even when subdivided): must return None.
        let (mut tp, mut tn, mut tu0, mut tu1, mut tc, mut tt, mut tidx) =
            make_quad(32.0, [0.0, 1.0, 0.0]);
        let mut tbudget = MAX_ADAPTIVE_WATER_VERTICES;
        subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut tp,
                normals: &mut tn,
                uv0s: &mut tu0,
                uv1s: &mut tu1,
                colors: &mut tc,
                tangents: &mut tt,
                indices: &mut tidx,
            },
            2,
            &mut tbudget,
        );
        assert!(
            VisualLabWaterWaves::from_geometry(&tp, &tn, &tidx).is_none(),
            "zero-amplitude tiny indoor trough must return None"
        );

        // Subdivided ocean quad: off-screen or paused frames must not emit AssetEvent::Modified.
        let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) =
            make_quad(512.0, [0.0, 1.0, 0.0]);
        let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
        subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut p,
                normals: &mut n,
                uv0s: &mut uv0,
                uv1s: &mut uv1,
                colors: &mut c,
                tangents: &mut t,
                indices: &mut idx,
            },
            1,
            &mut budget,
        );
        let waves = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("ocean waves");
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, p)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, n);
        mesh.insert_indices(Indices::U32(idx));

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Mesh>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<LoadedMapAssets>()
            .insert_resource(VisualLabConfig {
                enabled: true,
                water_waves: true,
                ..Default::default()
            })
            .init_resource::<WaterMeshModifiedCount>()
            .add_systems(Update, update_water_waves_system)
            .add_systems(Last, count_mesh_mods);

        let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        let ent = app
            .world_mut()
            .spawn((waves, Mesh3d(handle), ViewVisibility::HIDDEN))
            .id();

        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(500));
        app.update();
        assert_eq!(
            app.world().resource::<WaterMeshModifiedCount>().0,
            0,
            "culled water must not trigger GPU mesh uploads"
        );

        // Make visible: uploads once, then stays silent while paused (dt == 0).
        app.world_mut().entity_mut(ent).remove::<ViewVisibility>();
        app.update();
        assert_eq!(app.world().resource::<WaterMeshModifiedCount>().0, 1);

        app.world_mut().resource_mut::<WaterMeshModifiedCount>().0 = 0;
        for _ in 0..4 {
            app.update();
        }
        assert_eq!(
            app.world().resource::<WaterMeshModifiedCount>().0,
            0,
            "paused water must not re-upload every frame"
        );
    }

    #[test]
    fn smooth_animations_lifts_near_water_throttle_while_preserving_far_and_paused_budgets() {
        use bevy::ecs::message::MessageReader;

        #[derive(Resource, Default)]
        struct SmoothWaterModCount(usize);

        fn count_mods(
            mut events: MessageReader<AssetEvent<Mesh>>,
            mut count: ResMut<SmoothWaterModCount>,
        ) {
            count.0 += events
                .read()
                .filter(|e| matches!(e, AssetEvent::Modified { .. }))
                .count();
        }

        // Update interval helper checks: near field lifts 60 Hz cap when smooth_animations = true,
        // far field always preserves 30 Hz budget.
        let near_d2 = 256.0_f32 * 256.0;
        let far_d2 = 1500.0_f32 * 1500.0;
        assert_eq!(water_wave_update_interval(near_d2, true), 0.0);
        assert!(
            (water_wave_update_interval(near_d2, false)
                - f64::from(WATER_WAVES_NEAR_UPDATE_INTERVAL))
            .abs()
                < 1e-6
        );
        assert!(
            (water_wave_update_interval(far_d2, true) - f64::from(WATER_WAVES_FAR_UPDATE_INTERVAL))
                .abs()
                < 1e-6
        );

        let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) =
            make_quad(512.0, [0.0, 1.0, 0.0]);
        let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
        subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut p,
                normals: &mut n,
                uv0s: &mut uv0,
                uv1s: &mut uv1,
                colors: &mut c,
                tangents: &mut t,
                indices: &mut idx,
            },
            1,
            &mut budget,
        );
        let waves = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("waves");
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, p)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, n);
        mesh.insert_indices(Indices::U32(idx));

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(
                std::time::Duration::ZERO,
            ))
            .init_asset::<Mesh>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<LoadedMapAssets>()
            .insert_resource(VisualLabConfig {
                enabled: true,
                water_waves: true,
                smooth_animations: false,
                ..Default::default()
            })
            .init_resource::<SmoothWaterModCount>()
            .add_systems(Update, update_water_waves_system)
            .add_systems(Last, count_mods);

        let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        app.world_mut().spawn((waves, Mesh3d(handle)));

        // Initial upload at t = 0.5 s.
        *app.world_mut()
            .resource_mut::<bevy::time::TimeUpdateStrategy>() =
            bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(500));
        app.update();
        assert_eq!(app.world().resource::<SmoothWaterModCount>().0, 1);

        // With `smooth_animations = false`, 3 frames at 240 Hz (~4 ms each = 12 ms < 16.67 ms)
        // stay throttled at 60 Hz (0 extra uploads).
        app.world_mut().resource_mut::<SmoothWaterModCount>().0 = 0;
        *app.world_mut()
            .resource_mut::<bevy::time::TimeUpdateStrategy>() =
            bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(4));
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<SmoothWaterModCount>().0, 0);

        // Enabling `smooth_animations = true` lifts the 60 Hz near-field throttle so every 240 Hz
        // frame updates smoothly.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .smooth_animations = true;
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<SmoothWaterModCount>().0, 3);

        // Paused frames (dt == 0) still emit zero uploads even with `smooth_animations = true`.
        app.world_mut().resource_mut::<SmoothWaterModCount>().0 = 0;
        *app.world_mut()
            .resource_mut::<bevy::time::TimeUpdateStrategy>() =
            bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::ZERO);
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<SmoothWaterModCount>().0, 0);

        // Long-uptime `f64` precision check: wave displacement still advances smoothly at 360 Hz
        // after 100,000 seconds without f32 drift.
        let (d0, _) = evaluate_water_wave_f64(128.0, 128.0, 100_000.0, 1.0, Vec3::Y);
        let (d1, _) =
            evaluate_water_wave_f64(128.0, 128.0, 100_000.0 + (1.0 / 360.0), 1.0, Vec3::Y);
        assert!(d0.is_finite() && d1.is_finite());
        assert!((d1 - d0).length() > 1e-4, "360 Hz step must remain smooth");
    }
}
