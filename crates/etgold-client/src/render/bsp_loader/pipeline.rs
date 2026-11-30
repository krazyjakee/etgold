//! Asynchronous map loading pipeline (`prepare_map` on `AsyncComputeTaskPool`,
//! `commit_prepared_map` on the main thread), `vid_restart` latched cvar reload, and
//! [`MapLoadState`] progress tracking.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::NoAutoAabb;
use bevy::ecs::system::SystemParam;
use bevy::light::{DirectionalLightShadowMap, NotShadowCaster};
use bevy::pbr::Lightmap;
use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, ComputeTaskPool, Task};
use etgold_bsp::{BspFace, BspMap, FaceType};
use etgold_cvar::CvarRegistry;
use etgold_physics::ClipMap;
use etgold_shader::{DeformVertexes, ShaderDef, ShaderLibrary, normalize_shader_name};
use etgold_vfs::Vfs;

use super::deforms::Q3DeformedSurface;
use super::mesh_builder::{
    BatchLightmap, MeshBatchBuilder, ShadowCasterBuilder, build_face_cluster_map,
    face_lightmap_key, initial_inline_brush_rotation, is_sky_face, is_static_brush_class,
    placed_bounds_et, should_skip_face, spawn_inline_model_part,
};
use super::pvs::{PvsCluster, PvsCullByLayers, all_scene_layers};
use super::shader_material::{build_shader_material, load_shader_textures};
use super::texture_cache::{StagedImages, TextureCache, decode_rgba_from_vfs, only_cache_holds};
use super::{
    FoliageBatch, InlineBrushModel, LoadMapRequest, LoadedMapAssets, MapVfsResource,
    MergedSunShadowSource, SubmodelMeshPart, SunShadowCasterBatch, SunShadowCasterMeta,
    find_map_spawn_transform, sun_shadow_caster_layers,
};
use crate::render::characters::CharacterCache;
use crate::render::coords::et_to_bevy_pos;
use crate::render::freecam::FreeCamController;
use crate::render::image_quality::{
    MAX_ANISOTROPY, RenderCvarState, lightmap_overbright_from_bits,
};
use crate::render::lighting::{MapEntity, MapLightmaps, build_map_lightmaps, spawn_map_lighting};
use crate::render::material::{
    Q3_META_ALLOW_FOLIAGE_SWAY, Q3EnhancedMaterial, Q3LightingModel, Q3MaterialAnimations,
    compute_exp_meta_flags, is_fog_only_shader, lighting_model, map_alpha_mode, map_cull_mode,
    material_is_unlit,
};
use crate::render::presets::RenderSettings;
use crate::render::shader_remap::ShaderRemapState;
use crate::render::sky::PrefetchedSkyFarbox;
use crate::render::visual_lab::alpha_shadows::{
    AlphaCutoutShadowBatch, compute_batch_bounds_sphere, is_alpha_cutout_shadow_eligible,
};
use crate::render::visual_lab::tinted_glass::{
    TintedGlassProjections, evaluate_tinted_glass_color, extract_tinted_glass_projections,
    is_translucent_glass_shader,
};
use crate::render::visual_lab::water_waves::{
    MAX_ADAPTIVE_WATER_VERTICES, VisualLabWaterWaves, WaterSubdivGeometry,
    subdivide_horizontal_water_mesh,
};
use crate::render::visual_lab::{
    VisualLabConfig, VisualLabFoliageSway, VisualLabRuntimeAssets, adaptive_patch_subdivisions,
};
use crate::render::weapons::WeaponAssetCache;
use crate::ui::CvarStore;
use crate::ui::video::VidRestartEvent;

/// Bundled ECS parameters for [`handle_load_map_requests_system`].
#[derive(SystemParam)]
pub struct MapLoaderParams<'w, 's> {
    pub commands: Commands<'w, 's>,
    pub vfs_res: Option<ResMut<'w, MapVfsResource>>,
    pub audio_vfs: Option<ResMut<'w, crate::audio::AudioVfs>>,
    pub session: Option<ResMut<'w, crate::bridge::ClientGameSession>>,
    pub settings: Res<'w, RenderSettings>,
    pub meshes: ResMut<'w, Assets<Mesh>>,
    pub images: ResMut<'w, Assets<Image>>,
    pub materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    /// Plain materials of the depth-only [`SunShadowCasterBatch`]es.
    pub std_materials: ResMut<'w, Assets<StandardMaterial>>,
    pub material_animations: ResMut<'w, Q3MaterialAnimations>,
    pub texture_cache: ResMut<'w, TextureCache>,
    pub loaded_map: ResMut<'w, LoadedMapAssets>,
    pub ambient: ResMut<'w, GlobalAmbientLight>,
    pub shadow_map: ResMut<'w, DirectionalLightShadowMap>,
    pub existing_map_entities: Query<'w, 's, Entity, With<MapEntity>>,
    pub freecam_query:
        Query<'w, 's, (&'static mut Transform, &'static mut FreeCamController), With<Camera3d>>,
    pub shader_remaps: ResMut<'w, ShaderRemapState>,
    pub render_cvars: Res<'w, RenderCvarState>,
    pub visual_lab: Option<Res<'w, VisualLabConfig>>,
    pub vl_runtime: Option<ResMut<'w, VisualLabRuntimeAssets>>,
    pub map_load: ResMut<'w, MapLoadState>,
    pub characters: Option<ResMut<'w, CharacterCache>>,
    pub weapons: Option<ResMut<'w, WeaponAssetCache>>,
}

/// Applies latched texture and lightmap cvars (`r_picmip`, `r_mapOverBrightBits`,
/// `r_overBrightBits`, `r_textureAnisotropy`, `r_ext_max_anisotropy`, `r_textureMode`) from `reg`
/// into [`RenderCvarState`], [`RenderSettings`], and [`TextureCache`] on `vid_restart`.
pub fn apply_latched_render_cvars(
    reg: &CvarRegistry,
    render_cvars: &mut RenderCvarState,
    settings: &mut RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
) {
    let mut next = RenderCvarState::from_registry(reg);

    // Honour `r_textureAnisotropy` alongside ET:Legacy's `r_ext_max_anisotropy`.
    if let Some(aniso_cvar) = reg.get("r_textureAnisotropy") {
        let ext_mc = reg
            .get("r_ext_max_anisotropy")
            .map_or(0, |c| c.modification_count());
        if aniso_cvar.modification_count() > ext_mc
            || (aniso_cvar.modification_count() > 0 && ext_mc == 0)
            || aniso_cvar.value() != aniso_cvar.reset_value()
        {
            next.texture.anisotropy =
                aniso_cvar.as_i32().clamp(1, i32::from(MAX_ANISOTROPY)) as u16;
        }
    }

    // ET shifts lightmap bytes by `r_mapOverBrightBits - r_overBrightBits` (clamped 0..=4);
    // `RenderCvarState` tracks both, exactly as `sync_render_cvars_system` does.
    let overbright = lightmap_overbright_from_bits(next.brightness.effective_lightmap_bits());
    if (settings.lightmap_overbright - overbright).abs() > 1e-4 {
        settings.lightmap_overbright = overbright;
    }

    let next_texture = next.texture;
    if *render_cvars != next {
        *render_cvars = next;
    }

    texture_cache.set_quality(next_texture, images);
    texture_cache.clear();
}

/// System reacting to [`VidRestartEvent`] by reloading latched texture/lightmap cvars and
/// requesting a map reload / material rebuild when a map is currently loaded.
#[allow(clippy::too_many_arguments)]
pub fn handle_vid_restart_system(
    mut events: MessageReader<VidRestartEvent>,
    cvars: Option<Res<CvarStore>>,
    mut render_cvars: ResMut<RenderCvarState>,
    mut settings: ResMut<RenderSettings>,
    mut texture_cache: ResMut<TextureCache>,
    mut images: ResMut<Assets<Image>>,
    loaded_map: Res<LoadedMapAssets>,
    mut load_map: MessageWriter<LoadMapRequest>,
) {
    if events.read().count() == 0 {
        return;
    }
    if let Some(cvars) = cvars {
        apply_latched_render_cvars(
            &cvars.0,
            &mut render_cvars,
            &mut settings,
            &mut texture_cache,
            &mut images,
        );
    }
    if let Some(map_name) = loaded_map.map_name.as_deref() {
        tracing::info!(
            map = map_name,
            picmip = render_cvars.texture.picmip,
            anisotropy = render_cvars.texture.anisotropy,
            overbright = settings.lightmap_overbright,
            "vid_restart: reloading active map with latched renderer cvars"
        );
        load_map.write(LoadMapRequest::new(map_name));
    }
}

/// Background map load in flight: BSP parsing, lightmap / texture decoding, procedural
/// PBR maps, patch tessellation, tangents, `ClipMap` and the weather ceiling run on the
/// [`AsyncComputeTaskPool`]; [`handle_load_map_requests_system`] applies the result on the main
/// thread when ready (the previous map stays loaded until then).
#[derive(Resource, Default)]
pub struct MapLoadState {
    task: Option<Task<Option<PreparedMap>>>,
    map_name: Option<String>,
    /// Published by `prepare_map` immediately after parsing the BSP (~15 ms in):
    /// `0` = pending, `1` = map has no global distance fog, `2` = map has global distance fog.
    fog_hint: Arc<AtomicU8>,
}

impl MapLoadState {
    /// `true` while a background map load is running.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.task.is_some()
    }

    /// Map name of the running background load.
    #[must_use]
    pub fn loading_map(&self) -> Option<&str> {
        self.map_name.as_deref()
    }

    /// Early global-fog hint published once the background task parses the BSP: `None` while
    /// still parsing, `Some(true)` when the map enables `DistanceFog`, `Some(false)` otherwise.
    #[must_use]
    pub fn loading_map_has_fog(&self) -> Option<bool> {
        match self.fog_hint.load(Ordering::Acquire) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }

    /// Cancels the running background load (disconnect / unload); its staged assets are
    /// dropped without ever being uploaded.
    pub fn cancel(&mut self) {
        if self.task.take().is_some() {
            tracing::debug!(map = ?self.map_name, "cancelled background map load");
        }
        self.map_name = None;
        self.fog_hint.store(0, Ordering::Release);
    }
}

/// Inputs of a background map load, snapshotted on the main thread at request time.
struct MapLoadJob {
    map_name: String,
    vfs: Arc<Vfs>,
    shaders: Arc<ShaderLibrary>,
    settings: RenderSettings,
    cvars: RenderCvarState,
    patch_subdivisions_tier: u8,
    water_tessellation_tier: u8,
    textures: TextureCache,
    images: StagedImages,
    characters: Option<CharacterCache>,
    weapons: Option<WeaponAssetCache>,
    fog_hint: Arc<AtomicU8>,
}

/// One worldspawn batch built off the main thread.
struct PreparedBatch {
    name: String,
    shader_idx: usize,
    has_lightmap: bool,
    lightmap: Option<(Handle<Image>, Rect)>,
    pvs: PvsCluster,
    mesh: Mesh,
    sway: Option<VisualLabFoliageSway>,
    water_waves: Option<VisualLabWaterWaves>,
    alpha_cutout: Option<AlphaCutoutShadowBatch>,
    deform: Option<Q3DeformedSurface>,
    deform_aabb: Option<Aabb>,
    casts_shadows: bool,
    /// Index into `PreparedMap::shadow_casters` when merged into a [`SunShadowCasterBatch`].
    shadow_caster_group: Option<usize>,
    /// Foliage-only batch, shown / hidden live by `r_drawfoliage` ([`FoliageBatch`]).
    foliage: bool,
}

/// One [`SunShadowCasterBatch`] built off the main thread.
struct PreparedShadowCaster {
    name: String,
    pvs: PvsCluster,
    mesh: Mesh,
    /// `(cull_mode, double_sided)` shared by every merged surface.
    cull: (Option<bevy::render::render_resource::Face>, bool),
    /// Normalized BSP shader names merged into this caster.
    shaders: BTreeSet<String>,
}

/// One inline brush submodel part built off the main thread.
struct PreparedPart {
    shader_idx: usize,
    has_lightmap: bool,
    lightmap: Option<Handle<Image>>,
    lightmap_uv_rect: Rect,
    mesh: Mesh,
    deform: Option<Q3DeformedSurface>,
    deform_aabb: Option<Aabb>,
    casts_shadows: bool,
    shadow_only_cull: Option<(Option<bevy::render::render_resource::Face>, bool)>,
}

/// Initial placement of a visible inline brush entity.
struct PreparedPlacement {
    model_idx: usize,
    transform: Transform,
    static_pvs: Option<PvsCluster>,
}

/// Everything a background map load produced; applied by [`commit_prepared_map`].
pub struct PreparedMap {
    map_name: String,
    vfs: Arc<Vfs>,
    bsp: Arc<BspMap>,
    shaders: Arc<ShaderLibrary>,
    settings: RenderSettings,
    weather: crate::vfx::WeatherKind,
    ceiling: crate::vfx::SkyCeilingMap,
    clip: Arc<ClipMap>,
    lightmaps: MapLightmaps,
    textures: TextureCache,
    images: StagedImages,
    world_batches: Vec<PreparedBatch>,
    shadow_casters: Vec<PreparedShadowCaster>,
    inline_parts: Vec<(usize, Vec<PreparedPart>)>,
    placements: Vec<PreparedPlacement>,
    sky_clusters: Vec<i32>,
    sky_farbox: Option<PrefetchedSkyFarbox>,
    foliage_instances: usize,
    water_batches: usize,
    water_subdivided_vertices: usize,
    alpha_shadow_batches: usize,
    tinted_glass: TintedGlassProjections,
    spawn_transform: Transform,
    characters: Option<CharacterCache>,
    weapons: Option<WeaponAssetCache>,
    prefetched_gamemodels: HashMap<String, Arc<etgold_models::Md3LodSet>>,
}

/// System listening for [`LoadMapRequest`] messages to load or switch IBSP v47 maps live.
///
/// A request snapshots the renderer state and starts a background load; the system
/// polls it every frame and applies the finished map, which marks [`LoadedMapAssets`] changed
/// on the frame the new map becomes current (the contract `finish_loading_system` and every
/// per-map system rely on). Without an [`AsyncComputeTaskPool`] the load runs inline.
pub fn handle_load_map_requests_system(
    mut requests: MessageReader<LoadMapRequest>,
    mut params: MapLoaderParams,
) {
    if let Some(last_req) = requests.read().last().cloned() {
        start_map_load(&last_req.map_name, &mut params);
    }

    let Some(task) = params.map_load.task.as_mut() else {
        return;
    };
    let Some(result) = bevy::tasks::futures::check_ready(task) else {
        return;
    };
    params.map_load.task = None;
    params.map_load.map_name = None;
    params.map_load.fog_hint.store(0, Ordering::Release);
    if let Some(prepared) = result {
        commit_prepared_map(prepared, &mut params);
    }
}

/// Snapshots renderer state into a [`MapLoadJob`] and starts it (replacing any running load).
fn start_map_load(map_name: &str, params: &mut MapLoaderParams) {
    let Some(vfs_ref) = params.vfs_res.as_deref() else {
        tracing::warn!(map = %map_name, "cannot load map: MapVfsResource is not inserted");
        return;
    };
    if vfs_ref.vfs.needs_local_map_scope(map_name) {
        let config = vfs_ref.vfs.config().clone();
        match crate::config::build_vfs(config) {
            Ok(mut scoped) => {
                scoped.set_local_map_scope(Some(map_name));
                let next = MapVfsResource::new(scoped);
                if let Some(audio) = params.audio_vfs.as_deref_mut() {
                    audio.0 = Arc::clone(&next.vfs);
                }
                if let Some(session) = params.session.as_deref_mut() {
                    session.vfs = Some(Arc::clone(&next.vfs));
                }
                if let Some(vfs_res) = params.vfs_res.as_deref_mut() {
                    *vfs_res = next;
                }
                tracing::info!(map = %map_name, "scoped local VFS to active map");
            }
            Err(err) => {
                tracing::warn!(map = %map_name, %err, "failed to scope local VFS to active map");
            }
        }
    }
    let Some(vfs_res) = params.vfs_res.as_deref() else {
        return;
    };
    let vfs = Arc::clone(&vfs_res.vfs);
    let shaders = Arc::clone(&vfs_res.shaders);
    params.map_load.cancel();

    let settings = params.settings.clone();
    let cvars = params.render_cvars.clone();
    let eff_vl = params
        .visual_lab
        .as_deref()
        .map(|cfg| cfg.effective(settings.preset, Some(map_name)))
        .unwrap_or_default();
    let sidecar_root = eff_vl
        .pbr_sidecars
        .then(|| {
            params
                .vl_runtime
                .as_deref()
                .and_then(|rt| rt.sidecar_dir.clone())
        })
        .flatten();
    let texture_cache = &mut *params.texture_cache;
    texture_cache.sync_vfs(&vfs);
    texture_cache.configure_visual_lab(eff_vl.multi_scale_normals, sidecar_root);
    texture_cache.set_pom_heights(eff_vl.pom);
    // Latched image quality: `r_picmip` / filtering apply from this load on.
    // GPU-only cached textures cannot have their sampler retuned in place, so clear the cache
    // to re-decode them with the new sampler settings.
    if !texture_cache.set_quality(cvars.texture, &mut params.images) {
        texture_cache.clear();
    }
    texture_cache.begin_map_generation();

    let fog_hint = Arc::new(AtomicU8::new(0));
    params.map_load.fog_hint = Arc::clone(&fog_hint);

    let job = MapLoadJob {
        map_name: map_name.to_owned(),
        vfs,
        shaders,
        water_tessellation_tier: if settings.water_quality() > 0.05 {
            eff_vl.water_tessellation
        } else {
            0
        },
        settings,
        cvars,
        patch_subdivisions_tier: eff_vl.patch_subdivisions,
        textures: texture_cache.staging_copy(),
        images: StagedImages::new(&params.images),
        characters: params
            .characters
            .as_deref()
            .map(CharacterCache::staging_copy),
        weapons: params
            .weapons
            .as_deref()
            .map(WeaponAssetCache::staging_copy),
        fog_hint,
    };
    params.map_load.map_name = Some(map_name.to_owned());
    if let Some(pool) = AsyncComputeTaskPool::try_get() {
        params.map_load.task = Some(pool.spawn(async move { prepare_map(job) }));
    } else {
        params.map_load.map_name = None;
        if let Some(prepared) = prepare_map(job) {
            commit_prepared_map(prepared, params);
        }
    }
}

/// Splits `items` round-robin across `ComputeTaskPool` worker threads when available, running
/// `f` on each chunk in parallel and collecting all results. Falls back to sequential execution
/// in minimal/headless worlds without a task pool.
fn parallel_map_chunks<T: Send, R: Send + 'static>(
    items: Vec<T>,
    f: impl Fn(Vec<T>) -> Vec<R> + Sync,
) -> Vec<R> {
    let Some(pool) = ComputeTaskPool::try_get() else {
        return f(items);
    };
    let workers = pool.thread_num().clamp(1, items.len().max(1));
    if workers <= 1 || items.len() <= 2 {
        return f(items);
    }
    let mut buckets: Vec<Vec<T>> = (0..workers)
        .map(|_| Vec::with_capacity(items.len().div_ceil(workers)))
        .collect();
    for (idx, item) in items.into_iter().enumerate() {
        buckets[idx % workers].push(item);
    }
    let f = &f;
    let chunks = pool.scope(|scope| {
        for bucket in buckets {
            if !bucket.is_empty() {
                scope.spawn(async move { f(bucket) });
            }
        }
    });
    let total: usize = chunks.iter().map(Vec::len).sum();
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

/// Worker half of a map load: everything that does not need the ECS world.
fn prepare_map(job: MapLoadJob) -> Option<PreparedMap> {
    let t_start = std::time::Instant::now();
    let MapLoadJob {
        map_name,
        vfs,
        shaders,
        settings,
        cvars,
        patch_subdivisions_tier,
        water_tessellation_tier,
        mut textures,
        mut images,
        mut characters,
        mut weapons,
        fog_hint,
    } = job;

    let mut bsp = match BspMap::load_from_vfs(&vfs, &map_name) {
        Ok(map) => Arc::new(map),
        Err(err) => {
            tracing::error!(map = %map_name, error = %err, "failed to load BSP map");
            return None;
        }
    };

    // Publish global distance-fog presence immediately (~15 ms in) so canonical pipeline warmup
    // compiles with the exact `DISTANCE_FOG` state this map needs (e.g. off on `fueldump`, on on
    // `oasis` / `radar` / `goldrush` / `battery`).
    let has_global_fog = crate::render::fog::map_fog_sources(&bsp, &shaders)
        .0
        .is_some();
    fog_hint.store(if has_global_fog { 2 } else { 1 }, Ordering::Release);

    // Map weather (`worldspawn` "atmosphere", e.g. radar `T=RAIN,...`) and the roof-clipping
    // ceiling map used by the rain / snow particles in `vfx::weather`.
    let weather = crate::vfx::detect_map_weather(&bsp);
    let patch_subdiv = adaptive_patch_subdivisions(&bsp, patch_subdivisions_tier);

    // Run independent BSP preprocessing passes concurrently across `ComputeTaskPool`:
    // weather ceiling map, collision `ClipMap`, face-to-PVS-cluster table, and lightmap atlas.
    let (ceiling, clip, face_clusters, lightmaps) = if let Some(pool) = ComputeTaskPool::try_get()
        && pool.thread_num() > 1
    {
        let bsp_ref = &*bsp;
        let vfs_ref = &*vfs;
        let map_name_ref = map_name.as_str();
        let overbright = settings.lightmap_overbright;
        let mut lm_images = images.fork();
        let mut ceiling_out = None;
        let mut clip_out = None;
        let mut clusters_out = None;
        let mut lightmaps_out = None;
        pool.scope(|scope| {
            scope.spawn(async {
                if weather != crate::vfx::WeatherKind::None {
                    tracing::info!(map = %map_name_ref, ?weather, "map weather enabled");
                    ceiling_out = Some(crate::vfx::SkyCeilingMap::from_bsp(
                        bsp_ref,
                        crate::vfx::DEFAULT_SKY_CELL_SIZE,
                    ));
                } else {
                    ceiling_out = Some(crate::vfx::SkyCeilingMap::empty());
                }
            });
            scope.spawn(async {
                clip_out = Some(Arc::new(ClipMap::from_bsp(bsp_ref)));
            });
            scope.spawn(async {
                clusters_out = Some(build_face_cluster_map(bsp_ref));
            });
            scope.spawn(async {
                lightmaps_out = Some(build_map_lightmaps(
                    bsp_ref,
                    vfs_ref,
                    map_name_ref,
                    &mut lm_images,
                    overbright,
                ));
            });
        });
        images.extend(lm_images);
        (
            ceiling_out.expect("ceiling task"),
            clip_out.expect("clip task"),
            clusters_out.expect("clusters task"),
            lightmaps_out.expect("lightmaps task"),
        )
    } else {
        let ceiling = if weather != crate::vfx::WeatherKind::None {
            tracing::info!(map = %map_name, ?weather, "map weather enabled");
            crate::vfx::SkyCeilingMap::from_bsp(&bsp, crate::vfx::DEFAULT_SKY_CELL_SIZE)
        } else {
            crate::vfx::SkyCeilingMap::empty()
        };
        let clip = Arc::new(ClipMap::from_bsp(&bsp));
        let face_clusters = build_face_cluster_map(&bsp);
        let lightmaps = build_map_lightmaps(
            &bsp,
            &vfs,
            &map_name,
            &mut images,
            settings.lightmap_overbright,
        );
        (ceiling, clip, face_clusters, lightmaps)
    };
    // The decoded pages own the lightmap texels now; drop the raw RGB8 lump.
    if let Some(map) = Arc::get_mut(&mut bsp) {
        map.lightmaps = Vec::new();
    }
    // Tangents only feed normal / height maps, which exist only with procedural PBR maps on
    // lit non-water surfaces (skipping unlit / foliage / water saves MikkTSpace CPU time and
    // avoids unnecessary `VERTEX_TANGENTS` pipeline permutations).
    let want_tangents = settings.profile().procedural_normals;

    // Borrow each ShaderDef from the library instead of cloning it.
    let shader_defs: Vec<std::borrow::Cow<'_, ShaderDef>> = bsp
        .shaders
        .iter()
        .map(|s| shaders.get_or_default_cow(&s.name))
        .collect();

    let lightmap_key =
        |face: &BspFace, shader_def: &ShaderDef| face_lightmap_key(&lightmaps, face, shader_def);
    let overbright = settings.lightmap_overbright;

    let t_pre = t_start.elapsed().as_millis();
    // 1. Batch worldspawn (*0) faces by `(spatial_cell, shader_idx, lightmap_num)`, unioning
    // all leaves' PVS clusters per batch so draw-call / entity count drops substantially while
    // retaining spatial frustum & PVS bounds.
    // Static opaque and alpha-masked non-deformed non-foliage geometry coalesces map-wide into
    // `[0, 0, 0]` (ET BSPs are ~30k–100k triangles total, so halving draw calls and shadow
    // casters beats cell splitting on both CPU submission and GPU preprocessing). Foliage,
    // transparent/blended, water, and CPU-deformed faces keep 4096-unit spatial cells for
    // back-to-front sorting, frustum culling, and localized vertex updates.
    const WORLD_BATCH_CELL_SIZE: f32 = 4096.0;
    let face_spatial_cell = |face: &BspFace| -> [i32; 3] {
        let center = if let Some(verts) = bsp.face_vertices(face)
            && !verts.is_empty()
        {
            let sample_verts = if face.face_type == FaceType::Foliage {
                let num_verts = usize::try_from(face.patch_height).unwrap_or(0);
                if num_verts < verts.len() {
                    &verts[num_verts..]
                } else {
                    verts
                }
            } else {
                verts
            };
            let mut mins = glam::Vec3::splat(f32::INFINITY);
            let mut maxs = glam::Vec3::splat(f32::NEG_INFINITY);
            let mut any_finite = false;
            for v in sample_verts {
                if v.position.is_finite() {
                    mins = mins.min(v.position);
                    maxs = maxs.max(v.position);
                    any_finite = true;
                }
            }
            if any_finite {
                (mins + maxs) * 0.5
            } else {
                glam::Vec3::ZERO
            }
        } else if face.lightmap_origin.is_finite() {
            face.lightmap_origin
        } else {
            glam::Vec3::ZERO
        };
        if !center.is_finite() {
            return [0, 0, 0];
        }
        [
            (center.x / WORLD_BATCH_CELL_SIZE).floor() as i32,
            (center.y / WORLD_BATCH_CELL_SIZE).floor() as i32,
            (center.z / WORLD_BATCH_CELL_SIZE).floor() as i32,
        ]
    };

    // Key: `(cell, shader, lightmap binding, unclustered)`. Faces referenced by no clustered
    // leaf get their own always-visible batch instead of poisoning a clustered batch with `-1`
    // (which `BspVisData` treats as visible from everywhere).
    // Foliage faces batch apart (last key field) so `r_drawfoliage` can toggle them live.
    let mut world_batches: HashMap<([i32; 3], usize, BatchLightmap, bool, bool), MeshBatchBuilder> =
        HashMap::new();
    // ET bakes the `r_drawfoliage` height scale at load; `0` only hides foliage (per frame).
    let foliage_scale = if cvars.draw_foliage > 0.0 {
        cvars.draw_foliage
    } else {
        1.0
    };
    let mut sky_clusters: BTreeSet<i32> = BTreeSet::new();

    if let Some(ws_model) = bsp.worldspawn_model() {
        for face_idx in ws_model.face_range {
            let face = &bsp.faces[face_idx];
            let Ok(shader_idx) = usize::try_from(face.shader_num) else {
                continue;
            };
            let Some(shader_def) = shader_defs.get(shader_idx).map(|d| &**d) else {
                continue;
            };
            if is_sky_face(&bsp, face, shader_def) {
                sky_clusters.extend(face_clusters[face_idx].iter().copied());
            }
            if should_skip_face(&bsp, face, shader_def) {
                continue;
            }
            let clusters_for_face = &face_clusters[face_idx];
            let foliage = face.face_type == FaceType::Foliage;
            let needs_spatial_cell = foliage
                || !shader_def.deform_vertexes.is_empty()
                || shader_def.pbr_hint.is_water
                || !matches!(
                    map_alpha_mode(shader_def),
                    AlphaMode::Opaque | AlphaMode::Mask(_)
                );
            let cell = if needs_spatial_cell {
                face_spatial_cell(face)
            } else {
                [0, 0, 0]
            };
            let (lm_key, lm_tile) = lightmap_key(face, shader_def);
            let unclustered = clusters_for_face.is_empty();

            let batch = world_batches
                .entry((cell, shader_idx, lm_key, unclustered, foliage))
                .or_insert_with(|| {
                    let has_lm = lm_key.has_lightmap();
                    let mut builder = MeshBatchBuilder::for_shader(shader_def, has_lm, overbright);
                    builder.foliage_height_scale = Some(foliage_scale);
                    builder.patch_subdivisions = patch_subdiv;
                    // Skip tangents on water, fog-only, CPU-deformed and unlit
                    // batches.
                    builder.want_tangents = want_tangents
                        && !shader_def.pbr_hint.is_water
                        && !is_fog_only_shader(shader_def)
                        && builder.deform.is_none()
                        && !material_is_unlit(shader_def, has_lm);
                    builder
                });
            batch.clusters.extend(clusters_for_face.iter().copied());
            batch.uv1_tile = lm_tile;
            batch.append_face(&bsp, face_idx, face);
        }
    }

    // Every `(shader, has_lightmap)` material the map needs: its textures are decoded here.
    let mut material_keys: BTreeSet<(usize, bool)> = BTreeSet::new();
    type ShadowGroupKey = (
        [i32; 3],
        (Option<bevy::render::render_resource::Face>, bool),
        bool,
    );
    let mut shadow_group_indices: HashMap<ShadowGroupKey, usize> = HashMap::new();
    let mut shadow_group_builders: Vec<(ShadowGroupKey, ShadowCasterBuilder)> = Vec::new();
    let mut foliage_instances = 0usize;

    struct WorldBatchWork {
        name: String,
        shader_idx: usize,
        has_lightmap: bool,
        lightmap: Option<(Handle<Image>, Rect)>,
        pvs: PvsCluster,
        builder: MeshBatchBuilder,
        allow_sway: bool,
        is_water: bool,
        alpha_cutout_eligible: bool,
        deform_vertexes: Option<Vec<DeformVertexes>>,
        casts_shadows: bool,
        shadow_caster_group: Option<usize>,
        foliage: bool,
    }
    let mut remaining_water_verts = MAX_ADAPTIVE_WATER_VERTICES;
    let mut water_subdivided_vertices = 0usize;
    let mut world_work = Vec::with_capacity(world_batches.len());
    for ((cell, shader_idx, lm_key, unclustered, foliage), mut builder) in world_batches {
        foliage_instances += builder.foliage_instances;
        if builder.is_empty() {
            continue;
        }
        // Empty = unclustered batch: potentially visible from every cluster.
        let pvs = PvsCluster::from_clusters(builder.clusters.iter().copied().collect());
        let lightmap = lm_key.resolve(&lightmaps);
        let has_lightmap = lightmap.is_some();
        material_keys.insert((shader_idx, has_lightmap));
        let def = shader_defs.get(shader_idx).map(|d| &**d);
        let has_deform = builder.deform.is_some() && def.is_some();
        let allow_sway = !has_deform
            && def.is_some_and(|def| {
                (compute_exp_meta_flags(def, has_lightmap, None) & Q3_META_ALLOW_FOLIAGE_SWAY) != 0
            });
        let is_water = !has_deform && def.is_some_and(|def| def.pbr_hint.is_water);
        if is_water && water_tessellation_tier > 0 && remaining_water_verts >= 3 {
            // Visual-only horizontal water subdivision; ClipMap is never touched.
            let added = subdivide_horizontal_water_mesh(
                &mut WaterSubdivGeometry {
                    positions: &mut builder.positions,
                    normals: &mut builder.normals,
                    uv0s: &mut builder.uv0s,
                    uv1s: &mut builder.uv1s,
                    colors: &mut builder.colors,
                    tangents: &mut builder.tangents,
                    indices: &mut builder.indices,
                },
                water_tessellation_tier,
                &mut remaining_water_verts,
            );
            water_subdivided_vertices += added;
        }
        let alpha_cutout_eligible = def.is_some_and(is_alpha_cutout_shadow_eligible);
        let deform_vertexes = if has_deform {
            def.map(|d| d.deform_vertexes.clone())
        } else {
            None
        };
        // Foliage-only batches (grass / bushes) skip the alpha-tested CSM passes.
        let foliage_only = builder.solid_faces == 0;
        let mut casts_shadows =
            !foliage_only && !def.is_some_and(|def| should_skip_shadow_caster(def, has_lightmap));
        let mut shadow_caster_group = None;
        // Static opaque casters merge into their cell's depth-only sun caster; alpha-tested
        // (cut-out), deformed and swaying batches keep casting with their own material.
        if casts_shadows
            && !has_deform
            && !allow_sway
            && let Some(def) = def
            && map_alpha_mode(def) == AlphaMode::Opaque
        {
            let group_key = (cell, map_cull_mode(def.cull), unclustered);
            let group_idx = *shadow_group_indices.entry(group_key).or_insert_with(|| {
                let idx = shadow_group_builders.len();
                shadow_group_builders.push((group_key, ShadowCasterBuilder::default()));
                idx
            });
            let bsp_shader_name = bsp
                .shaders
                .get(shader_idx)
                .map_or(def.name.as_str(), |s| s.name.as_str());
            let group = &mut shadow_group_builders[group_idx].1;
            group.append_batch(&builder);
            group.shaders.insert(normalize_shader_name(bsp_shader_name));
            casts_shadows = false;
            shadow_caster_group = Some(group_idx);
        }
        world_work.push(WorldBatchWork {
            name: format!(
                "WorldBatch_{}_{}_{}_s{shader_idx}_lm{}",
                cell[0],
                cell[1],
                cell[2],
                lm_key.label()
            ),
            shader_idx,
            has_lightmap,
            lightmap,
            pvs,
            builder,
            allow_sway,
            is_water,
            alpha_cutout_eligible,
            deform_vertexes,
            casts_shadows,
            shadow_caster_group,
            foliage,
        });
    }

    // Build all world batch meshes (including MikkTSpace tangent generation) in parallel.
    let prepared_batches: Vec<PreparedBatch> = parallel_map_chunks(world_work, |chunk| {
        chunk
            .into_iter()
            .map(|mut work| {
                let deform_aabb = work
                    .deform_vertexes
                    .as_deref()
                    .and_then(|deforms| work.builder.deform_aabb(deforms));
                let deform =
                    work.builder.deform.take().zip(work.deform_vertexes).map(
                        |(capture, deforms)| Q3DeformedSurface::from_capture(deforms, capture),
                    );
                let sway = work.allow_sway.then(|| {
                    VisualLabFoliageSway::from_geometry(&work.builder.positions, &work.builder.uv0s)
                });
                let water_waves = work
                    .is_water
                    .then(|| {
                        VisualLabWaterWaves::from_geometry(
                            &work.builder.positions,
                            &work.builder.normals,
                            &work.builder.indices,
                        )
                    })
                    .flatten();
                let alpha_cutout = work.alpha_cutout_eligible.then(|| {
                    let (center, radius) = compute_batch_bounds_sphere(&work.builder.positions);
                    AlphaCutoutShadowBatch {
                        default_casts_shadows: work.casts_shadows,
                        center,
                        radius,
                    }
                });
                let mut mesh = work.builder.build_mesh();
                if deform.is_none() && sway.is_none() && water_waves.is_none() {
                    // Static geometry is never touched on the CPU again: GPU-only after upload.
                    mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
                }
                PreparedBatch {
                    name: work.name,
                    shader_idx: work.shader_idx,
                    has_lightmap: work.has_lightmap,
                    lightmap: work.lightmap,
                    pvs: work.pvs,
                    mesh,
                    sway,
                    water_waves,
                    alpha_cutout,
                    deform,
                    deform_aabb,
                    casts_shadows: work.casts_shadows,
                    shadow_caster_group: work.shadow_caster_group,
                    foliage: work.foliage,
                }
            })
            .collect()
    });
    let water_batches = prepared_batches
        .iter()
        .filter(|b| b.water_waves.is_some())
        .count();
    let alpha_shadow_batches = prepared_batches
        .iter()
        .filter(|b| b.alpha_cutout.is_some())
        .count();

    let shadow_casters: Vec<PreparedShadowCaster> = shadow_group_builders
        .into_iter()
        .map(|((cell, cull, _), group)| {
            let pvs = PvsCluster::from_clusters(group.clusters.iter().copied().collect());
            let shaders = group.shaders.clone();
            PreparedShadowCaster {
                name: format!(
                    "SunShadowCasterBatch_{}_{}_{}_{:?}",
                    cell[0], cell[1], cell[2], cull.0
                ),
                pvs,
                mesh: group.build_mesh(),
                cull,
                shaders,
            }
        })
        .collect();

    // 2. Build inline brush submodels (*1, *2, ...) as separate mesh parts stored in LoadedMapAssets.
    struct InlinePartWork {
        model_idx: usize,
        shader_idx: usize,
        has_lightmap: bool,
        lightmap: Option<Handle<Image>>,
        lightmap_uv_rect: Rect,
        builder: MeshBatchBuilder,
        deform_vertexes: Option<Vec<DeformVertexes>>,
        casts_shadows: bool,
    }
    let mut inline_work: Vec<InlinePartWork> = Vec::new();
    let mut inline_shadow_parts: Vec<(usize, PreparedPart)> = Vec::new();
    for sub in bsp.inline_models() {
        let mut sub_batches: HashMap<(usize, BatchLightmap), MeshBatchBuilder> = HashMap::new();
        for face_idx in sub.face_range {
            let face = &bsp.faces[face_idx];
            let Ok(shader_idx) = usize::try_from(face.shader_num) else {
                continue;
            };
            let Some(shader_def) = shader_defs.get(shader_idx).map(|d| &**d) else {
                continue;
            };
            if should_skip_face(&bsp, face, shader_def) {
                continue;
            }
            let (lm_key, lm_tile) = lightmap_key(face, shader_def);
            let batch = sub_batches.entry((shader_idx, lm_key)).or_insert_with(|| {
                let has_lm = lm_key.has_lightmap();
                let mut b = MeshBatchBuilder::for_shader(shader_def, has_lm, overbright);
                b.patch_subdivisions = patch_subdiv;
                b.want_tangents = want_tangents
                    && !shader_def.pbr_hint.is_water
                    && !is_fog_only_shader(shader_def)
                    && b.deform.is_none()
                    && !material_is_unlit(shader_def, has_lm);
                b
            });
            batch.uv1_tile = lm_tile;
            batch.append_face(&bsp, face_idx, face);
        }

        // Skip shadow casting on tiny non-structural inline brush models (switches/buttons) and
        // merge >= 2 opaque shadow-casting parts of the same submodel & cull mode into a single
        // depth-only shadow caster mesh (just like worldspawn `SunShadowCasterBatch`).
        let sub_extent = (sub.maxs - sub.mins).abs().max_element();
        let sub_casts_shadows = sub_extent.is_finite() && sub_extent >= 16.0;
        let start_idx = inline_work.len();
        let mut opaque_cull_counts: HashMap<
            (Option<bevy::render::render_resource::Face>, bool),
            usize,
        > = HashMap::new();

        for ((shader_idx, lm_key), builder) in sub_batches {
            if builder.is_empty() {
                continue;
            }
            let lm_binding = lm_key.resolve(&lightmaps);
            let has_lightmap = lm_binding.is_some();
            material_keys.insert((shader_idx, has_lightmap));
            let def = shader_defs.get(shader_idx).map(|d| &**d);
            let deform_vertexes = if builder.deform.is_some() {
                def.map(|d| d.deform_vertexes.clone())
            } else {
                None
            };
            let casts_shadows = sub_casts_shadows
                && builder.solid_faces > 0
                && !def.is_some_and(|def| should_skip_shadow_caster(def, has_lightmap));
            if casts_shadows
                && deform_vertexes.is_none()
                && let Some(def) = def
                && map_alpha_mode(def) == AlphaMode::Opaque
            {
                *opaque_cull_counts
                    .entry(map_cull_mode(def.cull))
                    .or_insert(0) += 1;
            }
            let (lightmap, lightmap_uv_rect) = match lm_binding {
                Some((image, rect)) => (Some(image), rect),
                None => (None, Rect::new(0.0, 0.0, 1.0, 1.0)),
            };
            inline_work.push(InlinePartWork {
                model_idx: sub.index,
                shader_idx,
                has_lightmap,
                lightmap,
                lightmap_uv_rect,
                builder,
                deform_vertexes,
                casts_shadows,
            });
        }

        // Merge any cull group with >= 2 opaque shadow-casting parts into one depth-only caster.
        let mut merged_shadow_builders: HashMap<
            (Option<bevy::render::render_resource::Face>, bool),
            ShadowCasterBuilder,
        > = HashMap::new();
        for work in &mut inline_work[start_idx..] {
            if !work.casts_shadows || work.deform_vertexes.is_some() {
                continue;
            }
            let Some(def) = shader_defs.get(work.shader_idx).map(|d| &**d) else {
                continue;
            };
            if map_alpha_mode(def) != AlphaMode::Opaque {
                continue;
            }
            let cull = map_cull_mode(def.cull);
            if opaque_cull_counts.get(&cull).copied().unwrap_or(0) >= 2 {
                merged_shadow_builders
                    .entry(cull)
                    .or_default()
                    .append_batch(&work.builder);
                work.casts_shadows = false;
            }
        }
        for (cull, sb) in merged_shadow_builders {
            inline_shadow_parts.push((
                sub.index,
                PreparedPart {
                    shader_idx: 0,
                    has_lightmap: false,
                    lightmap: None,
                    lightmap_uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                    mesh: sb.build_mesh(),
                    deform: None,
                    deform_aabb: None,
                    casts_shadows: true,
                    shadow_only_cull: Some(cull),
                },
            ));
        }
    }

    let built_inline: Vec<(usize, PreparedPart)> = parallel_map_chunks(inline_work, |chunk| {
        chunk
            .into_iter()
            .map(|mut work| {
                let deform_aabb = work
                    .deform_vertexes
                    .as_deref()
                    .and_then(|deforms| work.builder.deform_aabb(deforms));
                let deform =
                    work.builder.deform.take().zip(work.deform_vertexes).map(
                        |(capture, deforms)| Q3DeformedSurface::from_capture(deforms, capture),
                    );
                let mut mesh = work.builder.build_mesh();
                if deform.is_none() {
                    // Deformed parts are cloned per placement on the CPU; static ones never.
                    mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
                }
                (
                    work.model_idx,
                    PreparedPart {
                        shader_idx: work.shader_idx,
                        has_lightmap: work.has_lightmap,
                        lightmap: work.lightmap,
                        lightmap_uv_rect: work.lightmap_uv_rect,
                        mesh,
                        deform,
                        deform_aabb,
                        casts_shadows: work.casts_shadows,
                        shadow_only_cull: None,
                    },
                )
            })
            .collect()
    });
    let mut inline_by_model: HashMap<usize, Vec<PreparedPart>> = HashMap::new();
    for (model_idx, part) in built_inline.into_iter().chain(inline_shadow_parts) {
        inline_by_model.entry(model_idx).or_default().push(part);
    }

    // Initial placement for visible inline brush entities (doors, bridges, props).
    let mut placements = Vec::new();
    for ent in &bsp.entities {
        let Some(model_idx) = ent.inline_model_index() else {
            continue;
        };
        if model_idx == 0 {
            continue;
        }
        if ent
            .classname()
            .is_some_and(|c| c.starts_with("trigger_") || c == "func_invisible_user")
        {
            continue;
        }
        if !inline_by_model.contains_key(&model_idx) {
            continue;
        }
        let origin_bevy = ent
            .origin()
            .filter(|o| o.is_finite())
            .map(et_to_bevy_pos)
            .filter(|p| p.is_finite())
            .unwrap_or(Vec3::ZERO);
        let rot_bevy = initial_inline_brush_rotation(ent);
        let transform = Transform::from_translation(origin_bevy).with_rotation(rot_bevy);
        // Static brush models (never moved by the server) get PVS clusters from their placed
        // bounds; movers keep being drawn from everywhere.
        let static_pvs = ent
            .classname()
            .filter(|c| is_static_brush_class(c))
            .and_then(|_| bsp.submodel_info(model_idx))
            .filter(|info| info.mins.is_finite() && info.maxs.is_finite())
            .map(|info| {
                let (mins, maxs) = placed_bounds_et(info.mins, info.maxs, &transform);
                PvsCluster::from_clusters(bsp.box_clusters(mins, maxs))
            });
        placements.push(PreparedPlacement {
            model_idx,
            transform,
            static_pvs,
        });
    }
    let inline_parts: Vec<(usize, Vec<PreparedPart>)> = inline_by_model.into_iter().collect();

    let t_meshes = t_start.elapsed().as_millis();
    // 3. Pre-warm stock characters, held weapons, and `misc_gamemodel` LOD sets concurrently so
    // we have the full set of map + model shader textures to decode in parallel, and keep the
    // parsed `Md3LodSet`s so `spawn_misc_gamemodels_system` does zero VFS/MD3 parsing on main.
    let mut gamemodel_paths: Vec<String> = crate::render::gamemodels::extract_misc_gamemodels(&bsp)
        .into_iter()
        .map(|spawn| spawn.model)
        .collect();
    gamemodel_paths.sort_unstable();
    gamemodel_paths.dedup();

    let mut model_shader_names: BTreeSet<String> = BTreeSet::new();
    let loaded_gamemodels: Vec<(String, Arc<etgold_models::Md3LodSet>)> = if let Some(pool) =
        ComputeTaskPool::try_get()
        && pool.thread_num() > 1
    {
        let vfs_ref = &*vfs;
        let mut char_shaders = Vec::new();
        let mut weap_shaders = Vec::new();
        let mut gm_loaded = Vec::new();
        pool.scope(|scope| {
            if let Some(chars) = characters.as_mut() {
                scope.spawn(async {
                    chars.prewarm_stock(vfs_ref);
                    char_shaders = chars.stock_surface_shaders();
                });
            }
            if let Some(weaps) = weapons.as_mut() {
                scope.spawn(async {
                    weap_shaders = weaps.prewarm_stock(vfs_ref);
                });
            }
            scope.spawn(async {
                gm_loaded = parallel_map_chunks(gamemodel_paths, |chunk| {
                    chunk
                        .into_iter()
                        .filter_map(|path| {
                            let set =
                                etgold_models::Md3LodSet::load_from_vfs(vfs_ref, &path).ok()?;
                            Some((path.to_ascii_lowercase(), Arc::new(set)))
                        })
                        .collect()
                });
            });
        });
        model_shader_names.extend(char_shaders);
        model_shader_names.extend(weap_shaders);
        gm_loaded
    } else {
        if let Some(characters) = characters.as_mut() {
            characters.prewarm_stock(&vfs);
            model_shader_names.extend(characters.stock_surface_shaders());
        }
        if let Some(weapons) = weapons.as_mut() {
            model_shader_names.extend(weapons.prewarm_stock(&vfs));
        }
        gamemodel_paths
            .into_iter()
            .filter_map(|path| {
                let set = etgold_models::Md3LodSet::load_from_vfs(&vfs, &path).ok()?;
                Some((path.to_ascii_lowercase(), Arc::new(set)))
            })
            .collect()
    };
    let mut prefetched_gamemodels: HashMap<String, Arc<etgold_models::Md3LodSet>> =
        HashMap::with_capacity(loaded_gamemodels.len());
    for (lower, set) in loaded_gamemodels {
        for lod in &set.lods {
            for idx in 0..lod.surfaces.len() {
                if let Some(shader) = lod.resolve_shader(idx, None) {
                    model_shader_names.insert(shader.to_owned());
                }
            }
        }
        prefetched_gamemodels.insert(lower, set);
    }

    let t_models = t_start.elapsed().as_millis();
    // 4. Decode / generate every map & model texture (diffuse, animMap frames, stage layers,
    // procedural PBR maps) plus the sky farbox in parallel across `ComputeTaskPool`.
    // Ensure the checkerboard fallback handle exists once before forking per-worker caches.
    let _ = textures.missing_fallback(&mut images);
    enum TextureWorkItem {
        MapShader {
            shader_idx: usize,
            has_lightmap: bool,
        },
        ModelShader(String),
    }

    let workers = ComputeTaskPool::try_get()
        .map_or(1, |p| p.thread_num())
        .max(1);
    let sky_farbox: Option<PrefetchedSkyFarbox> = if workers <= 1 {
        for &(shader_idx, has_lightmap) in &material_keys {
            let fallback;
            let def = match shader_defs.get(shader_idx) {
                Some(def) => &**def,
                None => {
                    fallback = ShaderLibrary::default_for_texture("missing");
                    &fallback
                }
            };
            load_shader_textures(
                def,
                has_lightmap,
                false,
                &vfs,
                &settings,
                &mut textures,
                &mut images,
            );
        }
        for model_shader in &model_shader_names {
            crate::render::models::prewarm_model_shader_textures(
                model_shader,
                &vfs,
                &shaders,
                &settings,
                &mut textures,
                &mut images,
            );
        }
        crate::render::sky::prefetch_sky_farbox(&bsp, &shaders, &vfs, &mut textures, &mut images)
    } else {
        // Group work items by normalized primary diffuse texture so two workers never decode
        // the same diffuse image or generate duplicate PBR maps.
        let mut diffuse_bucket: HashMap<String, usize> = HashMap::new();
        let mut next_bucket = 0usize;
        let mut buckets: Vec<Vec<TextureWorkItem>> = (0..workers).map(|_| Vec::new()).collect();
        let mut assign_bucket = |key: String| -> usize {
            *diffuse_bucket.entry(key).or_insert_with(|| {
                let b = next_bucket % workers;
                next_bucket += 1;
                b
            })
        };
        for &(shader_idx, has_lightmap) in &material_keys {
            let primary = shader_defs
                .get(shader_idx)
                .map(|def| {
                    normalize_shader_name(
                        def.primary_diffuse_texture().unwrap_or(def.name.as_str()),
                    )
                })
                .unwrap_or_else(|| "missing".to_owned());
            let b = assign_bucket(primary);
            buckets[b].push(TextureWorkItem::MapShader {
                shader_idx,
                has_lightmap,
            });
        }
        for model_shader in model_shader_names {
            let def = shaders.get_or_default_cow(&model_shader);
            let primary =
                normalize_shader_name(def.primary_diffuse_texture().unwrap_or(def.name.as_str()));
            let b = assign_bucket(primary);
            buckets[b].push(TextureWorkItem::ModelShader(model_shader));
        }

        let base_sidecar_hits = textures.sidecar_hits;
        let pool = ComputeTaskPool::get();
        let shader_defs_ref = &shader_defs;
        let vfs_ref = &*vfs;
        let shaders_ref = &*shaders;
        let settings_ref = &settings;
        let bsp_ref = &*bsp;
        let base_textures_ref = &textures;
        let base_images_ref = &images;
        let mut sky_farbox_out: Option<PrefetchedSkyFarbox> = None;

        let shards = pool.scope(|scope| {
            scope.spawn(async {
                let mut local_tex = base_textures_ref.staging_copy();
                let mut local_img = base_images_ref.fork();
                let fb = crate::render::sky::prefetch_sky_farbox(
                    bsp_ref,
                    shaders_ref,
                    vfs_ref,
                    &mut local_tex,
                    &mut local_img,
                );
                sky_farbox_out = fb;
                (local_tex, local_img)
            });
            for bucket in buckets {
                if bucket.is_empty() {
                    continue;
                }
                scope.spawn(async move {
                    let mut local_tex = base_textures_ref.staging_copy();
                    let mut local_img = base_images_ref.fork();
                    for item in bucket {
                        match item {
                            TextureWorkItem::MapShader {
                                shader_idx,
                                has_lightmap,
                            } => {
                                let fallback;
                                let def = match shader_defs_ref.get(shader_idx) {
                                    Some(def) => &**def,
                                    None => {
                                        fallback = ShaderLibrary::default_for_texture("missing");
                                        &fallback
                                    }
                                };
                                load_shader_textures(
                                    def,
                                    has_lightmap,
                                    false,
                                    vfs_ref,
                                    settings_ref,
                                    &mut local_tex,
                                    &mut local_img,
                                );
                            }
                            TextureWorkItem::ModelShader(model_shader) => {
                                crate::render::models::prewarm_model_shader_textures(
                                    &model_shader,
                                    vfs_ref,
                                    shaders_ref,
                                    settings_ref,
                                    &mut local_tex,
                                    &mut local_img,
                                );
                            }
                        }
                    }
                    (local_tex, local_img)
                });
            }
        });

        let mut added_sidecar_hits = 0usize;
        for (local_tex, mut local_img) in shards {
            added_sidecar_hits += local_tex.sidecar_hits.saturating_sub(base_sidecar_hits);
            textures.absorb_staged(local_tex);
            // Drop duplicate images from secondary/sky shards whose handles were not adopted by
            // `textures` (or `sky_farbox_out`) so they are not uploaded as orphans.
            local_img.pending.retain(|(h, _)| !only_cache_holds(h));
            images.extend(local_img);
        }
        textures.sidecar_hits = base_sidecar_hits + added_sidecar_hits;
        sky_farbox_out
    };
    // 5. Extract sunlit stained/tinted-glass interior sunlight projections.
    let tinted_glass =
        if let Some(sun) = crate::render::lighting::find_map_sun_light(&bsp, &shaders) {
            let mut shader_tints: HashMap<usize, (Vec3, f32)> = HashMap::new();
            for (shader_idx, def) in shader_defs.iter().enumerate() {
                if !is_translucent_glass_shader(def) {
                    continue;
                }
                let diffuse_path = def.primary_diffuse_texture().unwrap_or(def.name.as_str());
                let rgba = decode_rgba_from_vfs(&vfs, diffuse_path);
                if let Some(tint) = evaluate_tinted_glass_color(rgba.as_ref(), def) {
                    shader_tints.insert(shader_idx, tint);
                }
            }
            if shader_tints.is_empty() {
                TintedGlassProjections::default()
            } else {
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
                    &bsp,
                    &clip,
                    &shader_tints,
                    sun.sun_direction_zup(),
                    Vec3::new(lin.red, lin.green, lin.blue),
                )
            }
        } else {
            TintedGlassProjections::default()
        };
    drop(shader_defs);

    tracing::debug!(
        map = %map_name,
        preprocess_ms = t_pre,
        meshes_ms = t_meshes.saturating_sub(t_pre),
        models_ms = t_models.saturating_sub(t_meshes),
        textures_ms = t_start.elapsed().as_millis().saturating_sub(t_models),
        total_ms = t_start.elapsed().as_millis(),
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
        textures,
        images,
        world_batches: prepared_batches,
        shadow_casters,
        inline_parts,
        placements,
        sky_clusters: sky_clusters.into_iter().collect(),
        sky_farbox,
        foliage_instances,
        water_batches,
        water_subdivided_vertices,
        alpha_shadow_batches,
        tinted_glass,
        spawn_transform,
        characters,
        weapons,
        prefetched_gamemodels,
    })
}

/// Main-thread half of a map load: uploads the staged assets, builds the materials (all cache
/// hits by now), spawns the map entities and publishes [`LoadedMapAssets`].
fn commit_prepared_map(prepared: PreparedMap, params: &mut MapLoaderParams) {
    let PreparedMap {
        map_name,
        vfs,
        bsp,
        shaders,
        settings,
        weather,
        ceiling,
        clip,
        lightmaps,
        textures,
        images,
        world_batches,
        shadow_casters,
        inline_parts,
        placements,
        sky_clusters,
        sky_farbox,
        foliage_instances,
        water_batches,
        water_subdivided_vertices,
        alpha_shadow_batches,
        tinted_glass,
        spawn_transform,
        characters,
        weapons,
        prefetched_gamemodels,
    } = prepared;
    let tinted_glass_surfaces = tinted_glass.surface_count;
    // Despawn all entities belonging to the previously loaded map.
    for entity in &params.existing_map_entities {
        params.commands.entity(entity).despawn();
    }
    params.commands.insert_resource(crate::vfx::WeatherConfig {
        kind: weather,
        ..Default::default()
    });
    params.commands.insert_resource(ceiling);
    params
        .commands
        .insert_resource(sky_farbox.unwrap_or_default());
    params.commands.insert_resource(tinted_glass);

    images.commit(&mut params.images);
    params.texture_cache.absorb_staged(textures);
    if let (Some(cache), Some(staged)) = (params.characters.as_deref_mut(), characters) {
        cache.absorb_staged(staged);
    }
    if let (Some(cache), Some(staged)) = (params.weapons.as_deref_mut(), weapons) {
        cache.absorb_staged(staged);
    }
    params.shader_remaps.reset_map_materials();

    let mut material_cache: HashMap<(usize, bool), Handle<Q3EnhancedMaterial>> = HashMap::new();
    let texture_cache = &mut *params.texture_cache;
    let image_assets = &mut *params.images;
    let materials = &mut *params.materials;
    let animations = &mut *params.material_animations;
    let remaps = &mut *params.shader_remaps;
    let mut get_or_build_material =
        |shader_idx: usize, has_lightmap: bool| -> Handle<Q3EnhancedMaterial> {
            if let Some(handle) = material_cache.get(&(shader_idx, has_lightmap)) {
                return handle.clone();
            }
            let bsp_name = bsp.shaders.get(shader_idx).map(|s| s.name.as_str());
            let def = bsp_name.map_or_else(
                || std::borrow::Cow::Owned(ShaderLibrary::default_for_texture("missing")),
                |name| shaders.get_or_default_cow(name),
            );
            let handle = build_shader_material(
                &def,
                has_lightmap,
                &vfs,
                &settings,
                texture_cache,
                image_assets,
                materials,
                animations,
            );
            // Remaps are keyed by the BSP shader name, which is what `remapShader` names.
            remaps.register_material(&handle, bsp_name.unwrap_or(def.name.as_str()), has_lightmap);
            material_cache.insert((shader_idx, has_lightmap), handle.clone());
            handle
        };

    // Depth-only sun casters share one plain material per cull mode: their shadow draws need no
    // material bind group, so each cascade multi-draws all of them at once. Spawn them
    // before world batches so merged batches can reference their caster entity.
    let shadow_caster_count = shadow_casters.len();
    let mut caster_materials: HashMap<
        (Option<bevy::render::render_resource::Face>, bool),
        Handle<StandardMaterial>,
    > = HashMap::new();
    let mut caster_entities = Vec::with_capacity(shadow_caster_count);
    for caster in shadow_casters {
        let material = caster_materials
            .entry(caster.cull)
            .or_insert_with(|| {
                params.std_materials.add(StandardMaterial {
                    cull_mode: caster.cull.0,
                    double_sided: caster.cull.1,
                    unlit: true,
                    ..default()
                })
            })
            .clone();
        let caster_mesh = params.meshes.add(caster.mesh);
        let caster_entity = params
            .commands
            .spawn((
                Name::new(caster.name),
                MapEntity,
                SunShadowCasterBatch,
                SunShadowCasterMeta {
                    shaders: caster.shaders,
                    cull: caster.cull,
                    mesh: caster_mesh.clone(),
                },
                caster.pvs,
                Mesh3d(caster_mesh),
                MeshMaterial3d(material),
                Transform::IDENTITY,
                Visibility::Inherited,
                sun_shadow_caster_layers(true),
            ))
            .id();
        caster_entities.push(caster_entity);
    }

    let world_batch_count = world_batches.len();
    for batch in world_batches {
        let material = get_or_build_material(batch.shader_idx, batch.has_lightmap);
        let mesh = params.meshes.add(batch.mesh);
        let mut ec = params.commands.spawn((
            Name::new(batch.name),
            MapEntity,
            batch.pvs,
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material),
            Transform::IDENTITY,
            Visibility::Inherited,
            all_scene_layers(),
        ));
        if batch.foliage {
            ec.insert(FoliageBatch { mesh });
        }
        if let Some(group_idx) = batch.shadow_caster_group
            && let Some(&caster) = caster_entities.get(group_idx)
        {
            ec.insert(MergedSunShadowSource { caster });
        }
        if let Some(sway) = batch.sway {
            // Bounds covering every swayed pose: culling stays correct and Bevy never
            // recomputes the Aabb from the rewritten vertices.
            ec.insert((sway.padded_aabb(), NoAutoAabb, sway));
        }
        if let Some(waves) = batch.water_waves {
            // Bounds covering every displaced wave pose: culling stays correct and Bevy
            // never recomputes the Aabb from the rewritten vertices.
            ec.insert((waves.padded_aabb(), NoAutoAabb, waves));
        }
        if let Some(alpha_cutout) = batch.alpha_cutout {
            ec.insert(alpha_cutout);
        }
        if !batch.casts_shadows {
            ec.insert(NotShadowCaster);
        }
        if let Some((lm_image, uv_rect)) = batch.lightmap {
            ec.insert(Lightmap {
                image: lm_image,
                uv_rect,
                ..default()
            });
        }
        if let Some(surface) = batch.deform {
            // Conservative padded bounds instead of `NoFrustumCulling`: off-screen
            // deformed batches are culled from the main and shadow passes and skipped by
            // `update_q3_deforms_system`.
            ec.insert(surface);
            if let Some(aabb) = batch.deform_aabb {
                ec.insert((aabb, NoAutoAabb));
            }
        }
    }

    let mut inline_models: HashMap<usize, Vec<SubmodelMeshPart>> = HashMap::new();
    for (model_idx, parts) in inline_parts {
        let parts = parts
            .into_iter()
            .map(|part| {
                let (material, shadow_only_material) = if let Some(cull) = part.shadow_only_cull {
                    let shadow_mat = caster_materials
                        .entry(cull)
                        .or_insert_with(|| {
                            params.std_materials.add(StandardMaterial {
                                cull_mode: cull.0,
                                double_sided: cull.1,
                                unlit: true,
                                ..default()
                            })
                        })
                        .clone();
                    (Handle::default(), Some(shadow_mat))
                } else {
                    (
                        get_or_build_material(part.shader_idx, part.has_lightmap),
                        None,
                    )
                };
                SubmodelMeshPart {
                    material,
                    mesh: params.meshes.add(part.mesh),
                    lightmap: part.lightmap,
                    lightmap_uv_rect: part.lightmap_uv_rect,
                    deform: part.deform,
                    deform_aabb: part.deform_aabb,
                    casts_shadows: part.casts_shadows,
                    shadow_only_material,
                }
            })
            .collect();
        inline_models.insert(model_idx, parts);
    }

    for placement in placements {
        let Some(parts) = inline_models.get(&placement.model_idx) else {
            continue;
        };
        let model_idx = placement.model_idx;
        for (part_idx, part) in parts.iter().enumerate() {
            let mut ec = spawn_inline_model_part(
                &mut params.commands,
                &mut params.meshes,
                model_idx,
                part_idx,
                part,
                placement.transform,
            );
            ec.insert(InlineBrushModel {
                model_index: model_idx,
            });
            if let Some(pvs) = &placement.static_pvs {
                // `Visibility` stays owned by the live entity sync (destroyed / hidden brushes).
                ec.insert((pvs.clone(), PvsCullByLayers));
            }
        }
    }

    // 3. Spawn hybrid lighting (sun CSM + budgeted atmospheric point lights).
    let light_entities = spawn_map_lighting(
        &mut params.commands,
        &bsp,
        &shaders,
        &params.settings,
        &mut params.ambient,
        &mut params.shadow_map,
    );

    // 4. Relocate any active FreeCam viewer to the spawn transform.
    for (mut cam_transform, mut freecam) in &mut params.freecam_query {
        *cam_transform = spawn_transform;
        freecam.sync_angles_from_transform(&spawn_transform);
    }

    tracing::info!(
        map = %map_name,
        world_batches = world_batch_count,
        sun_shadow_casters = shadow_caster_count,
        foliage_instances,
        inline_models = inline_models.len(),
        lightmaps = lightmaps.len(),
        lightmap_pages = lightmaps.pages.len(),
        lights = light_entities.len(),
        cached_textures = params.texture_cache.len(),
        "loaded IBSP v47 scene"
    );

    if let Some(rt) = params.vl_runtime.as_deref_mut() {
        rt.sidecar_hits = params.texture_cache.sidecar_hits();
        rt.water_batches = water_batches;
        rt.water_subdivided_vertices = water_subdivided_vertices;
        rt.alpha_shadow_batches = alpha_shadow_batches;
        rt.alpha_shadow_active = 0;
        rt.tinted_glass_surfaces = tinted_glass_surfaces;
        rt.tinted_glass_cookies = 0;
    }
    // Previous-map textures are swept once its materials have been dropped.
    params.texture_cache.schedule_eviction();

    let loaded = &mut *params.loaded_map;
    loaded.map_name = Some(map_name);
    loaded.bsp = Some(bsp);
    loaded.clip = Some(clip);
    loaded.lightmaps = lightmaps;
    loaded.inline_models = inline_models;
    loaded.spawn_transform = spawn_transform;
    loaded.foliage_instances = foliage_instances;
    loaded.sky_clusters = sky_clusters;
    loaded.prefetched_gamemodels = prefetched_gamemodels;
}
