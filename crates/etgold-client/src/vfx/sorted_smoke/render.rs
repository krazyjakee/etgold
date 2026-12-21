//! GPU billboard mesh/storage-buffer upload, material specialization, and back-to-front sorting.

use std::borrow::Cow;

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::{NoAutoAabb, NoFrustumCulling};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::mesh::{Indices, MeshVertexBufferLayoutRef, PrimitiveTopology};
use bevy::pbr::{MaterialPipeline, MaterialPipelineKey};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
};
use bevy::render::storage::ShaderBuffer;
use bevy::shader::ShaderRef;

use super::pool::{MAX_SORTED_SMOKE_PARTICLES, SortedSmokePool};
use super::presets::{SmokeAtlas, SortedSmokeEmitterKind};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::fog::MapCollision;
use crate::render::multiview::MultiviewCamera;
use crate::render::sky::SkyPortalCamera;
use crate::vfx::particles::VfxEffectPresets;
use crate::vfx::soft_particles::{SOFT_DEPTH_SCALE, SoftParticleDepth};

/// Stable handle of the embedded sorted-smoke billboard shader.
pub const SORTED_SMOKE_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001201");

/// Embedded WESL source for [`SortedSmokeMaterial`].
pub const SORTED_SMOKE_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/sorted_smoke.wgsl");

/// Initial static quad capacity per smoke atlas bucket (doubles on demand up to
/// [`MAX_SORTED_SMOKE_PARTICLES`], so steady frames never touch `Assets<Mesh>`).
pub(super) const INITIAL_SMOKE_QUAD_CAPACITY: usize = 64;

/// Number of `vec4<f32>` words per packed [`super::SmokeParticle`] record (`64` bytes).
pub(super) const SORTED_SMOKE_PARTICLE_VEC4S: usize = 4;

/// Header byte size (`meta: vec4<f32>`) preceding the particle array in
/// `SortedSmokeParticleBuffer`.
const SORTED_SMOKE_HEADER_BYTES: u64 = 16;

/// Stride in bytes of one packed `SortedSmokeParticle` record in the storage buffer.
const SORTED_SMOKE_PARTICLE_STRIDE_BYTES: u64 = SORTED_SMOKE_PARTICLE_VEC4S as u64 * 16;

/// Extra cubic clearance (Quake units) probed around an open-air `PyroSmoke` puff so subsequent
/// drift and camera rotations inside that sphere reuse `[0; 4]` with zero `box_trace` calls.
const PYRO_CLIP_CLEARANCE_PAD: f32 = 16.0;

/// Minimum interval (seconds, <=30 Hz) between wall-adjacent `PyroSmoke` clip-plane recomputations
/// driven purely by camera basis rotation.
const PYRO_CLIP_THROTTLE_SECS: f64 = 1.0 / 30.0;

#[inline]
pub(super) const fn smoke_buffer_capacity_bytes(quad_capacity: usize) -> u64 {
    SORTED_SMOKE_HEADER_BYTES + (quad_capacity as u64) * SORTED_SMOKE_PARTICLE_STRIDE_BYTES
}

#[inline]
fn next_smoke_quad_capacity(current: usize, needed: usize) -> usize {
    let target = needed.min(MAX_SORTED_SMOKE_PARTICLES);
    let mut cap = current.max(INITIAL_SMOKE_QUAD_CAPACITY);
    while cap < target {
        cap = cap.saturating_mul(2).min(MAX_SORTED_SMOKE_PARTICLES);
    }
    cap
}

/// Registers the embedded `sorted_smoke.wgsl` shader under [`SORTED_SMOKE_SHADER_HANDLE`].
pub(crate) fn register_sorted_smoke_shader(app: &mut App) {
    crate::render::shader_reload::register_embedded_shader(
        app,
        &SORTED_SMOKE_SHADER_HANDLE,
        "sorted_smoke.wgsl",
        "embedded://etgold_client/sorted_smoke.wesl",
        crate::render::shader_reload::ShaderKind::Wesl,
        SORTED_SMOKE_SHADER_SOURCE,
    );
}

/// GPU uniform of [`SortedSmokeMaterial`] (mirrors `SortedSmokeUniform` in `sorted_smoke.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct SortedSmokeUniform {
    /// `x` = cols, `y` = rows, `z` = frame_count, `w` = looping (`1.0` wrap, `0.0` clamp).
    pub grid: Vec4,
    /// `x` = soft_depth_enabled (`0.0`/`1.0`), `y` = `SOFT_DEPTH_SCALE`, `z`/`w` unused.
    pub soft: Vec4,
}

/// Alpha-blended depth-sorted volumetric flipbook billboard material.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct SortedSmokeMaterial {
    #[uniform(0)]
    pub params: SortedSmokeUniform,
    #[texture(1)]
    #[sampler(2)]
    pub atlas: Option<Handle<Image>>,
    #[texture(3)]
    pub scene_depth: Option<Handle<Image>>,
    #[storage(4, read_only)]
    pub particles: Handle<ShaderBuffer>,
}

impl Material for SortedSmokeMaterial {
    fn vertex_shader() -> ShaderRef {
        SORTED_SMOKE_SHADER_HANDLE.into()
    }

    fn fragment_shader() -> ShaderRef {
        SORTED_SMOKE_SHADER_HANDLE.into()
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }

    fn enable_prepass() -> bool {
        false
    }

    fn enable_shadows() -> bool {
        false
    }

    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
        Ok(())
    }
}

/// Persistent static mesh + storage buffer + material + entity handle for one [`SmokeAtlas`] draw
/// batch.
#[derive(Debug, Clone)]
pub(super) struct AtlasRenderBucket {
    pub(super) entity: Entity,
    pub(super) mesh: Handle<Mesh>,
    pub(super) buffer: Handle<ShaderBuffer>,
    pub(super) material: Handle<SortedSmokeMaterial>,
    pub(super) quad_capacity: usize,
    pub(super) gpu_capacity_bytes: u64,
    pub(super) visible: bool,
}

/// Holds the per-atlas mesh entities drawn each frame after back-to-front depth sorting.
#[derive(Resource, Debug, Default)]
pub struct SortedSmokeRenderer {
    pub(super) buckets: [Option<AtlasRenderBucket>; 4],
}

/// Builds a static GPU-only quad mesh for up to `quad_capacity` depth-sorted smoke billboards.
/// Each vertex packs `(particle_idx, corner_x, corner_y)` in `ATTRIBUTE_POSITION` with static
/// `Indices::U16` (`MAX_SORTED_SMOKE_PARTICLES * 4 = 16384 <= 65535`), so `sorted_smoke.wgsl`
/// pulls compact 64-byte per-particle records from `SortedSmokeMaterial::particles` and steady
/// frames never touch `Assets<Mesh>`.
pub(super) fn build_static_quad_mesh(quad_capacity: usize) -> Mesh {
    let cap = quad_capacity.clamp(1, MAX_SORTED_SMOKE_PARTICLES);
    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(cap * 4);
    let mut indices: Vec<u16> = Vec::with_capacity(cap * 6);
    for q in 0..cap {
        let p_idx = q as f32;
        let base = (q * 4) as u16;
        // CCW camera-facing quad: BL, BR, TR, TL.
        positions.extend_from_slice(&[
            [p_idx, -1.0, -1.0],
            [p_idx, 1.0, -1.0],
            [p_idx, 1.0, 1.0],
            [p_idx, -1.0, 1.0],
        ]);
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_indices(Indices::U16(indices));
    mesh
}

/// Allocates the per-atlas GPU particle storage buffer sized for `quad_capacity` records.
pub(super) fn build_smoke_storage_buffer(quad_capacity: usize) -> ShaderBuffer {
    let cap = quad_capacity.clamp(1, MAX_SORTED_SMOKE_PARTICLES);
    let mut buf = ShaderBuffer::new(
        vec![[0.0_f32; 4]; 1 + cap * SORTED_SMOKE_PARTICLE_VEC4S],
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    buf.label = Cow::Borrowed("sorted_smoke_particles");
    buf
}

/// Writes active packed particle records into `buffer` while keeping its GPU `buffer_size` fixed
/// at `gpu_capacity_bytes` so Bevy's `GpuShaderBuffer` updates the GPU buffer in place via
/// `queue.write_buffer` with zero GPU reallocation and zero bind-group invalidation.
fn upload_sorted_smoke_particles(
    buffer: &mut ShaderBuffer,
    records: &[[f32; 4]],
    gpu_capacity_bytes: u64,
) {
    buffer.clear();
    buffer.extend_from_slice(records);
    buffer.resize_buffer(gpu_capacity_bytes);
}

/// `Startup` (after `init_vfx_presets`): spawns the persistent per-atlas billboard mesh entities.
pub fn init_sorted_smoke_renderer_system(
    mut commands: Commands,
    presets: Option<Res<VfxEffectPresets>>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
    mut buffers: Option<ResMut<Assets<ShaderBuffer>>>,
    mut materials: Option<ResMut<Assets<SortedSmokeMaterial>>>,
    mut renderer: ResMut<SortedSmokeRenderer>,
) {
    let (Some(presets), Some(meshes), Some(buffers), Some(materials)) = (
        presets.as_deref(),
        meshes.as_deref_mut(),
        buffers.as_deref_mut(),
        materials.as_deref_mut(),
    ) else {
        return;
    };

    let initial_cap = INITIAL_SMOKE_QUAD_CAPACITY;
    let initial_bytes = smoke_buffer_capacity_bytes(initial_cap);
    for atlas in SmokeAtlas::ALL {
        let grid = atlas.grid();
        let mesh = meshes.add(build_static_quad_mesh(initial_cap));
        let buffer = buffers.add(build_smoke_storage_buffer(initial_cap));
        let material = materials.add(SortedSmokeMaterial {
            params: SortedSmokeUniform {
                grid: Vec4::new(
                    grid.x as f32,
                    grid.y as f32,
                    atlas.frame_count(),
                    if atlas.is_looping() { 1.0 } else { 0.0 },
                ),
                soft: Vec4::new(0.0, SOFT_DEPTH_SCALE, 0.0, 0.0),
            },
            atlas: Some(presets.sprites.handle(atlas.sprite_kind()).clone()),
            scene_depth: None,
            particles: buffer.clone(),
        });
        let entity = commands
            .spawn((
                Name::new(format!("SortedSmoke_{atlas:?}")),
                Mesh3d(mesh.clone()),
                MeshMaterial3d(material.clone()),
                Transform::IDENTITY,
                Visibility::Hidden,
                Aabb::default(),
                NoAutoAabb,
                NoFrustumCulling,
                NotShadowCaster,
                NotShadowReceiver,
            ))
            .id();
        renderer.buckets[atlas.index()] = Some(AtlasRenderBucket {
            entity,
            mesh,
            buffer,
            material,
            quad_capacity: initial_cap,
            gpu_capacity_bytes: initial_bytes,
            visible: false,
        });
    }
}

/// Even with a collision-free centre, a rotated billboard can extend through thin geometry.
/// Each corner can encounter a different face (e.g. floor and wall). Pack each plane as
/// snorm8x4 for the vertex shader, keeping all four in a single 16-byte storage word.
/// The offset is relative to the centre, in units of the billboard's corner radius.
pub(super) fn marker_clip_planes(
    clip: &etgold_physics::ClipMap,
    center: Vec3,
    right: Vec3,
    up: Vec3,
) -> [u32; 4] {
    let start = bevy_to_et_pos(center);
    let et_right = bevy_to_et_pos(right);
    let et_up = bevy_to_et_pos(up);
    // Broad-phase position test: if the billboard's enclosing AABB touches no solid brush/patch,
    // skip all four per-corner ray traces immediately.
    let extents = et_right.abs() + et_up.abs() + glam::Vec3::splat(0.125);
    let probe = clip.box_trace(
        start,
        start,
        -extents,
        extents,
        0,
        etgold_physics::CONTENTS_SOLID,
    );
    if !probe.start_solid && !probe.all_solid && probe.fraction >= 1.0 {
        return [0; 4];
    }
    let radius = (right + up).length().max(1e-4);
    [right + up, right - up, -right + up, -right - up].map(|corner| {
        let hit = clip.box_trace(
            start,
            start + bevy_to_et_pos(corner),
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            etgold_physics::CONTENTS_SOLID,
        );
        if hit.fraction >= 1.0 {
            return 0;
        }
        let normal = et_to_bevy_pos(hit.plane_normal);
        let distance = hit.plane_normal.dot(start - hit.end_pos).max(0.0);
        let mut bytes = [0; 4];
        for (b, n) in bytes.iter_mut().zip(normal.to_array()) {
            *b = (n * 127.0).round() as i8 as u8;
        }
        // Round toward the puff and keep the packed word finite in the f32 staging buffer.
        bytes[3] = (distance / radius * 127.0).min(126.0) as u8;
        u32::from_le_bytes(bytes)
    })
}

/// Like [`marker_clip_planes`], first probing a padded cubic clearance volume around `center` so
/// open-air puffs return `([0; 4], clear_radius)` and skip future traces while drifting or
/// rotating inside that clearance radius.
fn marker_clip_planes_with_clearance(
    clip: &etgold_physics::ClipMap,
    center: Vec3,
    right: Vec3,
    up: Vec3,
) -> ([u32; 4], f32) {
    let start = bevy_to_et_pos(center);
    let corner_radius = (right + up).length().max(1e-4);
    let padded_radius = corner_radius + PYRO_CLIP_CLEARANCE_PAD;
    let pad_extents = glam::Vec3::splat(padded_radius);
    let padded_probe = clip.box_trace(
        start,
        start,
        -pad_extents,
        pad_extents,
        0,
        etgold_physics::CONTENTS_SOLID,
    );
    if !padded_probe.start_solid && !padded_probe.all_solid && padded_probe.fraction >= 1.0 {
        return ([0; 4], padded_radius);
    }
    (marker_clip_planes(clip, center, right, up), 0.0)
}

/// `PostUpdate` (after camera transform propagation and `sync_soft_particle_depth_system`):
/// sorts all active smoke particles back-to-front along the main camera's view-Z axis, uploads
/// compact 64-byte particle records into each atlas's GPU storage buffer without touching the
/// static quad mesh on steady frames, and synchronizes `SoftParticleDepth::image`.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn build_sorted_smoke_meshes_system(
    mut pool: ResMut<SortedSmokePool>,
    mut renderer: ResMut<SortedSmokeRenderer>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
    mut buffers: Option<ResMut<Assets<ShaderBuffer>>>,
    mut materials: Option<ResMut<Assets<SortedSmokeMaterial>>>,
    (time, clock): (
        Option<Res<Time>>,
        Option<Res<crate::render::PresentationClock>>,
    ),
    soft_depth: Option<Res<SoftParticleDepth>>,
    collision: Option<Res<MapCollision>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut vis_query: Query<
        (
            &mut Visibility,
            Option<&mut Aabb>,
            Option<&mut Transform>,
            Option<&mut GlobalTransform>,
        ),
        Without<Camera3d>,
    >,
) {
    if meshes.is_none() || materials.is_none() {
        return;
    }
    // Fast path: when no smoke particles are alive and every bucket is already empty/hidden,
    // skip mut-derefing `buffers`, `pool`, and `renderer` so change detection stays clean.
    if pool.particles.is_empty()
        && renderer
            .buckets
            .iter()
            .all(|b| b.as_ref().is_none_or(|b| !b.visible))
    {
        return;
    }
    let Some(buffers) = buffers.as_deref_mut() else {
        return;
    };

    let (cam_pos, cam_fwd, cam_right, cam_up) = cameras
        .iter()
        .next()
        .map_or((Vec3::ZERO, Vec3::NEG_Z, Vec3::X, Vec3::Y), |gtf| {
            (gtf.translation(), *gtf.forward(), *gtf.right(), *gtf.up())
        });

    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    let now_secs = match (clock.as_deref(), time.as_deref()) {
        (Some(c), _) if c.is_deterministic() => Some(c.elapsed_secs_f64()),
        (_, Some(t)) => Some(t.elapsed_secs_f64()),
        _ => None,
    };
    let depth_img = soft_depth.as_deref().and_then(|d| d.image.clone());
    let soft_enabled = if depth_img.is_some() { 1.0 } else { 0.0 };

    // Partition alive particles by atlas and compute planar camera view-Z depth.
    let pool = &mut *pool;
    for scratch in &mut pool.sort_scratch {
        scratch.clear();
    }
    for (idx, p) in pool.particles.iter().enumerate() {
        // Delayed staged particles wait invisibly until their birth timestamp arrives.
        if p.age < 0.0 {
            continue;
        }
        let depth = (p.pos - cam_pos).dot(cam_fwd);
        let size = p.current_size() * p.current_stretch().max(1.0);
        // Cull puffs strictly behind the camera plane with full radius margin.
        if depth < -size {
            continue;
        }
        pool.sort_scratch[p.atlas.index()].push((depth, p.spawn_id, idx));
    }

    for atlas in SmokeAtlas::ALL {
        let Some(bucket) = renderer.buckets[atlas.index()].as_mut() else {
            continue;
        };

        // Keep material soft-depth binding synced even when toggling Visual Lab live without
        // marking the material asset mutated on steady frames.
        let needs_mat_update = materials
            .as_deref()
            .and_then(|mats| mats.get(&bucket.material))
            .is_some_and(|mat| {
                mat.scene_depth != depth_img || (mat.params.soft.x - soft_enabled).abs() > 0.5
            });
        if needs_mat_update
            && let Some(mut mat) = materials
                .as_deref_mut()
                .and_then(|mats| mats.get_mut(&bucket.material))
        {
            mat.scene_depth = depth_img.clone();
            mat.params.soft.x = soft_enabled;
        }

        let entries = &mut pool.sort_scratch[atlas.index()];
        if entries.is_empty() {
            if bucket.visible {
                bucket.visible = false;
                if let Ok((mut vis, _, _, _)) = vis_query.get_mut(bucket.entity) {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
            continue;
        }

        // Strict back-to-front painter's order (largest view-Z first; older `spawn_id` first on
        // ties).
        entries.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let count = entries.len().min(MAX_SORTED_SMOKE_PARTICLES);
        pool.gpu_particles.clear();
        pool.gpu_particles
            .reserve(1 + count * SORTED_SMOKE_PARTICLE_VEC4S);
        pool.gpu_particles.push([0.0; 4]);

        let mut active_count = 0usize;
        let mut bounds_min = Vec3::splat(f32::INFINITY);
        let mut bounds_max = Vec3::splat(f32::NEG_INFINITY);
        for &(_, _, p_idx) in entries.iter().take(count) {
            let p = &pool.particles[p_idx];
            let half = p.current_size() * 0.5;
            if !half.is_finite() || half <= 1e-4 {
                continue;
            }
            let color = p.current_color();
            if color[3] < 0.004 {
                continue;
            }
            let raw_stretch = p.current_stretch().clamp(0.25, 4.0);
            let (roll, eff_stretch) = if p.align_dir.length_squared() > 1e-4 {
                let dir = p.align_dir.normalize_or_zero();
                let dx = dir.dot(cam_right);
                let dy = dir.dot(cam_up);
                let proj_len = (dx * dx + dy * dy).sqrt().clamp(0.0, 1.0);
                // Foreshorten elongation when viewing nearly along `align_dir` so overhead views
                // show a round plume cross-section with no pole-singularity roll snap.
                let eff_stretch = 1.0 + (raw_stretch - 1.0) * proj_len;
                let roll = if proj_len > 1e-4 {
                    // Align local +Y (the stretched axis) along screen-projected `align_dir`.
                    (-dx).atan2(dy)
                } else {
                    p.current_roll()
                };
                (roll, eff_stretch)
            } else {
                (p.current_roll(), raw_stretch)
            };
            let half_vec = Vec3::splat(half * eff_stretch.max(1.0));
            bounds_min = bounds_min.min(p.pos - half_vec);
            bounds_max = bounds_max.max(p.pos + half_vec);
            let center = p.pos.to_array();
            pool.gpu_particles
                .push([center[0], center[1], center[2], half]);
            pool.gpu_particles.push([
                roll,
                p.current_frame(),
                p.soft_fade_dist,
                eff_stretch.clamp(0.25, 4.0),
            ]);
            pool.gpu_particles.push(color);
            let planes = if matches!(p.kind, SortedSmokeEmitterKind::PyroSmoke)
                && let Some(clip) = clip
            {
                let (s, c) = roll.sin_cos();
                let right = (cam_right * c + cam_up * s) * half;
                let up = (cam_up * c - cam_right * s) * (half * eff_stretch);
                let corner_radius = (right + up).length();
                let pos_tol = (half * 0.06).clamp(0.5, 3.0);
                let pos_tol_sq = pos_tol * pos_tol;
                let basis_tol = (half * 0.08).clamp(0.75, 4.0);
                let basis_tol_sq = basis_tol * basis_tol;
                let cache = &mut pool.clip_caches[p_idx];
                let in_clear_sphere = cache.valid
                    && cache.clear_radius > 0.0
                    && cache.pos.distance(p.pos) + corner_radius <= cache.clear_radius;
                let pos_close = cache.valid && cache.pos.distance_squared(p.pos) <= pos_tol_sq;
                let basis_close = pos_close
                    && cache.right.distance_squared(right) <= basis_tol_sq
                    && cache.up.distance_squared(up) <= basis_tol_sq;
                let throttled_rotation = pos_close
                    && now_secs.is_some_and(|now| {
                        now >= cache.last_eval_secs
                            && now - cache.last_eval_secs < PYRO_CLIP_THROTTLE_SECS
                    });
                if in_clear_sphere || basis_close || throttled_rotation {
                    cache.clip_planes
                } else {
                    let (computed, clear_radius) =
                        marker_clip_planes_with_clearance(clip, p.pos, right, up);
                    cache.valid = true;
                    cache.pos = p.pos;
                    cache.right = right;
                    cache.up = up;
                    cache.clip_planes = computed;
                    cache.clear_radius = clear_radius;
                    cache.last_eval_secs = now_secs.unwrap_or(0.0);
                    computed
                }
            } else {
                [0; 4]
            };
            pool.gpu_particles.push(planes.map(f32::from_bits));
            active_count += 1;
        }

        if active_count == 0 {
            if bucket.visible {
                bucket.visible = false;
                if let Ok((mut vis, _, _, _)) = vis_query.get_mut(bucket.entity) {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
            continue;
        }

        pool.gpu_particles[0][0] = active_count as f32;

        // Grow the static quad mesh and storage buffer high-water mark only on capacity increases
        // (at most 6 doublings from 64 -> 4096 over a session); steady frames never touch `Mesh`.
        if active_count > bucket.quad_capacity {
            bucket.quad_capacity = next_smoke_quad_capacity(bucket.quad_capacity, active_count);
            bucket.gpu_capacity_bytes = smoke_buffer_capacity_bytes(bucket.quad_capacity);
            if let Some(meshes) = meshes.as_deref_mut() {
                let _ = meshes.insert(&bucket.mesh, build_static_quad_mesh(bucket.quad_capacity));
            }
        }

        if let Some(mut buf) = buffers.get_mut(&bucket.buffer) {
            upload_sorted_smoke_particles(&mut buf, &pool.gpu_particles, bucket.gpu_capacity_bytes);
        }

        // Place the bucket entity's transform at the active smoke volume's centre so Bevy's
        // `Transparent3d` back-to-front sort orders smoke against nearby flares, glass, and other
        // transparents at the smoke's live depth instead of the world origin `(0, 0, 0)`. Keep the
        // local `Aabb` tightly enclosing all active puffs around that centre so GPU Hi-Z occlusion
        // culling (`.egw` worlds) tests the exact live world-space smoke volume.
        let center = (bounds_min + bounds_max) * 0.5;
        if let Ok((mut vis, aabb, tf, gtf)) = vis_query.get_mut(bucket.entity) {
            let has_transform = tf.is_some() || gtf.is_some();
            if has_transform && center.is_finite() {
                if let Some(mut tf) = tf {
                    tf.set_if_neq(Transform::from_translation(center));
                }
                if let Some(mut gtf) = gtf {
                    gtf.set_if_neq(GlobalTransform::from_translation(center));
                }
            }
            let live_aabb = if has_transform && center.is_finite() {
                Aabb::from_min_max(bounds_min - center, bounds_max - center)
            } else {
                Aabb::from_min_max(bounds_min, bounds_max)
            };
            if let Some(mut aabb) = aabb {
                aabb.set_if_neq(live_aabb);
            }
            if !bucket.visible {
                bucket.visible = true;
                vis.set_if_neq(Visibility::Inherited);
            }
        } else if !bucket.visible {
            bucket.visible = true;
        }
    }
}
