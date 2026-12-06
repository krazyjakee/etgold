use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use bevy::camera::primitives::Aabb;
use bevy::mesh::VertexAttributeValues;
use bevy::prelude::*;

use super::eval::{
    ATTRIBUTE_WATER_WAVE_DAMPING, WATER_WAVES_MAX_OFFSET, evaluate_water_wave_with_phases,
    precompute_wave_phases,
};
use super::subdivide::{WATER_HORIZONTAL_NORMAL_Y_MIN, is_horizontal_water_triangle};
use crate::render::PresentationClock;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::smoothstep;
use crate::render::presets::RenderSettings;
use crate::render::visual_lab::{CachedEffectiveVisualLab, VisualLabConfig};

/// Water batches farther than this from every active camera (Quake units) skip per-frame wave
/// vertex updates.
const WATER_WAVES_MAX_DISTANCE: f32 = 3072.0;

/// Minimum time step between CPU wave mesh uploads for near water batches (~60 Hz).
pub(super) const WATER_WAVES_NEAR_UPDATE_INTERVAL: f32 = 1.0 / 60.0;

/// Minimum time step between CPU wave mesh uploads for distant water batches (~30 Hz).
pub(super) const WATER_WAVES_FAR_UPDATE_INTERVAL: f32 = 1.0 / 30.0;

/// Distance threshold (Quake units) beyond which wave updates drop from 60 Hz to 30 Hz.
const WATER_WAVES_FAR_DISTANCE: f32 = 1024.0;

/// Minimum squared vertex displacement delta (Quake units^2) required before calling
/// `Assets<Mesh>::get_mut` and triggering a GPU vertex/index re-upload.
const WATER_WAVES_MIN_DELTA_SQ: f32 = 1e-6;

/// Distance inward from a water mesh boundary edge (Quake units) over which wave amplitude ramps
/// smoothly from `0.0` (pinned edge) to `1.0` (open water).
const SHORE_DAMP_DISTANCE: f32 = 48.0;

/// Rest-pose vertex buffer and edge/basin damping weights attached to horizontal `is_water` world
/// batches for Visual Lab vertex-animated surface waves.
#[derive(Component, Debug, Clone)]
pub struct VisualLabWaterWaves {
    /// Undeformed Bevy Y-up vertex positions.
    pub rest_positions: Vec<[f32; 3]>,
    /// Undeformed Bevy Y-up vertex normals.
    pub rest_normals: Vec<[f32; 3]>,
    /// Per-vertex wave amplitude scale in `[0.0, 1.0]` (`0.0` at mesh boundary edges, vertical
    /// waterfall vertices, and attenuated on small indoor pools/troughs).
    pub edge_damping: Vec<f32>,
    /// Indices of vertices with `edge_damping > 1e-4`, letting the CPU fallback skip pinned
    /// boundary/waterfall vertices in-place.
    pub(super) movable_indices: Vec<u32>,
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
    /// (`edge_damping <= 1e-4`, such as unsubdivided water quads and tiny indoor troughs).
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

        let movable_indices: Vec<u32> = edge_damping
            .iter()
            .enumerate()
            .filter_map(|(i, &d)| (d > 1e-4).then_some(i as u32))
            .collect();
        if movable_indices.is_empty() {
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
            movable_indices,
            displaced: false,
            last_update_time: f64::NEG_INFINITY,
            rest_bounds,
        })
    }

    /// Inserts [`ATTRIBUTE_WATER_WAVE_DAMPING`] onto `mesh` so its surface waves run in the GPU
    /// vertex stage ([`super::Q3_WATER_WAVES_SHADER_HANDLE`]) with zero per-frame CPU uploads.
    /// Returns `true` when the attribute was inserted.
    pub fn insert_gpu_damping_attribute(&self, mesh: &mut Mesh) -> bool {
        if mesh.count_vertices() != self.edge_damping.len() {
            return false;
        }
        mesh.insert_attribute(ATTRIBUTE_WATER_WAVE_DAMPING, self.edge_damping.clone());
        true
    }

    /// `true` if at least one vertex has non-negligible wave amplitude (`> 1e-4`).
    #[inline]
    #[must_use]
    pub fn has_movable_vertices(&self) -> bool {
        !self.rest_positions.is_empty()
            && self.rest_normals.len() == self.rest_positions.len()
            && self.edge_damping.len() == self.rest_positions.len()
            && !self.movable_indices.is_empty()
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
/// while distant batches beyond [`WATER_WAVES_FAR_DISTANCE`] keep the 30 Hz budget.
#[inline]
#[must_use]
pub(super) fn water_wave_update_interval(min_eye_d2: f32, smooth_animations: bool) -> f64 {
    let far_d2 = WATER_WAVES_FAR_DISTANCE * WATER_WAVES_FAR_DISTANCE;
    if min_eye_d2 > far_d2 {
        f64::from(WATER_WAVES_FAR_UPDATE_INTERVAL)
    } else if smooth_animations {
        0.0
    } else {
        f64::from(WATER_WAVES_NEAR_UPDATE_INTERVAL)
    }
}

/// Displaces visible, within-distance horizontal water meshes with smooth multi-octave surface
/// waves and synchronized analytical normals when Visual Lab `r_expWaterWaves` is active, and
/// restores exact rest geometry bit-for-bit when toggled off, `r_waterQuality 0`, or Classic.
///
/// Water meshes carrying [`ATTRIBUTE_WATER_WAVE_DAMPING`] are animated purely in the GPU vertex
/// stage ([`super::Q3_WATER_WAVES_SHADER_HANDLE`]) and never trigger CPU vertex work or
/// `Assets<Mesh>` mutations.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_water_waves_system(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<PresentationClock>>),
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
    let raw_t = PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    let t = if raw_t.is_finite() { raw_t } else { 0.0 };
    let wave_phases = precompute_wave_phases(t);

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

    for (entity, mut waves, mesh_handle, vis, inherited_vis, view_vis, global_tf) in &mut query {
        // Meshes carrying `ATTRIBUTE_WATER_WAVE_DAMPING` animate in the GPU vertex stage.
        let gpu_animated = meshes
            .get(&mesh_handle.0)
            .is_some_and(|mesh| mesh.attribute(ATTRIBUTE_WATER_WAVE_DAMPING).is_some());
        if gpu_animated && !waves.displaced {
            continue;
        }

        if !active || gpu_animated {
            if waves.displaced {
                let needs_restore = meshes.get(&mesh_handle.0).is_some_and(|mesh| {
                    let pos_differs = matches!(
                        mesh.attribute(Mesh::ATTRIBUTE_POSITION),
                        Some(VertexAttributeValues::Float32x3(pos))
                            if pos.len() == waves.rest_positions.len()
                                && waves.movable_indices.iter().any(|&idx| {
                                    let i = idx as usize;
                                    pos[i] != waves.rest_positions[i]
                                })
                    );
                    let nrm_differs = matches!(
                        mesh.attribute(Mesh::ATTRIBUTE_NORMAL),
                        Some(VertexAttributeValues::Float32x3(nrm))
                            if nrm.len() == waves.rest_normals.len()
                                && waves.movable_indices.iter().any(|&idx| {
                                    let i = idx as usize;
                                    nrm[i] != waves.rest_normals[i]
                                })
                    );
                    pos_differs || nrm_differs
                });
                if needs_restore && let Some(mut mesh) = meshes.get_mut(&mesh_handle.0) {
                    if let Some(VertexAttributeValues::Float32x3(pos)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
                        && pos.len() == waves.rest_positions.len()
                    {
                        for &idx in &waves.movable_indices {
                            let i = idx as usize;
                            pos[i] = waves.rest_positions[i];
                        }
                    }
                    if let Some(VertexAttributeValues::Float32x3(nrm)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
                        && nrm.len() == waves.rest_normals.len()
                    {
                        for &idx in &waves.movable_indices {
                            let i = idx as usize;
                            nrm[i] = waves.rest_normals[i];
                        }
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
            // Fast identity path for BSP world batches skips a 3x3 affine inverse per frame.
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

        // Validate attributes read-only and evaluate only movable vertices before `get_mut` so
        // `AssetEvent::Modified` is never emitted redundantly and pinned vertices are skipped.
        let count = waves.rest_positions.len();
        let movable_count = waves.movable_indices.len();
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
            pos_scratch.reserve(movable_count);
            normal_scratch.clear();
            normal_scratch.reserve(movable_count);
            let mut max_d_sq = 0.0_f32;
            for &idx in &waves.movable_indices {
                let i = idx as usize;
                let rest_p = waves.rest_positions[i];
                let damp = waves.edge_damping[i];
                let rest_n = Vec3::from_array(waves.rest_normals[i]);
                let (disp, nrm) = evaluate_water_wave_with_phases(
                    rest_p[0],
                    rest_p[2],
                    &wave_phases,
                    damp,
                    rest_n,
                );
                let next_p = (Vec3::from_array(rest_p) + disp).to_array();
                let d_sq = Vec3::from_array(next_p).distance_squared(Vec3::from_array(cur_pos[i]));
                max_d_sq = max_d_sq.max(d_sq);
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
                && pos.len() == count
            {
                for (&idx, &next_p) in waves.movable_indices.iter().zip(pos_scratch.iter()) {
                    pos[idx as usize] = next_p;
                }
                wrote_positions = true;
            }
            if wrote_positions {
                if let Some(VertexAttributeValues::Float32x3(nrm)) =
                    mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
                    && nrm.len() == count
                {
                    for (&idx, &next_n) in waves.movable_indices.iter().zip(normal_scratch.iter()) {
                        nrm[idx as usize] = next_n;
                    }
                }
                waves.displaced = true;
                waves.last_update_time = t;
            }
        }
    }
}
