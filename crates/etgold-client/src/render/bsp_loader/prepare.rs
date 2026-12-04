//! Worker half of a map load (#211): BSP preprocessing, mesh batching, inline models, model
//! prefetch and texture decoding into a [`PreparedMap`], off the main thread.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bevy::asset::AssetId;
use bevy::camera::primitives::Aabb;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::tasks::AsyncComputeTaskPool;
use etgold_bsp::{BspFace, BspMap};
use etgold_models::{
    GlbLimits, GlbScene, Md3LodSet, MdsModel, SkinMapping, glb_override_path, mesh_path_candidates,
};
use etgold_physics::ClipMap;
use etgold_shader::{DeformVertexes, MapSource, ShaderDef, ShaderLibrary, normalize_shader_name};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::inline_models::{inline_placements, prepare_inline_models};
use super::{
    MapPrecacheLists, MeshBatchBuilder, OfflineSpin, PvsCluster, Q3DeformedSurface, StagedImages,
    TextureCache, build_face_cluster_map, decode_rgba_from_vfs, load_shader_textures,
    only_cache_holds, placed_bounds_et, vfs_content_signature,
};
use crate::audio::cache::{
    PrefetchedSounds, collect_map_precache_sound_paths, prefetch_sounds_from_vfs,
};
use crate::render::characters::CharacterCache;
use crate::render::coords::{et_angles_to_bevy_quat, et_to_bevy_pos};
use crate::render::deluxemap::{MapDeluxemaps, build_map_deluxemaps};
use crate::render::image_quality::{RenderCvarState, StreamSurfaceBound, TextureLoadFlags};
use crate::render::lighting::{MapLightmaps, build_map_lightmaps};
use crate::render::material::{
    Q3LightingModel, is_fog_only_shader, lighting_model, map_alpha_mode, material_is_unlit,
    plan_stage_layers, primary_diffuse_stage, stage_texture_frames,
};
use crate::render::presets::RenderSettings;
use crate::render::shader_remap::{
    PrewarmRemapTarget, resolve_script_remap_targets, scan_map_script_remaps,
    stash_prepared_map_remaps,
};
use crate::render::sky::PrefetchedSkyFarbox;
use crate::render::visual_lab::alpha_shadows::AlphaCutoutShadowBatch;
use crate::render::visual_lab::tinted_glass::{
    TintedGlassProjections, evaluate_tinted_glass_color, evaluate_tinted_glass_color_rgba,
    extract_tinted_glass_projections, is_translucent_glass_shader,
};
use crate::render::visual_lab::water_waves::VisualLabWaterWaves;
use crate::render::visual_lab::{VisualLabFoliageSway, adaptive_patch_subdivisions};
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

mod world;

use world::StreamCells;
pub(super) use world::prepare_world;

/// Inputs of a background map load, snapshotted on the main thread at request time.
pub(super) struct MapLoadJob {
    pub(super) map_name: String,
    pub(super) vfs: Arc<Vfs>,
    pub(super) shaders: Arc<ShaderLibrary>,
    pub(super) settings: RenderSettings,
    pub(super) cvars: RenderCvarState,
    pub(super) patch_subdivisions_tier: u8,
    pub(super) water_tessellation_tier: u8,
    /// Visual Lab deprecated BSP deluxemaps opt-in (#9).
    pub(super) deluxemaps_enabled: bool,
    pub(super) textures: TextureCache,
    pub(super) images: StagedImages,
    pub(super) characters: Option<CharacterCache>,
    pub(super) weapons: Option<WeaponAssetCache>,
    /// Server-registered `CS_MODELS`, `CS_SKINS`, `CS_SHADERS`, and `CS_SOUNDS` lists (#111).
    pub(super) precache: MapPrecacheLists,
    /// Previously parsed CPU `Md3LodSet`s carried over on the same VFS (#111).
    pub(super) cached_gamemodels: HashMap<String, Arc<Md3LodSet>>,
    /// Previously parsed CPU `.glb` overrides carried over on the same VFS (#111).
    pub(super) cached_glb_overrides: HashMap<String, Arc<GlbScene>>,
    /// Whether optional `.glb` prop overrides (`cl_modelOverrides`) are enabled.
    pub(super) model_overrides: bool,
}

/// One worldspawn batch built off the main thread.
pub(super) struct PreparedBatch {
    pub(super) name: String,
    pub(super) shader_idx: usize,
    pub(super) has_lightmap: bool,
    pub(super) deluxemap_page: Option<usize>,
    pub(super) lightmap: Option<(Handle<Image>, Rect)>,
    pub(super) pvs: PvsCluster,
    pub(super) mesh: Mesh,
    pub(super) sway: Option<VisualLabFoliageSway>,
    pub(super) water_waves: Option<VisualLabWaterWaves>,
    pub(super) alpha_cutout: Option<AlphaCutoutShadowBatch>,
    pub(super) deform: Option<Q3DeformedSurface>,
    pub(super) deform_aabb: Option<Aabb>,
    pub(super) casts_shadows: bool,
    /// Index into `PreparedMap::shadow_casters` when merged into a [`SunShadowCasterBatch`] (#359).
    pub(super) shadow_caster_group: Option<usize>,
    /// Foliage-only batch, shown / hidden live by `r_drawfoliage` ([`FoliageBatch`]).
    pub(super) foliage: bool,
}

/// One [`SunShadowCasterBatch`] built off the main thread.
pub(super) struct PreparedShadowCaster {
    pub(super) name: String,
    pub(super) mesh: Mesh,
    /// Normalized BSP shader names merged into this caster (#359).
    pub(super) shaders: BTreeSet<String>,
}

/// One inline brush submodel part built off the main thread.
pub(super) struct PreparedPart {
    pub(super) shader_idx: usize,
    pub(super) has_lightmap: bool,
    pub(super) deluxemap_page: Option<usize>,
    pub(super) lightmap: Option<Handle<Image>>,
    pub(super) lightmap_uv_rect: Rect,
    pub(super) mesh: Mesh,
    pub(super) deform: Option<Q3DeformedSurface>,
    pub(super) deform_aabb: Option<Aabb>,
    pub(super) casts_shadows: bool,
    pub(super) shadow_only: bool,
    pub(super) is_liquid_submodel: bool,
}

/// Initial placement of an inline brush entity.
pub(super) struct PreparedPlacement {
    pub(super) model_idx: usize,
    pub(super) transform: Transform,
    pub(super) static_pvs: Option<PvsCluster>,
    pub(super) initially_visible: bool,
    pub(super) spin: Option<OfflineSpin>,
}

/// Everything a background map load produced; applied by [`commit_prepared_map`].
pub(super) struct PreparedMap {
    pub(super) map_name: String,
    pub(super) vfs: Arc<Vfs>,
    pub(super) bsp: Arc<BspMap>,
    pub(super) shaders: Arc<ShaderLibrary>,
    pub(super) settings: RenderSettings,
    pub(super) weather: crate::vfx::WeatherKind,
    pub(super) ceiling: crate::vfx::SkyCeilingMap,
    pub(super) clip: Arc<ClipMap>,
    pub(super) lightmaps: MapLightmaps,
    pub(super) deluxemaps: MapDeluxemaps,
    pub(super) textures: TextureCache,
    pub(super) images: StagedImages,
    pub(super) world_batches: Vec<PreparedBatch>,
    pub(super) shadow_casters: Vec<PreparedShadowCaster>,
    pub(super) inline_parts: Vec<(usize, Vec<PreparedPart>)>,
    pub(super) placements: Vec<PreparedPlacement>,
    pub(super) sky_clusters: Vec<i32>,
    pub(super) sky_farbox: Option<PrefetchedSkyFarbox>,
    pub(super) foliage_instances: usize,
    pub(super) water_batches: usize,
    pub(super) water_surface_batches: usize,
    pub(super) water_subdivided_vertices: usize,
    pub(super) alpha_shadow_batches: usize,
    pub(super) tinted_glass: TintedGlassProjections,
    pub(super) spawn_transform: Transform,
    pub(super) characters: Option<CharacterCache>,
    pub(super) weapons: Option<WeaponAssetCache>,
    pub(super) prefetched_gamemodels: HashMap<String, Arc<Md3LodSet>>,
    pub(super) prefetched_glb_overrides: HashMap<String, Arc<GlbScene>>,
    pub(super) prefetched_models_vfs_sig: u64,
    pub(super) prefetched_sounds: PrefetchedSounds,
    pub(super) script_initial_state: Arc<crate::render::map_script::MapScriptInitialState>,
    /// Per-normalized-texture localized world surface bounding spheres + PVS clusters for HD
    /// texture mip streaming (`#18`).
    pub(super) stream_bounds: HashMap<String, Vec<StreamSurfaceBound>>,
    /// ETGold World render inputs (`.egw` maps only).
    pub(super) egw: Option<Arc<crate::render::egw_world::EgwWorldAssets>>,
}

/// Maximum number of parsed CPU `Md3LodSet` / `GlbScene` entries retained across map switches on
/// the same VFS before trimming back to the current map's active set (#111).
const MAX_RETAINED_CPU_MODELS: usize = 512;

/// Maximum worker threads used by a background map-load phase (#109).
const MAX_LOAD_WORKER_THREADS: usize = 16;

/// Target micro-batch size for dynamic work-stealing in [`parallel_map_chunks`] (#109).
const PARALLEL_CHUNK_SIZE: usize = 4;

/// Computes the off-ECS worker thread count for background map loading on a machine with
/// `total_cores` logical CPUs, leaving `ComputeTaskPool` (up to 4 threads) and the main thread
/// free so ECS frames never stall (#109).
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

/// Off-ECS worker count for background map-load scopes (#109).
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

fn join_scoped<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
    match handle.join() {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Splits `items` into small micro-batches (up to [`PARALLEL_CHUNK_SIZE`] items) and runs `f`
/// across up to `max_workers` scoped OS threads via dynamic `AtomicUsize` work-stealing,
/// preserving exact input order (#109).
///
/// Leaves Bevy's `ComputeTaskPool` 100% free for ECS systems and is safe to nest inside
/// background map-load scopes without risking executor-ticker deadlocks or panics.
pub(super) fn parallel_map_chunks<T: Send, R: Send>(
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
/// `nodraw`, #213/#358/#359).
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
pub(super) struct BatchContext<'a> {
    pub(super) bsp: &'a BspMap,
    /// Library definition of every BSP shader, borrowed instead of cloned (#211).
    pub(super) shader_defs: &'a [Cow<'a, ShaderDef>],
    pub(super) lightmaps: &'a MapLightmaps,
    pub(super) overbright: f32,
    pub(super) patch_subdivisions: usize,
    /// Tangents only feed normal / height maps, which exist only with procedural PBR maps.
    pub(super) want_tangents: bool,
    /// Worker budget for parallel world/inline mesh building (#109).
    pub(super) parallel_workers: usize,
}

impl BatchContext<'_> {
    /// Drawable shader of `face` (`None` for invalid shader indices and skipped faces).
    pub(super) fn face_shader(&self, face: &BspFace) -> Option<(usize, &ShaderDef)> {
        let shader_idx = usize::try_from(face.shader_num).ok()?;
        let def = self.shader_defs.get(shader_idx).map(|d| &**d)?;
        Some((shader_idx, def))
    }

    /// Empty batch for `shader`. Tangents are skipped on water, fog-only (#358), CPU-deformed
    /// (#373) and unlit batches: they never sample normal / height maps, and skipping them saves
    /// MikkTSpace CPU time and `VERTEX_TANGENTS` pipeline permutations.
    pub(super) fn new_builder(&self, shader: &ShaderDef, has_lightmap: bool) -> MeshBatchBuilder {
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
pub(super) fn take_deform(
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

/// Worker half of a map load: everything that does not need the ECS world.
pub(super) fn prepare_map(job: MapLoadJob) -> Option<PreparedMap> {
    let t_start = std::time::Instant::now();
    let MapLoadJob {
        map_name,
        vfs,
        shaders,
        settings,
        cvars,
        patch_subdivisions_tier,
        water_tessellation_tier,
        deluxemaps_enabled,
        mut textures,
        mut images,
        mut characters,
        mut weapons,
        precache,
        cached_gamemodels,
        cached_glb_overrides,
        model_overrides,
    } = job;
    let prefetched_models_vfs_sig = vfs_content_signature(&vfs);

    // An ETGold World (`maps/<name>.egw`) takes precedence like on the Native server: it loads
    // as a geometry-free BSP stand-in (entities + model bounds) whose collision and scene come
    // from the EGW world (#58).
    let egw = crate::render::egw_world::load_egw_world(&vfs, &map_name);
    let mut bsp = if let Some((assets, _)) = &egw {
        Arc::new(BspMap::from_egw_manifest(&assets.manifest))
    } else {
        match BspMap::load_from_vfs(&vfs, &map_name) {
            Ok(map) => Arc::new(map),
            Err(err) => {
                tracing::error!(map = %map_name, error = %err, "failed to load BSP map");
                return None;
            }
        }
    };

    // Map weather (`worldspawn` "atmosphere", e.g. radar `T=RAIN,...`) and the roof-clipping
    // ceiling map used by the rain / snow particles in `vfx::weather`.
    let weather = crate::vfx::detect_map_weather(&bsp);
    if weather != crate::vfx::WeatherKind::None {
        tracing::info!(map = %map_name, ?weather, "map weather enabled");
    }
    let (ceiling, clip, face_clusters, lightmaps) = run_bsp_passes(
        &bsp,
        &vfs,
        &shaders,
        &map_name,
        settings.lightmap_overbright,
        &mut images,
    );
    let (egw, clip) = match egw {
        Some((assets, world)) => (
            Some(Arc::new(assets)),
            Arc::new(ClipMap::from_egw(Arc::new(world))),
        ),
        None => (None, clip),
    };
    // The decoded pages own the lightmap texels now; drop the raw RGB8 lump (#214).
    if let Some(map) = Arc::get_mut(&mut bsp) {
        map.lightmaps = Vec::new();
    }
    // Deprecated opt-in (#9): only synthesize/load BSP deluxemaps when explicitly enabled via
    // Visual Lab -> Deprecated (`r_expEnabled 1` + `r_expDeluxemaps 1`).
    let deluxemaps = if deluxemaps_enabled {
        let deluxe_home = (!vfs.config().home_path.as_os_str().is_empty())
            .then_some(vfs.config().home_path.as_path());
        build_map_deluxemaps(
            &bsp,
            &clip,
            &shaders,
            &lightmaps,
            &map_name,
            deluxe_home,
            &mut images,
        )
    } else {
        MapDeluxemaps::default()
    };

    let shader_defs: Vec<Cow<'_, ShaderDef>> = bsp
        .shaders
        .iter()
        .map(|s| shaders.get_or_default_cow(&s.name))
        .collect();
    let total_load_workers = load_worker_threads();
    let world_workers = if total_load_workers <= 2 {
        1
    } else {
        total_load_workers.div_ceil(2)
    };
    let model_workers = total_load_workers.saturating_sub(world_workers).max(1);
    let ctx = BatchContext {
        bsp: &bsp,
        shader_defs: &shader_defs,
        lightmaps: &lightmaps,
        overbright: settings.lightmap_overbright,
        patch_subdivisions: adaptive_patch_subdivisions(&bsp, patch_subdivisions_tier),
        want_tangents: settings.profile().procedural_normals,
        parallel_workers: world_workers,
    };

    let t_pre = t_start.elapsed().as_millis();
    // ET bakes the `r_drawfoliage` height scale at load; `0` only hides foliage (per frame).
    let foliage_scale = if cvars.draw_foliage > 0.0 {
        cvars.draw_foliage
    } else {
        1.0
    };
    // Overlap BSP mesh/inline-model batching, map-script initial state evaluation (plus
    // `remapshader` target discovery, #98), gamestate sound precaching (#111), and
    // character/weapon/gamemodel/`CS_MODELS` prefetching across bounded off-ECS load worker
    // threads so `ComputeTaskPool` stays free for ECS frames (#109).
    let (
        world,
        material_keys,
        inline_parts,
        (script_initial_state, script_remaps, prefetched_sounds),
        prefetched_models,
    ) = if total_load_workers > 1 {
        std::thread::scope(|scope| {
            let script_h = if total_load_workers >= 3 {
                Some(scope.spawn(|| {
                    let initial = Arc::new(crate::render::map_script::evaluate_map_initial_state(
                        &bsp,
                        &map_name,
                        Some(&vfs),
                    ));
                    let remaps = scan_map_script_remaps(&vfs, &map_name);
                    let sound_paths = collect_map_precache_sound_paths(
                        &vfs,
                        &map_name,
                        &precache.cs_sounds,
                        None,
                    );
                    let sounds = prefetch_sounds_from_vfs(&vfs, &sound_paths);
                    (initial, remaps, sounds)
                }))
            } else {
                None
            };
            let models_h = scope.spawn(|| {
                let script_inline = if total_load_workers < 3 {
                    let initial = Arc::new(crate::render::map_script::evaluate_map_initial_state(
                        &bsp,
                        &map_name,
                        Some(&vfs),
                    ));
                    let remaps = scan_map_script_remaps(&vfs, &map_name);
                    let sound_paths = collect_map_precache_sound_paths(
                        &vfs,
                        &map_name,
                        &precache.cs_sounds,
                        None,
                    );
                    let sounds = prefetch_sounds_from_vfs(&vfs, &sound_paths);
                    Some((initial, remaps, sounds))
                } else {
                    None
                };
                let models = prefetch_models(
                    ModelPrefetchInput {
                        bsp: &bsp,
                        vfs: &vfs,
                        precache: &precache,
                        cached_gamemodels,
                        cached_glb_overrides,
                        model_overrides,
                        max_workers: model_workers,
                    },
                    characters.as_mut(),
                    weapons.as_mut(),
                );
                (script_inline, models)
            });
            let mut world =
                prepare_world(&ctx, &face_clusters, foliage_scale, water_tessellation_tier);
            let mut material_keys = std::mem::take(&mut world.material_keys);
            let inline_parts = prepare_inline_models(&ctx, &mut material_keys);
            let (script_inline, models) = join_scoped(models_h);
            let script = match (script_h, script_inline) {
                (Some(h), _) => join_scoped(h),
                (None, Some(s)) => s,
                (None, None) => unreachable!("script task runs in one branch"),
            };
            (world, material_keys, inline_parts, script, models)
        })
    } else {
        let mut world = prepare_world(&ctx, &face_clusters, foliage_scale, water_tessellation_tier);
        let mut material_keys = std::mem::take(&mut world.material_keys);
        let inline_parts = prepare_inline_models(&ctx, &mut material_keys);
        let script_initial_state = Arc::new(crate::render::map_script::evaluate_map_initial_state(
            &bsp,
            &map_name,
            Some(&vfs),
        ));
        let script_remaps = scan_map_script_remaps(&vfs, &map_name);
        let sound_paths =
            collect_map_precache_sound_paths(&vfs, &map_name, &precache.cs_sounds, None);
        let prefetched_sounds = prefetch_sounds_from_vfs(&vfs, &sound_paths);
        let models = prefetch_models(
            ModelPrefetchInput {
                bsp: &bsp,
                vfs: &vfs,
                precache: &precache,
                cached_gamemodels,
                cached_glb_overrides,
                model_overrides,
                max_workers: 1,
            },
            characters.as_mut(),
            weapons.as_mut(),
        );
        (
            world,
            material_keys,
            inline_parts,
            (script_initial_state, script_remaps, prefetched_sounds),
            models,
        )
    };
    let PrefetchedModels {
        shader_names: model_shader_names,
        gamemodels: prefetched_gamemodels,
        glb_overrides: prefetched_glb_overrides,
    } = prefetched_models;
    let placements = inline_placements(&bsp, &script_initial_state, &inline_parts);
    let prewarm_remaps = resolve_script_remap_targets(
        &script_remaps,
        &shaders,
        &bsp,
        &material_keys,
        &model_shader_names,
    );
    let t_models = t_start.elapsed().as_millis();
    let (sky_farbox, glass_diffuse_ids) = decode_map_textures(
        &MapTextureSources {
            bsp: &bsp,
            vfs: &vfs,
            shaders: &shaders,
            settings: &settings,
            shader_defs: &shader_defs,
            material_keys: &material_keys,
        },
        model_shader_names,
        &prewarm_remaps.targets,
        &mut textures,
        &mut images,
    );
    let tinted_glass = tinted_glass_projections(
        &bsp,
        &clip,
        &shaders,
        &shader_defs,
        &vfs,
        &glass_diffuse_ids,
        &images,
    );
    let stream_bounds = texture_stream_bounds(
        &bsp,
        &shader_defs,
        world.stream_cells,
        &inline_parts,
        &placements,
    );
    drop(shader_defs);

    let prewarm_remap_count = prewarm_remaps.targets.len();
    stash_prepared_map_remaps(Arc::as_ptr(&bsp) as usize, prewarm_remaps);

    tracing::debug!(
        map = %map_name,
        preprocess_ms = t_pre,
        meshes_and_models_ms = t_models.saturating_sub(t_pre),
        textures_ms = t_start.elapsed().as_millis().saturating_sub(t_models),
        total_ms = t_start.elapsed().as_millis(),
        remap_targets = prewarm_remap_count,
        "prepared IBSP map off-thread"
    );

    let spawn_transform = find_map_spawn_transform(&bsp);
    Some(PreparedMap {
        map_name,
        vfs,
        bsp,
        shaders,
        settings,
        weather,
        ceiling,
        clip,
        lightmaps,
        deluxemaps,
        textures,
        images,
        world_batches: world.batches,
        shadow_casters: world.shadow_casters,
        inline_parts,
        placements,
        sky_clusters: world.sky_clusters,
        sky_farbox,
        foliage_instances: world.foliage_instances,
        water_batches: world.water_batches,
        water_surface_batches: world.water_surface_batches,
        water_subdivided_vertices: world.water_subdivided_vertices,
        alpha_shadow_batches: world.alpha_shadow_batches,
        tinted_glass,
        spawn_transform,
        characters,
        weapons,
        prefetched_gamemodels,
        prefetched_glb_overrides,
        prefetched_models_vfs_sig,
        prefetched_sounds,
        script_initial_state,
        stream_bounds,
        egw,
    })
}

/// Independent BSP preprocessing passes, run concurrently across bounded off-ECS load worker
/// threads: weather ceiling map, collision [`ClipMap`], face-to-PVS-cluster table and lightmap
/// atlas (#109).
fn run_bsp_passes(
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
    // Always rasterize `SkyCeilingMap` so HDR Sky IBL shelter masking (#10) suppresses outdoor
    // sky reflections inside bunkers/tunnels on both dry and weather maps.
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

#[inline]
fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

#[inline]
fn is_vertex_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".md3") || ends_with_ignore_ascii_case(path, ".mdc")
}

#[inline]
fn is_mds_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".mds")
}

/// O(1) VFS priority check for whether `path` (`.md3`/`.mdc`) has an active sibling `.glb`
/// override, avoiding disk/archive reads when none exists (#36, #111).
fn glb_override_eligible_in_vfs(vfs: &Vfs, path: &str) -> bool {
    let Some(glb_path) = glb_override_path(path) else {
        return false;
    };
    let Some([md3_path, mdc_path]) = mesh_path_candidates(path) else {
        return false;
    };
    let Some(override_prio) = vfs.priority(&glb_path) else {
        return false;
    };
    let highest_base = [md3_path.as_str(), mdc_path.as_str()]
        .into_iter()
        .filter_map(|p| vfs.priority(p))
        .min_by_key(|p| p.rank());
    !highest_base.is_some_and(|base| !override_prio.is_at_least(base))
}

/// Loads a `misc_gamemodel` / `CS_MODELS` LOD set keyed by its lowercase VFS path.
fn load_gamemodel(vfs: &Vfs, path: String) -> Option<(String, Arc<Md3LodSet>)> {
    let set = Md3LodSet::load_from_vfs(vfs, &path).ok()?;
    Some((path.to_ascii_lowercase(), Arc::new(set)))
}

/// Loads a sibling `.glb` static-prop override keyed by its lowercase `.md3`/`.mdc` VFS path.
fn load_glb_override(vfs: &Vfs, path: String) -> Option<(String, Arc<GlbScene>)> {
    let scene = GlbScene::load_override_from_vfs(vfs, &path, &GlbLimits::runtime_prop())
        .ok()
        .flatten()?;
    Some((path.to_ascii_lowercase(), Arc::new(scene)))
}

/// Inputs of [`prefetch_models`].
struct ModelPrefetchInput<'a> {
    bsp: &'a BspMap,
    vfs: &'a Vfs,
    precache: &'a MapPrecacheLists,
    cached_gamemodels: HashMap<String, Arc<Md3LodSet>>,
    cached_glb_overrides: HashMap<String, Arc<GlbScene>>,
    model_overrides: bool,
    max_workers: usize,
}

/// Outputs of [`prefetch_models`].
struct PrefetchedModels {
    shader_names: BTreeSet<String>,
    gamemodels: HashMap<String, Arc<Md3LodSet>>,
    glb_overrides: HashMap<String, Arc<GlbScene>>,
}

/// Collects replacement shader names from a list of `.skin` VFS paths (populating
/// [`WeaponAssetCache`] when available so runtime `weapons.skin(vfs, path)` hits cache).
fn prewarm_skin_shaders(
    vfs: &Vfs,
    skin_paths: &[String],
    mut weapons: Option<&mut WeaponAssetCache>,
) -> Vec<String> {
    let mut shaders = Vec::new();
    for path in skin_paths {
        let skin = match weapons.as_deref_mut() {
            Some(weaps) => weaps.skin(vfs, path),
            None => SkinMapping::load_from_vfs(vfs, path).ok().map(Arc::new),
        };
        if let Some(skin) = skin {
            for entry in skin.entries() {
                if !entry.shader.trim().is_empty() {
                    shaders.push(entry.shader.clone());
                }
            }
        }
    }
    shaders
}

/// Pre-warms stock characters, held weapons, `misc_gamemodel`s, and server-registered
/// `CS_MODELS` / `CS_SKINS` / `CS_SHADERS` concurrently so the full set of map + model shader
/// textures can be decoded in parallel, while reusing parsed CPU `Md3LodSet` / `GlbScene` models
/// across map switches on the same VFS (#111).
fn prefetch_models(
    input: ModelPrefetchInput<'_>,
    characters: Option<&mut CharacterCache>,
    weapons: Option<&mut WeaponAssetCache>,
) -> PrefetchedModels {
    let ModelPrefetchInput {
        bsp,
        vfs,
        precache,
        mut cached_gamemodels,
        mut cached_glb_overrides,
        model_overrides,
        max_workers,
    } = input;

    let mut vertex_models_by_lower: HashMap<String, String> = HashMap::new();
    let mut skin_paths: Vec<String> = Vec::new();
    let mut mds_paths: Vec<String> = Vec::new();

    for spawn in crate::render::gamemodels::extract_misc_gamemodels(bsp) {
        let trimmed = spawn.model.trim();
        if !trimmed.is_empty() {
            vertex_models_by_lower
                .entry(trimmed.to_ascii_lowercase())
                .or_insert_with(|| trimmed.to_owned());
        }
        if let Some(skin) = spawn.skin {
            let skin_trimmed = skin.trim();
            if !skin_trimmed.is_empty() {
                skin_paths.push(skin_trimmed.to_owned());
            }
        }
    }
    for model in &precache.cs_models {
        let trimmed = model.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        if is_vertex_model_path(trimmed) {
            vertex_models_by_lower
                .entry(trimmed.to_ascii_lowercase())
                .or_insert_with(|| trimmed.to_owned());
        } else if is_mds_model_path(trimmed) {
            mds_paths.push(trimmed.to_owned());
        }
    }
    for skin in &precache.cs_skins {
        let trimmed = skin.trim();
        if !trimmed.is_empty() {
            skin_paths.push(trimmed.to_owned());
        }
    }
    skin_paths.sort_unstable();
    skin_paths.dedup();
    mds_paths.sort_unstable();
    mds_paths.dedup();

    let mut missing_vertex_paths: Vec<String> = vertex_models_by_lower
        .iter()
        .filter(|(lower, _)| !cached_gamemodels.contains_key(*lower))
        .map(|(_, path)| path.clone())
        .collect();
    missing_vertex_paths.sort_unstable();

    let mut model_shader_names: BTreeSet<String> = BTreeSet::new();
    for shader in &precache.cs_shaders {
        let trimmed = shader.trim();
        let stripped = trimmed.strip_prefix('*').unwrap_or(trimmed).trim();
        if !stripped.is_empty() {
            model_shader_names.insert(stripped.to_owned());
        }
    }

    let loaded_gamemodels: Vec<(String, Arc<Md3LodSet>)> = if max_workers > 1 {
        let gm_workers = max_workers.saturating_sub(1).max(1);
        let skin_paths_ref = &skin_paths;
        let mds_paths_ref = &mds_paths;
        let (char_shaders, weap_and_skin_shaders, mds_shaders, gm_loaded) =
            std::thread::scope(|scope| {
                let char_h = characters.map(|chars| {
                    scope.spawn(move || {
                        chars.prewarm_stock(vfs);
                        chars.stock_surface_shaders()
                    })
                });
                let weap_h = scope.spawn(move || {
                    let mut shaders = Vec::new();
                    if let Some(weaps) = weapons {
                        shaders.extend(weaps.prewarm_stock(vfs));
                        shaders.extend(prewarm_skin_shaders(vfs, skin_paths_ref, Some(weaps)));
                    } else {
                        shaders.extend(prewarm_skin_shaders(vfs, skin_paths_ref, None));
                    }
                    shaders
                });
                let mds_h = (!mds_paths_ref.is_empty()).then(|| {
                    scope.spawn(move || {
                        let mut shaders = Vec::new();
                        for path in mds_paths_ref {
                            if let Ok(model) = MdsModel::load_from_vfs(vfs, path) {
                                for surf in &model.surfaces {
                                    if !surf.shader.trim().is_empty() {
                                        shaders.push(surf.shader.clone());
                                    }
                                }
                            }
                        }
                        shaders
                    })
                });
                let gm_loaded = parallel_map_chunks(missing_vertex_paths, gm_workers, |chunk| {
                    chunk
                        .into_iter()
                        .filter_map(|path| load_gamemodel(vfs, path))
                        .collect()
                });
                let char_shaders = char_h.map(join_scoped).unwrap_or_default();
                let weap_shaders = join_scoped(weap_h);
                let mds_shaders = mds_h.map(join_scoped).unwrap_or_default();
                (char_shaders, weap_shaders, mds_shaders, gm_loaded)
            });
        model_shader_names.extend(char_shaders);
        model_shader_names.extend(weap_and_skin_shaders);
        model_shader_names.extend(mds_shaders);
        gm_loaded
    } else {
        if let Some(characters) = characters {
            characters.prewarm_stock(vfs);
            model_shader_names.extend(characters.stock_surface_shaders());
        }
        if let Some(weapons) = weapons {
            model_shader_names.extend(weapons.prewarm_stock(vfs));
            model_shader_names.extend(prewarm_skin_shaders(vfs, &skin_paths, Some(weapons)));
        } else {
            model_shader_names.extend(prewarm_skin_shaders(vfs, &skin_paths, None));
        }
        for path in &mds_paths {
            if let Ok(model) = MdsModel::load_from_vfs(vfs, path) {
                for surf in &model.surfaces {
                    if !surf.shader.trim().is_empty() {
                        model_shader_names.insert(surf.shader.clone());
                    }
                }
            }
        }
        missing_vertex_paths
            .into_iter()
            .filter_map(|path| load_gamemodel(vfs, path))
            .collect()
    };

    for (lower, set) in loaded_gamemodels {
        cached_gamemodels.insert(lower, set);
    }
    if cached_gamemodels.len() > MAX_RETAINED_CPU_MODELS {
        cached_gamemodels.retain(|lower, _| vertex_models_by_lower.contains_key(lower));
    }

    // Harvest surface shaders only for models active on this map so GPU TextureCache decodes
    // textures needed now while retained CPU models stay warm across map switches.
    for lower in vertex_models_by_lower.keys() {
        if let Some(set) = cached_gamemodels.get(lower) {
            for lod in &set.lods {
                for idx in 0..lod.surfaces.len() {
                    if let Some(shader) = lod.resolve_shader(idx, None) {
                        model_shader_names.insert(shader.to_owned());
                    }
                }
            }
        }
    }

    if model_overrides {
        let mut glb_candidates: Vec<String> = vertex_models_by_lower
            .iter()
            .filter(|(lower, path)| {
                if cached_glb_overrides.contains_key(*lower) {
                    return false;
                }
                let md3_is_animated = cached_gamemodels
                    .get(*lower)
                    .is_some_and(|set| set.lods.first().is_some_and(|m| m.frames.len() > 1));
                !md3_is_animated && glb_override_eligible_in_vfs(vfs, path)
            })
            .map(|(_, path)| path.clone())
            .collect();
        glb_candidates.sort_unstable();
        if !glb_candidates.is_empty() {
            let loaded_glbs = parallel_map_chunks(glb_candidates, max_workers, |chunk| {
                chunk
                    .into_iter()
                    .filter_map(|path| load_glb_override(vfs, path))
                    .collect()
            });
            for (lower, scene) in loaded_glbs {
                cached_glb_overrides.insert(lower, scene);
            }
        }
        if cached_glb_overrides.len() > MAX_RETAINED_CPU_MODELS {
            cached_glb_overrides.retain(|lower, _| vertex_models_by_lower.contains_key(lower));
        }
    } else {
        cached_glb_overrides.clear();
    }

    PrefetchedModels {
        shader_names: model_shader_names,
        gamemodels: cached_gamemodels,
        glb_overrides: cached_glb_overrides,
    }
}

/// Read-only inputs of [`decode_map_textures`].
struct MapTextureSources<'a> {
    bsp: &'a BspMap,
    vfs: &'a Vfs,
    shaders: &'a ShaderLibrary,
    settings: &'a RenderSettings,
    shader_defs: &'a [Cow<'a, ShaderDef>],
    material_keys: &'a BTreeSet<(usize, bool)>,
}

impl MapTextureSources<'_> {
    /// Loads every texture of map material `(shader_idx, has_lightmap)`, returning the diffuse
    /// image asset ID when `shader_idx` is a translucent glass candidate so
    /// [`tinted_glass_projections`] can reuse the staged RGBA without re-decoding from VFS (#114).
    fn load_map_shader(
        &self,
        shader_idx: usize,
        has_lightmap: bool,
        textures: &mut TextureCache,
        images: &mut StagedImages,
    ) -> Option<(usize, AssetId<Image>)> {
        let fallback;
        let def = match self.shader_defs.get(shader_idx) {
            Some(def) => &**def,
            None => {
                fallback = ShaderLibrary::default_for_texture("missing");
                &fallback
            }
        };
        let loaded = load_shader_textures(
            def,
            has_lightmap,
            false,
            self.vfs,
            self.settings,
            textures,
            images,
        );
        is_translucent_glass_shader(def).then_some((shader_idx, loaded.diffuse.id()))
    }

    /// Loads every texture of model shader `name`.
    fn load_model_shader(
        &self,
        name: &str,
        textures: &mut TextureCache,
        images: &mut StagedImages,
    ) {
        crate::render::models::prewarm_model_shader_textures(
            name,
            self.vfs,
            self.shaders,
            self.settings,
            textures,
            images,
        );
    }

    /// Loads every texture of a `.script` `remapshader` target (`#98`).
    fn load_remap_shader(
        &self,
        name: &str,
        has_lightmap: bool,
        is_model: bool,
        textures: &mut TextureCache,
        images: &mut StagedImages,
    ) {
        let def = self.shaders.get_or_default_cow(name);
        if def.is_nodraw() || def.is_sky() {
            return;
        }
        load_shader_textures(
            &def,
            has_lightmap,
            is_model,
            self.vfs,
            self.settings,
            textures,
            images,
        );
    }
}

/// Texture work of one map-load worker shard.
enum TextureWorkItem {
    MapShader {
        shader_idx: usize,
        has_lightmap: bool,
    },
    ModelShader(String),
    RemapShader {
        shader: String,
        has_lightmap: bool,
        is_model: bool,
    },
}

/// One deduplicated diffuse/stage texture shared across multiple parallel decode groups,
/// pre-decoded once before per-material shader shards run (#114).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SharedStageTexture {
    pub(super) path: String,
    pub(super) clamped: bool,
    pub(super) flags: TextureLoadFlags,
    pub(super) allow_streaming: bool,
}

/// Canonical grouping key for a shader work item: uses `primary_material_texture` when present so
/// `tcGen environment` coat shaders share a worker group with the base surface shader whose PBR
/// maps they derive from (#114).
pub(super) fn shader_texture_group_key(def: Option<&ShaderDef>) -> String {
    def.map_or_else(
        || "missing".to_owned(),
        |def| {
            normalize_shader_name(
                def.primary_material_texture()
                    .or_else(|| def.primary_diffuse_texture())
                    .unwrap_or(def.name.as_str()),
            )
        },
    )
}

/// Identifies every diffuse/stage texture referenced by two or more distinct parallel decode
/// groups so Phase 1 decodes each shared stage texture exactly once instead of racing across
/// worker shards (#114).
pub(super) fn collect_shared_stage_textures<'a>(
    entries: impl IntoIterator<Item = (usize, &'a ShaderDef, bool)>,
) -> Vec<SharedStageTexture> {
    struct SeenTexture {
        first_group: usize,
        shared: bool,
        allow_streaming: bool,
        order_idx: usize,
    }

    let mut seen: HashMap<(String, bool, TextureLoadFlags), SeenTexture> = HashMap::new();
    let mut next_order = 0usize;
    let mut record = |group_idx: usize,
                      path: &str,
                      clamped: bool,
                      flags: TextureLoadFlags,
                      allow_streaming: bool| {
        let normalized = normalize_shader_name(path);
        if normalized.is_empty() || normalized.starts_with('$') {
            return;
        }
        let key = (normalized, clamped, flags);
        if let Some(entry) = seen.get_mut(&key) {
            if entry.first_group != group_idx {
                entry.shared = true;
            }
            entry.allow_streaming |= allow_streaming;
        } else {
            let order_idx = next_order;
            next_order += 1;
            seen.insert(
                key,
                SeenTexture {
                    first_group: group_idx,
                    shared: false,
                    allow_streaming,
                    order_idx,
                },
            );
        }
    };

    for (group_idx, def, allow_primary_streaming) in entries {
        if def.is_nodraw() || def.is_sky() {
            continue;
        }
        let flags = TextureLoadFlags::for_shader(def);
        let diffuse_path = def.primary_diffuse_texture().unwrap_or(def.name.as_str());
        let primary_clamped = primary_diffuse_stage(def)
            .is_some_and(|st| matches!(st.map, Some(MapSource::ClampMap(_))));
        record(
            group_idx,
            diffuse_path,
            primary_clamped,
            flags,
            allow_primary_streaming,
        );
        let plan = plan_stage_layers(def);
        for stage in plan.base.into_iter().chain(plan.layers) {
            let clamped = matches!(stage.map, Some(MapSource::ClampMap(_)));
            for frame_path in stage_texture_frames(stage) {
                record(group_idx, frame_path, clamped, flags, true);
            }
        }
    }

    let mut shared: Vec<(usize, SharedStageTexture)> = seen
        .into_iter()
        .filter_map(|((path, clamped, flags), info)| {
            info.shared.then_some((
                info.order_idx,
                SharedStageTexture {
                    path,
                    clamped,
                    flags,
                    allow_streaming: info.allow_streaming,
                },
            ))
        })
        .collect();
    shared.sort_unstable_by_key(|(idx, _)| *idx);
    shared.into_iter().map(|(_, spec)| spec).collect()
}

/// Phase-1 parallel pre-decode of stage/diffuse textures shared across multiple shader groups so
/// Phase-2 workers hit warm cache entries instead of decoding duplicates (#114).
fn predecode_shared_stage_textures(
    vfs: &Vfs,
    shared: &[SharedStageTexture],
    workers: usize,
    textures: &mut TextureCache,
    images: &mut StagedImages,
) {
    if shared.is_empty() {
        return;
    }
    let active_workers = workers.min(shared.len());
    if active_workers <= 1 {
        for spec in shared {
            let _ = textures.load_diffuse_with_streaming(
                vfs,
                images,
                &spec.path,
                spec.clamped,
                spec.flags,
                spec.allow_streaming,
            );
        }
        return;
    }
    let next_idx = AtomicUsize::new(0);
    let count = shared.len();
    let base_textures = &*textures;
    let base_images = &*images;
    let run_worker = |local_tex: &mut TextureCache, local_img: &mut StagedImages| {
        loop {
            let idx = next_idx.fetch_add(1, Ordering::Relaxed);
            if idx >= count {
                break;
            }
            let spec = &shared[idx];
            let _ = local_tex.load_diffuse_with_streaming(
                vfs,
                local_img,
                &spec.path,
                spec.clamped,
                spec.flags,
                spec.allow_streaming,
            );
        }
    };
    let run_worker_ref = &run_worker;
    let shards: Vec<(TextureCache, StagedImages)> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(active_workers.saturating_sub(1));
        for _ in 1..active_workers {
            handles.push(scope.spawn(move || {
                let mut local_tex = base_textures.staging_copy();
                let mut local_img = base_images.fork();
                run_worker_ref(&mut local_tex, &mut local_img);
                (local_tex, local_img)
            }));
        }
        let mut local_tex = base_textures.staging_copy();
        let mut local_img = base_images.fork();
        run_worker_ref(&mut local_tex, &mut local_img);
        let mut out = Vec::with_capacity(active_workers);
        out.push((local_tex, local_img));
        for handle in handles {
            out.push(join_scoped(handle));
        }
        out
    });
    for (local_tex, mut local_img) in shards {
        textures.absorb_staged(local_tex);
        local_img.pending.retain(|(h, _)| !only_cache_holds(h));
        images.extend(local_img);
    }
}

/// Decodes / generates every map, model, and `.script` remap-target texture (diffuse, `animMap`
/// frames, stage layers, procedural PBR maps) plus the sky farbox using two-pass deduplicated
/// work-stealing across bounded off-ECS load worker threads (#109, #114).
///
/// Also returns `shader_idx -> AssetId<Image>` for translucent glass map shaders so
/// [`tinted_glass_projections`] reuses the already-staged diffuse RGBA without re-reading VFS.
fn decode_map_textures(
    src: &MapTextureSources,
    model_shader_names: BTreeSet<String>,
    remap_targets: &[PrewarmRemapTarget],
    textures: &mut TextureCache,
    images: &mut StagedImages,
) -> (Option<PrefetchedSkyFarbox>, HashMap<usize, AssetId<Image>>) {
    // Ensure the checkerboard fallback handle exists once before forking per-worker caches.
    let _ = textures.missing_fallback(images);
    let workers = load_worker_threads();
    let mut glass_diffuse_ids: HashMap<usize, AssetId<Image>> = HashMap::new();
    if workers <= 1 {
        for &(shader_idx, has_lightmap) in src.material_keys {
            if let Some((idx, img_id)) =
                src.load_map_shader(shader_idx, has_lightmap, textures, images)
            {
                glass_diffuse_ids.entry(idx).or_insert(img_id);
            }
        }
        for model_shader in &model_shader_names {
            src.load_model_shader(model_shader, textures, images);
        }
        for target in remap_targets {
            src.load_remap_shader(
                &target.shader,
                target.has_lightmap,
                target.is_model,
                textures,
                images,
            );
        }
        let sky = crate::render::sky::prefetch_sky_farbox(
            src.bsp,
            src.shaders,
            src.vfs,
            textures,
            images,
        );
        return (sky, glass_diffuse_ids);
    }

    // Group work items by normalized primary material/diffuse texture so two workers never decode
    // the same primary image or generate duplicate PBR maps, while keeping each work unit small
    // for fine-grained dynamic work-stealing (#109, #114).
    let mut diffuse_group: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Vec<TextureWorkItem>> = Vec::new();
    let mut stage_scan: Vec<(usize, Cow<'_, ShaderDef>, bool)> = Vec::new();
    let mut assign =
        |def: Option<Cow<'_, ShaderDef>>, item: TextureWorkItem, allow_primary_streaming: bool| {
            let key = shader_texture_group_key(def.as_deref());
            let group_idx = *diffuse_group.entry(key).or_insert_with(|| {
                let idx = groups.len();
                groups.push(Vec::new());
                idx
            });
            groups[group_idx].push(item);
            if let Some(def) = def {
                stage_scan.push((group_idx, def, allow_primary_streaming));
            }
        };
    for &(shader_idx, has_lightmap) in src.material_keys {
        assign(
            src.shader_defs.get(shader_idx).map(|d| Cow::Borrowed(&**d)),
            TextureWorkItem::MapShader {
                shader_idx,
                has_lightmap,
            },
            true,
        );
    }
    for model_shader in model_shader_names {
        let def = src.shaders.get_or_default_cow(&model_shader);
        assign(Some(def), TextureWorkItem::ModelShader(model_shader), false);
    }
    for target in remap_targets {
        let def = src.shaders.get_or_default_cow(&target.shader);
        assign(
            Some(def),
            TextureWorkItem::RemapShader {
                shader: target.shader.clone(),
                has_lightmap: target.has_lightmap,
                is_model: target.is_model,
            },
            !target.is_model,
        );
    }

    // Phase 1: pre-decode stage/diffuse textures shared across >= 2 groups once so Phase-2
    // workers hit warm cache entries instead of decoding duplicate secondary textures (#114).
    let shared_stage = collect_shared_stage_textures(
        stage_scan
            .iter()
            .map(|(group_idx, def, allow_stream)| (*group_idx, &**def, *allow_stream)),
    );
    drop(stage_scan);
    predecode_shared_stage_textures(src.vfs, &shared_stage, workers, textures, images);

    let group_slots: Vec<Mutex<Option<Vec<TextureWorkItem>>>> =
        groups.into_iter().map(|g| Mutex::new(Some(g))).collect();
    let group_count = group_slots.len();
    let next_group = AtomicUsize::new(0);
    let active_workers = workers.min(group_count + 1);
    let base_sidecar_hits = textures.sidecar_hits;
    let base_textures = &*textures;
    let base_images = &*images;
    let mut sky_farbox = None;

    let run_texture_worker =
        |local_tex: &mut TextureCache,
         local_img: &mut StagedImages,
         local_glass: &mut Vec<(usize, AssetId<Image>)>| {
            loop {
                let idx = next_group.fetch_add(1, Ordering::Relaxed);
                if idx >= group_count {
                    break;
                }
                let group = group_slots[idx]
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                let Some(items) = group else {
                    continue;
                };
                for item in items {
                    match item {
                        TextureWorkItem::MapShader {
                            shader_idx,
                            has_lightmap,
                        } => {
                            if let Some(glass) =
                                src.load_map_shader(shader_idx, has_lightmap, local_tex, local_img)
                            {
                                local_glass.push(glass);
                            }
                        }
                        TextureWorkItem::ModelShader(name) => {
                            src.load_model_shader(&name, local_tex, local_img);
                        }
                        TextureWorkItem::RemapShader {
                            shader,
                            has_lightmap,
                            is_model,
                        } => {
                            src.load_remap_shader(
                                &shader,
                                has_lightmap,
                                is_model,
                                local_tex,
                                local_img,
                            );
                        }
                    }
                }
            }
        };
    let run_texture_worker_ref = &run_texture_worker;
    let shards: Vec<(TextureCache, StagedImages, Vec<(usize, AssetId<Image>)>)> =
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(active_workers.saturating_sub(1));
            for _ in 1..active_workers {
                handles.push(scope.spawn(move || {
                    let mut local_tex = base_textures.staging_copy();
                    let mut local_img = base_images.fork();
                    let mut local_glass = Vec::new();
                    run_texture_worker_ref(&mut local_tex, &mut local_img, &mut local_glass);
                    (local_tex, local_img, local_glass)
                }));
            }
            // Calling thread prefetches the sky farbox first, then joins the dynamic texture queue.
            let mut local_tex = base_textures.staging_copy();
            let mut local_img = base_images.fork();
            let mut local_glass = Vec::new();
            sky_farbox = crate::render::sky::prefetch_sky_farbox(
                src.bsp,
                src.shaders,
                src.vfs,
                &mut local_tex,
                &mut local_img,
            );
            run_texture_worker_ref(&mut local_tex, &mut local_img, &mut local_glass);
            let mut out = Vec::with_capacity(active_workers);
            out.push((local_tex, local_img, local_glass));
            for handle in handles {
                out.push(join_scoped(handle));
            }
            out
        });

    let mut added_sidecar_hits = 0usize;
    for (local_tex, mut local_img, local_glass) in shards {
        added_sidecar_hits += local_tex.sidecar_hits.saturating_sub(base_sidecar_hits);
        textures.absorb_staged(local_tex);
        // Drop duplicate images from secondary/sky shards whose handles were not adopted by
        // `textures` (or the sky farbox) so they are not uploaded as orphans (#363).
        local_img.pending.retain(|(h, _)| !only_cache_holds(h));
        images.extend(local_img);
        for (shader_idx, img_id) in local_glass {
            glass_diffuse_ids.entry(shader_idx).or_insert(img_id);
        }
    }
    textures.sidecar_hits = base_sidecar_hits + added_sidecar_hits;
    (sky_farbox, glass_diffuse_ids)
}

/// Extracts sunlit stained/tinted-glass interior sunlight projections (#314), reusing already
/// staged RGBA8 diffuse images from `decode_map_textures` to avoid decoding glass textures twice
/// (#114).
pub(super) fn tinted_glass_projections(
    bsp: &BspMap,
    clip: &ClipMap,
    shaders: &ShaderLibrary,
    shader_defs: &[Cow<'_, ShaderDef>],
    vfs: &Vfs,
    glass_diffuse_ids: &HashMap<usize, AssetId<Image>>,
    staged_images: &StagedImages,
) -> TintedGlassProjections {
    let Some(sun) = crate::render::lighting::find_map_sun_light(bsp, shaders) else {
        return TintedGlassProjections::default();
    };
    let needed_ids: HashSet<AssetId<Image>> = glass_diffuse_ids.values().copied().collect();
    let staged_by_id: HashMap<AssetId<Image>, &Image> = if needed_ids.is_empty() {
        HashMap::new()
    } else {
        staged_images
            .pending
            .iter()
            .filter_map(|(h, img)| {
                let id = h.id();
                needed_ids.contains(&id).then_some((id, img))
            })
            .collect()
    };

    let mut fallback_rgba: HashMap<String, Option<RgbaImage>> = HashMap::new();
    let mut shader_tints: HashMap<usize, (Vec3, f32)> = HashMap::new();
    for (shader_idx, def) in shader_defs.iter().enumerate() {
        if !is_translucent_glass_shader(def) {
            continue;
        }
        let staged_rgba = glass_diffuse_ids
            .get(&shader_idx)
            .and_then(|id| staged_by_id.get(id).copied())
            .and_then(|img| {
                if !matches!(
                    img.texture_descriptor.format,
                    TextureFormat::Rgba8UnormSrgb | TextureFormat::Rgba8Unorm
                ) {
                    return None;
                }
                let w = img.texture_descriptor.size.width;
                let h = img.texture_descriptor.size.height;
                let need = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
                let data = img.data.as_deref()?;
                (need > 0 && data.len() >= need).then_some((w, h, &data[..need]))
            });
        let tint = if let Some(rgba) = staged_rgba {
            evaluate_tinted_glass_color_rgba(Some(rgba), def)
        } else {
            let diffuse_path = def.primary_diffuse_texture().unwrap_or(def.name.as_str());
            let key = normalize_shader_name(diffuse_path);
            let rgba = fallback_rgba
                .entry(key)
                .or_insert_with(|| decode_rgba_from_vfs(vfs, diffuse_path));
            evaluate_tinted_glass_color(rgba.as_ref(), def)
        };
        if let Some(tint) = tint {
            shader_tints.insert(shader_idx, tint);
        }
    }
    if shader_tints.is_empty() {
        return TintedGlassProjections::default();
    }
    let max_c = sun.color.x.max(sun.color.y).max(sun.color.z).max(1e-4);
    let norm = if max_c > 1.0 {
        sun.color / max_c
    } else {
        sun.color
    };
    let lin = Color::srgb(
        norm.x.clamp(0.0, 1.0),
        norm.y.clamp(0.0, 1.0),
        norm.z.clamp(0.0, 1.0),
    )
    .to_linear();
    extract_tinted_glass_projections(
        bsp,
        clip,
        &shader_tints,
        sun.sun_direction_zup(),
        Vec3::new(lin.red, lin.green, lin.blue),
    )
}

/// Per-texture localized surface bounds for HD texture mip streaming (#18): world surface
/// cells plus placed inline brush models (`func_door`, `func_static`, `func_explosive`,
/// `script_mover`), so textures shared with distant worldspawn brushes still promote to mip 0
/// when the camera approaches a door or interactive brush.
fn texture_stream_bounds(
    bsp: &BspMap,
    shader_defs: &[Cow<'_, ShaderDef>],
    stream_cells: StreamCells,
    inline_parts: &[(usize, Vec<PreparedPart>)],
    placements: &[PreparedPlacement],
) -> HashMap<String, Vec<StreamSurfaceBound>> {
    let texture_key = |shader_idx: usize| {
        shader_defs.get(shader_idx).map(|def| {
            normalize_shader_name(def.primary_diffuse_texture().unwrap_or(def.name.as_str()))
        })
    };
    let mut stream_bounds: HashMap<String, Vec<StreamSurfaceBound>> = HashMap::new();
    for ((shader_idx, _), (mins, maxs, clusters)) in stream_cells {
        if !mins.is_finite() || !maxs.is_finite() {
            continue;
        }
        let Some(key) = texture_key(shader_idx) else {
            continue;
        };
        stream_bounds
            .entry(key)
            .or_default()
            .push(StreamSurfaceBound {
                center: (mins + maxs) * 0.5,
                radius: ((maxs - mins) * 0.5).length(),
                clusters: clusters.into_iter().collect(),
            });
    }
    let inline_shaders: HashMap<usize, Vec<usize>> = inline_parts
        .iter()
        .map(|(model_idx, parts)| {
            let mut s: Vec<usize> = parts
                .iter()
                .filter(|p| !p.shadow_only)
                .map(|p| p.shader_idx)
                .collect();
            s.sort_unstable();
            s.dedup();
            (*model_idx, s)
        })
        .collect();
    for placement in placements {
        let Some(shaders_used) = inline_shaders.get(&placement.model_idx) else {
            continue;
        };
        let Some(info) = bsp.submodel_info(placement.model_idx) else {
            continue;
        };
        if !info.mins.is_finite() || !info.maxs.is_finite() {
            continue;
        }
        let (et_mins, et_maxs) = placed_bounds_et(info.mins, info.maxs, &placement.transform);
        let b0 = et_to_bevy_pos(et_mins);
        let b1 = et_to_bevy_pos(et_maxs);
        let bmin = b0.min(b1);
        let bmax = b0.max(b1);
        if !bmin.is_finite() || !bmax.is_finite() {
            continue;
        }
        let center = (bmin + bmax) * 0.5;
        let radius = ((bmax - bmin) * 0.5).length();
        for &shader_idx in shaders_used {
            let Some(key) = texture_key(shader_idx) else {
                continue;
            };
            stream_bounds
                .entry(key)
                .or_default()
                .push(StreamSurfaceBound {
                    center,
                    radius,
                    clusters: Vec::new(),
                });
        }
    }
    stream_bounds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_worker_threads_for_cores_scales_while_leaving_ecs_compute_free() {
        assert_eq!(load_worker_threads_for_cores(0), 1);
        assert_eq!(load_worker_threads_for_cores(1), 1);
        assert_eq!(load_worker_threads_for_cores(2), 2);
        assert_eq!(load_worker_threads_for_cores(4), 2);
        assert_eq!(load_worker_threads_for_cores(8), 3);
        assert_eq!(load_worker_threads_for_cores(16), 11);
        assert_eq!(load_worker_threads_for_cores(32), 16);
        assert!(load_worker_threads() >= 1);
        assert!(load_worker_threads() <= MAX_LOAD_WORKER_THREADS);
    }

    #[test]
    fn parallel_map_chunks_preserves_order_and_handles_edge_sizes_without_compute_pool() {
        // Empty input.
        let empty: Vec<usize> = parallel_map_chunks(Vec::new(), 4, std::convert::identity);
        assert!(empty.is_empty());

        // Single-element and two-element inputs.
        let doubled = |c: Vec<usize>| c.into_iter().map(|v| v * 2).collect();
        assert_eq!(parallel_map_chunks(vec![42], 4, doubled), vec![84]);
        assert_eq!(parallel_map_chunks(vec![3, 7], 4, doubled), vec![6, 14]);

        // Large input with uneven work and filtering: dynamic work-stealing must use small
        // micro-batches (<= PARALLEL_CHUNK_SIZE) and preserve exact input order without
        // requiring `ComputeTaskPool` to be initialized.
        let input: Vec<usize> = (0..257).collect();
        let expected: Vec<usize> = input
            .iter()
            .copied()
            .filter(|v| !v.is_multiple_of(7))
            .map(|v| v * 3 + 1)
            .collect();
        let max_seen_chunk = AtomicUsize::new(0);
        let actual = parallel_map_chunks(input.clone(), 4, |chunk| {
            max_seen_chunk.fetch_max(chunk.len(), Ordering::Relaxed);
            chunk
                .into_iter()
                .filter_map(|v| {
                    // Simulate occasional heavy items to exercise work-stealing across workers.
                    if v.is_multiple_of(31) {
                        std::thread::yield_now();
                    }
                    (!v.is_multiple_of(7)).then_some(v * 3 + 1)
                })
                .collect()
        });
        assert_eq!(actual, expected);
        assert!(
            max_seen_chunk.load(Ordering::Relaxed) <= PARALLEL_CHUNK_SIZE,
            "chunks must stay small to avoid straggler tails"
        );

        // Machine-derived worker count also preserves exact order.
        let auto_actual = parallel_map_chunks(input, load_worker_threads(), |chunk| {
            chunk
                .into_iter()
                .filter(|v| !v.is_multiple_of(7))
                .map(|v| v * 3 + 1)
                .collect()
        });
        assert_eq!(auto_actual, expected);
    }

    #[test]
    fn prefetch_models_prewarms_cs_models_skins_shaders_and_reuses_cpu_cache_across_maps() {
        use etgold_models::{Md3Limits, Md3StaticModel, Md3StaticSurface};
        use etgold_vfs::VfsConfig;

        let dir = std::env::temp_dir().join(format!("etgold-cs-precache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let base = dir.join("base");
        let home = dir.join("home");
        std::fs::create_dir_all(base.join("etmain/models/mapobjects")).unwrap();
        std::fs::create_dir_all(base.join("etmain/textures/test")).unwrap();
        std::fs::create_dir_all(base.join("etmain/textures/sfx")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();

        let md3 = Md3StaticModel {
            name: "models/mapobjects/test_flag.md3".to_owned(),
            surfaces: vec![Md3StaticSurface {
                name: "flag_surf".to_owned(),
                shader: "textures/test/flag_default".to_owned(),
                positions: vec![
                    glam::Vec3::new(0.0, 0.0, 0.0),
                    glam::Vec3::new(16.0, 0.0, 0.0),
                    glam::Vec3::new(0.0, 16.0, 0.0),
                ],
                normals: vec![glam::Vec3::Z; 3],
                uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                triangles: vec![[0, 1, 2]],
            }],
            tags: Vec::new(),
        };
        let md3_bytes = md3.to_bytes(&Md3Limits::ET_260B).unwrap();
        let md3_disk = base.join("etmain/models/mapobjects/test_flag.md3");
        std::fs::write(&md3_disk, &md3_bytes).unwrap();
        std::fs::write(
            base.join("etmain/models/mapobjects/test_flag_allies.skin"),
            "flag_surf,textures/test/flag_allies\n",
        )
        .unwrap();

        let mut png = Vec::new();
        RgbaImage::from_pixel(4, 4, image::Rgba([200, 120, 40, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(base.join("etmain/textures/test/flag_default.png"), &png).unwrap();
        std::fs::write(base.join("etmain/textures/test/flag_allies.png"), &png).unwrap();
        std::fs::write(base.join("etmain/textures/sfx/construction.png"), &png).unwrap();

        let vfs = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());
        let shaders = ShaderLibrary::default();
        let settings = RenderSettings::default();
        let mut empty_bsp = vec![0u8; 8 + 17 * 8];
        empty_bsp[0..4].copy_from_slice(b"IBSP");
        empty_bsp[4..8].copy_from_slice(&47i32.to_le_bytes());
        let bsp = BspMap::parse(&empty_bsp).unwrap();
        let precache = MapPrecacheLists {
            cs_models: vec!["models/mapobjects/test_flag.md3".to_owned()],
            cs_skins: vec!["models/mapobjects/test_flag_allies.skin".to_owned()],
            cs_shaders: vec!["*textures/sfx/construction".to_owned()],
            cs_sounds: Vec::new(),
        };

        let mut weapons = WeaponAssetCache::default();
        let first = prefetch_models(
            ModelPrefetchInput {
                bsp: &bsp,
                vfs: &vfs,
                precache: &precache,
                cached_gamemodels: HashMap::new(),
                cached_glb_overrides: HashMap::new(),
                model_overrides: true,
                max_workers: 2,
            },
            None,
            Some(&mut weapons),
        );
        let first_arc = first
            .gamemodels
            .get("models/mapobjects/test_flag.md3")
            .expect("CS_MODELS .md3 must be prefetched")
            .clone();
        assert_eq!(first_arc.lods.len(), 1);
        assert!(first.shader_names.contains("textures/test/flag_default"));
        assert!(first.shader_names.contains("textures/test/flag_allies"));
        assert!(first.shader_names.contains("textures/sfx/construction"));

        // Stage every discovered model/skin/CS_SHADERS texture off-thread into TextureCache.
        let image_assets = Assets::<Image>::default();
        let mut staged = StagedImages::new(&image_assets);
        let mut tex_cache = TextureCache::default();
        for name in &first.shader_names {
            crate::render::models::prewarm_model_shader_textures(
                name,
                &vfs,
                &shaders,
                &settings,
                &mut tex_cache,
                &mut staged,
            );
        }
        let flags = TextureLoadFlags::default();
        assert!(
            tex_cache
                .cached_diffuse_dims("textures/test/flag_default", false, flags)
                .is_some()
        );
        assert!(
            tex_cache
                .cached_diffuse_dims("textures/test/flag_allies", false, flags)
                .is_some()
        );
        assert!(
            tex_cache
                .cached_diffuse_dims("textures/sfx/construction", false, flags)
                .is_some()
        );

        // Removing the .md3 from disk proves a second map load on the same VFS reuses the
        // retained CPU Md3LodSet Arc without touching VFS again.
        std::fs::remove_file(&md3_disk).unwrap();
        let second = prefetch_models(
            ModelPrefetchInput {
                bsp: &bsp,
                vfs: &vfs,
                precache: &precache,
                cached_gamemodels: first.gamemodels,
                cached_glb_overrides: first.glb_overrides,
                model_overrides: true,
                max_workers: 1,
            },
            None,
            None,
        );
        let second_arc = second
            .gamemodels
            .get("models/mapobjects/test_flag.md3")
            .expect("retained CPU model must survive map switch");
        assert!(Arc::ptr_eq(&first_arc, second_arc));
        assert!(second.shader_names.contains("textures/test/flag_default"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
