//! Shared batch types, spawn-point discovery, BSP preprocessing passes, and scoped parallel
//! work-stealing helpers for background map loading.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bevy::camera::primitives::Aabb;
use bevy::prelude::*;
use bevy::tasks::AsyncComputeTaskPool;
use etgold_bsp::{BspFace, BspMap};
use etgold_models::{GlbScene, Md3LodSet};
use etgold_physics::ClipMap;
use etgold_shader::{DeformVertexes, ShaderDef, ShaderLibrary};
use etgold_vfs::Vfs;

use crate::audio::cache::PrefetchedSounds;
use crate::render::bsp_loader::{
    MapPrecacheLists, MeshBatchBuilder, OfflineSpin, PvsCluster, Q3DeformedSurface, StagedImages,
    TextureCache, build_face_cluster_map,
};
use crate::render::characters::CharacterCache;
use crate::render::coords::{et_angles_to_bevy_quat, et_to_bevy_pos};
use crate::render::deluxemap::MapDeluxemaps;
use crate::render::image_quality::{RenderCvarState, StreamSurfaceBound};
use crate::render::lighting::{MapLightmaps, build_map_lightmaps};
use crate::render::material::{
    Q3LightingModel, is_fog_only_shader, lighting_model, map_alpha_mode, material_is_unlit,
};
use crate::render::presets::RenderSettings;
use crate::render::sky::PrefetchedSkyFarbox;
use crate::render::visual_lab::VisualLabFoliageSway;
use crate::render::visual_lab::alpha_shadows::AlphaCutoutShadowBatch;
use crate::render::visual_lab::tinted_glass::TintedGlassProjections;
use crate::render::visual_lab::water_waves::VisualLabWaterWaves;
use crate::render::weapons::WeaponAssetCache;
use crate::vfx::SkyCeilingMap;

/// Choose a sensible initial viewer camera [`Transform`] in Bevy Y-up space from map spawn entities.
#[must_use]
pub fn find_map_spawn_transform(bsp: &BspMap) -> Transform {
    const PREFERRED_CLASSES: [&str; 6] = [
        "info_player_intermission",
        "info_player_deathmatch",
        "team_CTF_bluespawn",
        "team_CTF_redspawn",
        "info_player_start",
        "team_WOLF_objective",
    ];

    for preferred in PREFERRED_CLASSES {
        if let Some(ent) = bsp.entities.iter().find(|e| {
            e.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case(preferred))
        }) && let Some(origin_et) = ent.origin().filter(|o| o.is_finite())
        {
            // Raise eye height slightly above player spawn feet (+48 Quake units).
            let eye_et = origin_et + glam::Vec3::new(0.0, 0.0, 48.0);
            let pos_bevy = et_to_bevy_pos(eye_et);
            if !pos_bevy.is_finite() {
                continue;
            }

            // Intermission cameras in W:ET usually aim at a `target` -> `targetname` entity.
            if let Some(target_name) = ent.get("target")
                && let Some(target_ent) = bsp.entities.iter().find(|e| {
                    e.get("targetname")
                        .is_some_and(|tn| tn.eq_ignore_ascii_case(target_name))
                })
                && let Some(target_et) = target_ent.origin().filter(|t| t.is_finite())
            {
                let look_bevy = et_to_bevy_pos(target_et);
                if look_bevy.is_finite() && (look_bevy - pos_bevy).length_squared() > 1e-6 {
                    let tf = Transform::from_translation(pos_bevy).looking_at(look_bevy, Vec3::Y);
                    if tf.rotation.is_finite() {
                        return tf;
                    }
                }
            }

            let rot_bevy = ent
                .angles()
                .filter(|a| a.is_finite())
                .map(et_angles_to_bevy_quat)
                .filter(|q| q.is_finite())
                .unwrap_or(Quat::IDENTITY);
            return Transform::from_translation(pos_bevy).with_rotation(rot_bevy);
        }
    }

    // Fallback: center of worldspawn bounds slightly elevated.
    if let Some(ws) = bsp.worldspawn_model()
        && ws.mins.is_finite()
        && ws.maxs.is_finite()
    {
        let center_et = (ws.mins + ws.maxs) * 0.5;
        let center_bevy = et_to_bevy_pos(center_et);
        if center_bevy.is_finite() {
            return Transform::from_translation(center_bevy);
        }
    }

    Transform::from_xyz(0.0, 96.0, 256.0).looking_at(Vec3::ZERO, Vec3::Y)
}

/// Inputs of a background map load, snapshotted on the main thread at request time.
pub(in crate::render::bsp_loader) struct MapLoadJob {
    pub(in crate::render::bsp_loader) map_name: String,
    pub(in crate::render::bsp_loader) vfs: Arc<Vfs>,
    pub(in crate::render::bsp_loader) shaders: Arc<ShaderLibrary>,
    pub(in crate::render::bsp_loader) settings: RenderSettings,
    pub(in crate::render::bsp_loader) cvars: RenderCvarState,
    pub(in crate::render::bsp_loader) patch_subdivisions_tier: u8,
    pub(in crate::render::bsp_loader) water_tessellation_tier: u8,
    /// Visual Lab deprecated BSP deluxemaps opt-in.
    pub(in crate::render::bsp_loader) deluxemaps_enabled: bool,
    pub(in crate::render::bsp_loader) textures: TextureCache,
    pub(in crate::render::bsp_loader) images: StagedImages,
    pub(in crate::render::bsp_loader) characters: Option<CharacterCache>,
    pub(in crate::render::bsp_loader) weapons: Option<WeaponAssetCache>,
    /// Server-registered `CS_MODELS`, `CS_SKINS`, `CS_SHADERS`, and `CS_SOUNDS` lists.
    pub(in crate::render::bsp_loader) precache: MapPrecacheLists,
    /// Previously parsed CPU `Md3LodSet`s carried over on the same VFS.
    pub(in crate::render::bsp_loader) cached_gamemodels: HashMap<String, Arc<Md3LodSet>>,
    /// Previously parsed CPU `.glb` overrides carried over on the same VFS.
    pub(in crate::render::bsp_loader) cached_glb_overrides: HashMap<String, Arc<GlbScene>>,
    /// Whether optional `.glb` prop overrides (`cl_modelOverrides`) are enabled.
    pub(in crate::render::bsp_loader) model_overrides: bool,
}

/// One worldspawn batch built off the main thread.
pub(in crate::render::bsp_loader) struct PreparedBatch {
    pub(in crate::render::bsp_loader) name: String,
    pub(in crate::render::bsp_loader) shader_idx: usize,
    pub(in crate::render::bsp_loader) has_lightmap: bool,
    pub(in crate::render::bsp_loader) deluxemap_page: Option<usize>,
    pub(in crate::render::bsp_loader) lightmap: Option<(Handle<Image>, Rect)>,
    pub(in crate::render::bsp_loader) pvs: PvsCluster,
    pub(in crate::render::bsp_loader) mesh: Mesh,
    pub(in crate::render::bsp_loader) sway: Option<VisualLabFoliageSway>,
    pub(in crate::render::bsp_loader) water_waves: Option<VisualLabWaterWaves>,
    pub(in crate::render::bsp_loader) alpha_cutout: Option<AlphaCutoutShadowBatch>,
    pub(in crate::render::bsp_loader) deform: Option<Q3DeformedSurface>,
    pub(in crate::render::bsp_loader) deform_aabb: Option<Aabb>,
    pub(in crate::render::bsp_loader) casts_shadows: bool,
    /// Index into `PreparedMap::shadow_casters` when merged into a `SunShadowCasterBatch`.
    pub(in crate::render::bsp_loader) shadow_caster_group: Option<usize>,
    /// Foliage-only batch, shown / hidden live by `r_drawfoliage`.
    pub(in crate::render::bsp_loader) foliage: bool,
}

/// One `SunShadowCasterBatch` built off the main thread.
pub(in crate::render::bsp_loader) struct PreparedShadowCaster {
    pub(in crate::render::bsp_loader) name: String,
    pub(in crate::render::bsp_loader) mesh: Mesh,
    /// Normalized BSP shader names merged into this caster.
    pub(in crate::render::bsp_loader) shaders: BTreeSet<String>,
}

/// One inline brush submodel part built off the main thread.
pub(in crate::render::bsp_loader) struct PreparedPart {
    pub(in crate::render::bsp_loader) shader_idx: usize,
    pub(in crate::render::bsp_loader) has_lightmap: bool,
    pub(in crate::render::bsp_loader) deluxemap_page: Option<usize>,
    pub(in crate::render::bsp_loader) lightmap: Option<Handle<Image>>,
    pub(in crate::render::bsp_loader) lightmap_uv_rect: Rect,
    pub(in crate::render::bsp_loader) mesh: Mesh,
    pub(in crate::render::bsp_loader) deform: Option<Q3DeformedSurface>,
    pub(in crate::render::bsp_loader) deform_aabb: Option<Aabb>,
    pub(in crate::render::bsp_loader) casts_shadows: bool,
    pub(in crate::render::bsp_loader) shadow_only: bool,
    pub(in crate::render::bsp_loader) is_liquid_submodel: bool,
}

/// Initial placement of an inline brush entity.
pub(in crate::render::bsp_loader) struct PreparedPlacement {
    pub(in crate::render::bsp_loader) model_idx: usize,
    pub(in crate::render::bsp_loader) transform: Transform,
    pub(in crate::render::bsp_loader) static_pvs: Option<PvsCluster>,
    pub(in crate::render::bsp_loader) initially_visible: bool,
    pub(in crate::render::bsp_loader) spin: Option<OfflineSpin>,
}

/// Everything a background map load produced; applied by `commit_prepared_map`.
pub(in crate::render::bsp_loader) struct PreparedMap {
    pub(in crate::render::bsp_loader) map_name: String,
    pub(in crate::render::bsp_loader) vfs: Arc<Vfs>,
    pub(in crate::render::bsp_loader) bsp: Arc<BspMap>,
    pub(in crate::render::bsp_loader) shaders: Arc<ShaderLibrary>,
    pub(in crate::render::bsp_loader) settings: RenderSettings,
    pub(in crate::render::bsp_loader) weather: crate::vfx::WeatherKind,
    pub(in crate::render::bsp_loader) ceiling: SkyCeilingMap,
    pub(in crate::render::bsp_loader) clip: Arc<ClipMap>,
    pub(in crate::render::bsp_loader) lightmaps: MapLightmaps,
    pub(in crate::render::bsp_loader) deluxemaps: MapDeluxemaps,
    pub(in crate::render::bsp_loader) textures: TextureCache,
    pub(in crate::render::bsp_loader) images: StagedImages,
    pub(in crate::render::bsp_loader) world_batches: Vec<PreparedBatch>,
    pub(in crate::render::bsp_loader) shadow_casters: Vec<PreparedShadowCaster>,
    pub(in crate::render::bsp_loader) inline_parts: Vec<(usize, Vec<PreparedPart>)>,
    pub(in crate::render::bsp_loader) placements: Vec<PreparedPlacement>,
    pub(in crate::render::bsp_loader) sky_clusters: Vec<i32>,
    pub(in crate::render::bsp_loader) sky_farbox: Option<PrefetchedSkyFarbox>,
    pub(in crate::render::bsp_loader) foliage_instances: usize,
    pub(in crate::render::bsp_loader) water_batches: usize,
    pub(in crate::render::bsp_loader) water_surface_batches: usize,
    pub(in crate::render::bsp_loader) water_subdivided_vertices: usize,
    pub(in crate::render::bsp_loader) alpha_shadow_batches: usize,
    pub(in crate::render::bsp_loader) tinted_glass: TintedGlassProjections,
    pub(in crate::render::bsp_loader) spawn_transform: Transform,
    pub(in crate::render::bsp_loader) characters: Option<CharacterCache>,
    pub(in crate::render::bsp_loader) weapons: Option<WeaponAssetCache>,
    pub(in crate::render::bsp_loader) prefetched_gamemodels: HashMap<String, Arc<Md3LodSet>>,
    pub(in crate::render::bsp_loader) prefetched_glb_overrides: HashMap<String, Arc<GlbScene>>,
    pub(in crate::render::bsp_loader) prefetched_models_vfs_sig: u64,
    pub(in crate::render::bsp_loader) prefetched_sounds: PrefetchedSounds,
    pub(in crate::render::bsp_loader) script_initial_state:
        Arc<crate::render::map_script::MapScriptInitialState>,
    /// Per-normalized-texture localized world surface bounding spheres + PVS clusters for HD
    /// texture mip streaming.
    pub(in crate::render::bsp_loader) stream_bounds: HashMap<String, Vec<StreamSurfaceBound>>,
    /// ETGold World render inputs (`.egw` maps only).
    pub(in crate::render::bsp_loader) egw: Option<Arc<crate::render::egw_world::EgwWorldAssets>>,
    /// `.script` `remapshader` targets resolved off-thread during `prepare_map`.
    pub(in crate::render::bsp_loader) prewarm_remaps:
        Option<crate::render::shader_remap::PreparedMapRemaps>,
}

/// Maximum worker threads used by a background map-load phase.
pub(super) const MAX_LOAD_WORKER_THREADS: usize = 16;

/// Target micro-batch size for dynamic work-stealing in [`parallel_map_chunks`].
pub(super) const PARALLEL_CHUNK_SIZE: usize = 4;

/// Computes the off-ECS worker thread count for background map loading on a machine with
/// `total_cores` logical CPUs, leaving `ComputeTaskPool` (up to 4 threads) and the main thread
/// free so ECS frames never stall.
pub(super) fn load_worker_threads_for_cores(total_cores: usize) -> usize {
    if total_cores <= 1 {
        return 1;
    }
    let compute_threads = (total_cores / 2).clamp(1, 4);
    total_cores
        .saturating_sub(compute_threads)
        .saturating_sub(1)
        .clamp(2, MAX_LOAD_WORKER_THREADS)
}

/// Off-ECS worker count for background map-load scopes.
///
/// Mirrors the sized [`AsyncComputeTaskPool`] when initialized, or derives the same machine count
/// from `std::thread::available_parallelism` in minimal/headless worlds without touching
/// `ComputeTaskPool`.
pub(super) fn load_worker_threads() -> usize {
    if let Some(pool) = AsyncComputeTaskPool::try_get() {
        return pool.thread_num().clamp(1, MAX_LOAD_WORKER_THREADS);
    }
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    load_worker_threads_for_cores(cores)
}

pub(super) fn join_scoped<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
    match handle.join() {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Splits `items` into small micro-batches (up to [`PARALLEL_CHUNK_SIZE`] items) and runs `f`
/// across up to `max_workers` scoped OS threads via dynamic `AtomicUsize` work-stealing,
/// preserving exact input order.
///
/// Leaves Bevy's `ComputeTaskPool` 100% free for ECS systems and is safe to nest inside
/// background map-load scopes without risking executor-ticker deadlocks or panics.
pub(in crate::render::bsp_loader) fn parallel_map_chunks<T: Send, R: Send>(
    items: Vec<T>,
    max_workers: usize,
    f: impl Fn(Vec<T>) -> Vec<R> + Sync,
) -> Vec<R> {
    if items.is_empty() {
        return Vec::new();
    }
    let workers = max_workers.clamp(1, items.len());
    if workers <= 1 || items.len() <= 2 {
        return f(items);
    }

    let chunk_size = (items.len() / (workers * 2)).clamp(1, PARALLEL_CHUNK_SIZE);
    let mut batches: Vec<Mutex<Option<Vec<T>>>> =
        Vec::with_capacity(items.len().div_ceil(chunk_size));
    let mut iter = items.into_iter();
    loop {
        let batch: Vec<T> = iter.by_ref().take(chunk_size).collect();
        if batch.is_empty() {
            break;
        }
        batches.push(Mutex::new(Some(batch)));
    }
    let batch_count = batches.len();
    let results: Vec<Mutex<Option<Vec<R>>>> = (0..batch_count).map(|_| Mutex::new(None)).collect();
    let next_batch = AtomicUsize::new(0);
    let active_workers = workers.min(batch_count);

    let worker_loop = || {
        loop {
            let idx = next_batch.fetch_add(1, Ordering::Relaxed);
            if idx >= batch_count {
                break;
            }
            let batch = batches[idx]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(batch) = batch {
                let out = f(batch);
                *results[idx]
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(out);
            }
        }
    };
    let worker_ref = &worker_loop;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(active_workers.saturating_sub(1));
        for _ in 1..active_workers {
            handles.push(scope.spawn(worker_ref));
        }
        worker_ref();
        for handle in handles {
            join_scoped(handle);
        }
    });

    let mut chunks: Vec<Vec<R>> = Vec::with_capacity(batch_count);
    let mut total = 0usize;
    for slot in results {
        if let Some(chunk) = slot
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            total += chunk.len();
            chunks.push(chunk);
        }
    }
    let mut out = Vec::with_capacity(total);
    for chunk in chunks {
        out.extend(chunk);
    }
    out
}

/// Returns `true` when `shader` should not cast sun/point-light shadows (translucent,
/// additive/multiplicative, decal/`polygonOffset`, sky, fullbright, water, glass, fog-only, or
/// `nodraw`).
#[must_use]
pub(crate) fn should_skip_shadow_caster(shader: &ShaderDef, has_lightmap: bool) -> bool {
    shader.is_nodraw()
        || matches!(
            map_alpha_mode(shader),
            AlphaMode::Add | AlphaMode::Multiply | AlphaMode::Blend | AlphaMode::Premultiplied
        )
        || shader.polygon_offset
        || shader.is_sky()
        || matches!(
            lighting_model(shader, has_lightmap),
            Q3LightingModel::Fullbright
        )
        || shader.pbr_hint.is_water
        || shader.pbr_hint.is_glass
        || is_fog_only_shader(shader)
}

/// Shader lookup and batch settings shared by worldspawn and inline submodel batching.
pub(in crate::render::bsp_loader) struct BatchContext<'a> {
    pub(in crate::render::bsp_loader) bsp: &'a BspMap,
    /// Library definition of every BSP shader, borrowed instead of cloned.
    pub(in crate::render::bsp_loader) shader_defs: &'a [Cow<'a, ShaderDef>],
    pub(in crate::render::bsp_loader) lightmaps: &'a MapLightmaps,
    pub(in crate::render::bsp_loader) overbright: f32,
    pub(in crate::render::bsp_loader) patch_subdivisions: usize,
    /// Tangents only feed normal / height maps, which exist only with procedural PBR maps.
    pub(in crate::render::bsp_loader) want_tangents: bool,
    /// Worker budget for parallel world/inline mesh building.
    pub(in crate::render::bsp_loader) parallel_workers: usize,
}

impl BatchContext<'_> {
    /// Drawable shader of `face` (`None` for invalid shader indices and skipped faces).
    pub(in crate::render::bsp_loader) fn face_shader(
        &self,
        face: &BspFace,
    ) -> Option<(usize, &ShaderDef)> {
        let shader_idx = usize::try_from(face.shader_num).ok()?;
        let def = self.shader_defs.get(shader_idx).map(|d| &**d)?;
        Some((shader_idx, def))
    }

    /// Empty batch for `shader`. Tangents are skipped on water, fog-only, CPU-deformed, and
    /// unlit batches: they never sample normal / height maps, and skipping them saves MikkTSpace
    /// CPU time and `VERTEX_TANGENTS` pipeline permutations.
    pub(in crate::render::bsp_loader) fn new_builder(
        &self,
        shader: &ShaderDef,
        has_lightmap: bool,
    ) -> MeshBatchBuilder {
        let mut builder = MeshBatchBuilder::for_shader(shader, has_lightmap, self.overbright);
        builder.patch_subdivisions = self.patch_subdivisions;
        builder.want_tangents = self.want_tangents
            && !shader.pbr_hint.is_water
            && !is_fog_only_shader(shader)
            && builder.deform.is_none()
            && !material_is_unlit(shader, has_lightmap);
        builder
    }
}

/// Takes the CPU `deformVertexes` capture of `builder` with its conservative mesh-space bounds.
pub(in crate::render::bsp_loader) fn take_deform(
    builder: &mut MeshBatchBuilder,
    deforms: Option<Vec<DeformVertexes>>,
) -> (Option<Q3DeformedSurface>, Option<Aabb>) {
    let aabb = deforms
        .as_deref()
        .and_then(|deforms| builder.deform_aabb(deforms));
    let surface = builder
        .deform
        .take()
        .zip(deforms)
        .map(|(capture, deforms)| Q3DeformedSurface::from_capture(deforms, capture));
    (surface, aabb)
}

/// Independent BSP preprocessing passes, run concurrently across bounded off-ECS load worker
/// threads: weather ceiling map, collision [`ClipMap`], face-to-PVS-cluster table and lightmap
/// atlas.
pub(super) fn run_bsp_passes(
    bsp: &BspMap,
    vfs: &Vfs,
    shaders: &ShaderLibrary,
    map_name: &str,
    overbright: f32,
    images: &mut StagedImages,
) -> (
    SkyCeilingMap,
    Arc<ClipMap>,
    Vec<BTreeSet<i32>>,
    MapLightmaps,
) {
    // Always rasterize `SkyCeilingMap` so HDR Sky IBL shelter masking suppresses outdoor sky
    // reflections inside bunkers/tunnels on both dry and weather maps.
    let ceiling = || {
        SkyCeilingMap::from_bsp_with_shaders(bsp, Some(shaders), crate::vfx::DEFAULT_SKY_CELL_SIZE)
    };
    let clip = || Arc::new(ClipMap::from_bsp(bsp));
    let workers = load_worker_threads();
    if workers <= 1 {
        let (ceiling, clip, clusters) = (ceiling(), clip(), build_face_cluster_map(bsp));
        let lightmaps = build_map_lightmaps(bsp, vfs, map_name, images, overbright);
        return (ceiling, clip, clusters, lightmaps);
    }
    let mut lm_images = images.fork();
    let (ceiling_out, clip_out, clusters_out, lightmaps_out) = std::thread::scope(|scope| {
        if workers >= 4 {
            let ceiling_h = scope.spawn(ceiling);
            let clip_h = scope.spawn(clip);
            let clusters_h = scope.spawn(|| build_face_cluster_map(bsp));
            let lightmaps = build_map_lightmaps(bsp, vfs, map_name, &mut lm_images, overbright);
            (
                join_scoped(ceiling_h),
                join_scoped(clip_h),
                join_scoped(clusters_h),
                lightmaps,
            )
        } else {
            let lm_ref = &mut lm_images;
            let heavy_h = scope.spawn(move || {
                let lightmaps = build_map_lightmaps(bsp, vfs, map_name, lm_ref, overbright);
                let clip = clip();
                (clip, lightmaps)
            });
            let ceiling = ceiling();
            let clusters = build_face_cluster_map(bsp);
            let (clip, lightmaps) = join_scoped(heavy_h);
            (ceiling, clip, clusters, lightmaps)
        }
    });
    images.extend(lm_images);
    (ceiling_out, clip_out, clusters_out, lightmaps_out)
}
