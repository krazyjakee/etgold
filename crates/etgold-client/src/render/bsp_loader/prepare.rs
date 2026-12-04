//! Worker half of a map load (#211): BSP preprocessing, mesh batching, inline models, model
//! prefetch and texture decoding into a [`PreparedMap`], off the main thread.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use bevy::camera::primitives::Aabb;
use bevy::prelude::*;
use bevy::tasks::ComputeTaskPool;
use etgold_bsp::{BspFace, BspMap};
use etgold_physics::ClipMap;
use etgold_shader::{DeformVertexes, ShaderDef, ShaderLibrary, normalize_shader_name};
use etgold_vfs::Vfs;

use super::inline_models::{inline_placements, prepare_inline_models};
use super::{
    MeshBatchBuilder, OfflineSpin, PvsCluster, Q3DeformedSurface, StagedImages, TextureCache,
    build_face_cluster_map, decode_rgba_from_vfs, load_shader_textures, only_cache_holds,
    placed_bounds_et,
};
use crate::render::characters::CharacterCache;
use crate::render::coords::{et_angles_to_bevy_quat, et_to_bevy_pos};
use crate::render::deluxemap::{MapDeluxemaps, build_map_deluxemaps};
use crate::render::image_quality::{RenderCvarState, StreamSurfaceBound};
use crate::render::lighting::{MapLightmaps, build_map_lightmaps};
use crate::render::material::{
    Q3LightingModel, is_fog_only_shader, lighting_model, map_alpha_mode, material_is_unlit,
};
use crate::render::presets::RenderSettings;
use crate::render::shader_remap::{
    PrewarmRemapTarget, resolve_script_remap_targets, scan_map_script_remaps,
    stash_prepared_map_remaps,
};
use crate::render::sky::PrefetchedSkyFarbox;
use crate::render::visual_lab::alpha_shadows::AlphaCutoutShadowBatch;
use crate::render::visual_lab::tinted_glass::{
    TintedGlassProjections, evaluate_tinted_glass_color, extract_tinted_glass_projections,
    is_translucent_glass_shader,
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

use world::{StreamCells, prepare_world};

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
    pub(super) prefetched_gamemodels: HashMap<String, Arc<etgold_models::Md3LodSet>>,
    pub(super) script_initial_state: Arc<crate::render::map_script::MapScriptInitialState>,
    /// Per-normalized-texture localized world surface bounding spheres + PVS clusters for HD
    /// texture mip streaming (`#18`).
    pub(super) stream_bounds: HashMap<String, Vec<StreamSurfaceBound>>,
    /// ETGold World render inputs (`.egw` maps only).
    pub(super) egw: Option<Arc<crate::render::egw_world::EgwWorldAssets>>,
}

/// Splits `items` round-robin across `ComputeTaskPool` worker threads when available, running
/// `f` on each chunk in parallel and collecting all results. Falls back to sequential execution
/// in minimal/headless worlds without a task pool.
pub(super) fn parallel_map_chunks<T: Send, R: Send + 'static>(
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
    } = job;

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
    let ctx = BatchContext {
        bsp: &bsp,
        shader_defs: &shader_defs,
        lightmaps: &lightmaps,
        overbright: settings.lightmap_overbright,
        patch_subdivisions: adaptive_patch_subdivisions(&bsp, patch_subdivisions_tier),
        want_tangents: settings.profile().procedural_normals,
    };

    let t_pre = t_start.elapsed().as_millis();
    // ET bakes the `r_drawfoliage` height scale at load; `0` only hides foliage (per frame).
    let foliage_scale = if cvars.draw_foliage > 0.0 {
        cvars.draw_foliage
    } else {
        1.0
    };
    // Overlap BSP mesh/inline-model batching, map-script initial state evaluation (plus
    // `remapshader` target discovery, #98), and character/weapon/gamemodel prefetching across
    // `ComputeTaskPool` so model parsing runs in parallel with world geometry generation.
    let (
        world,
        material_keys,
        inline_parts,
        (script_initial_state, script_remaps),
        (model_shader_names, prefetched_gamemodels),
    ) = if let Some(pool) = ComputeTaskPool::try_get().filter(|p| p.thread_num() > 1) {
        let mut world_out = None;
        let mut script_out = None;
        let mut models_out = None;
        pool.scope(|scope| {
            scope.spawn(async {
                let mut world =
                    prepare_world(&ctx, &face_clusters, foliage_scale, water_tessellation_tier);
                let mut material_keys = std::mem::take(&mut world.material_keys);
                let inline_parts = prepare_inline_models(&ctx, &mut material_keys);
                world_out = Some((world, material_keys, inline_parts));
            });
            scope.spawn(async {
                let initial = Arc::new(crate::render::map_script::evaluate_map_initial_state(
                    &bsp,
                    &map_name,
                    Some(&vfs),
                ));
                let remaps = scan_map_script_remaps(&vfs, &map_name);
                script_out = Some((initial, remaps));
            });
            scope.spawn(async {
                models_out = Some(prefetch_models(
                    &bsp,
                    &vfs,
                    characters.as_mut(),
                    weapons.as_mut(),
                ));
            });
        });
        let (world, material_keys, inline_parts) = world_out.expect("world task");
        let script = script_out.expect("script task");
        let models = models_out.expect("models task");
        (world, material_keys, inline_parts, script, models)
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
        let models = prefetch_models(&bsp, &vfs, characters.as_mut(), weapons.as_mut());
        (
            world,
            material_keys,
            inline_parts,
            (script_initial_state, script_remaps),
            models,
        )
    };
    let placements = inline_placements(&bsp, &script_initial_state, &inline_parts);
    let prewarm_remaps = resolve_script_remap_targets(
        &script_remaps,
        &shaders,
        &bsp,
        &material_keys,
        &model_shader_names,
    );
    let t_models = t_start.elapsed().as_millis();
    let sky_farbox = decode_map_textures(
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
    let tinted_glass = tinted_glass_projections(&bsp, &clip, &shaders, &shader_defs, &vfs);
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
        script_initial_state,
        stream_bounds,
        egw,
    })
}

/// Independent BSP preprocessing passes, run concurrently across `ComputeTaskPool` when it has
/// several threads: weather ceiling map, collision [`ClipMap`], face-to-PVS-cluster table and
/// lightmap atlas.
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
    let Some(pool) = ComputeTaskPool::try_get().filter(|pool| pool.thread_num() > 1) else {
        let (ceiling, clip, clusters) = (ceiling(), clip(), build_face_cluster_map(bsp));
        let lightmaps = build_map_lightmaps(bsp, vfs, map_name, images, overbright);
        return (ceiling, clip, clusters, lightmaps);
    };
    let mut lm_images = images.fork();
    let (mut ceiling_out, mut clip_out, mut clusters_out, mut lightmaps_out) =
        (None, None, None, None);
    pool.scope(|scope| {
        scope.spawn(async { ceiling_out = Some(ceiling()) });
        scope.spawn(async { clip_out = Some(clip()) });
        scope.spawn(async { clusters_out = Some(build_face_cluster_map(bsp)) });
        scope.spawn(async {
            lightmaps_out = Some(build_map_lightmaps(
                bsp,
                vfs,
                map_name,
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
}

/// Loads a `misc_gamemodel` LOD set keyed by its lowercase VFS path.
fn load_gamemodel(vfs: &Vfs, path: String) -> Option<(String, Arc<etgold_models::Md3LodSet>)> {
    let set = etgold_models::Md3LodSet::load_from_vfs(vfs, &path).ok()?;
    Some((path.to_ascii_lowercase(), Arc::new(set)))
}

/// Pre-warms stock characters, held weapons, and `misc_gamemodel` LOD sets concurrently so the
/// full set of map + model shader textures can be decoded in parallel, and keeps the parsed
/// `Md3LodSet`s so `spawn_misc_gamemodels_system` does zero VFS/MD3 parsing on the main thread.
///
/// Returns every model shader name and the prefetched LOD sets.
fn prefetch_models(
    bsp: &BspMap,
    vfs: &Vfs,
    characters: Option<&mut CharacterCache>,
    weapons: Option<&mut WeaponAssetCache>,
) -> (
    BTreeSet<String>,
    HashMap<String, Arc<etgold_models::Md3LodSet>>,
) {
    let mut gamemodel_paths: Vec<String> = crate::render::gamemodels::extract_misc_gamemodels(bsp)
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
        let mut char_shaders = Vec::new();
        let mut weap_shaders = Vec::new();
        let mut gm_loaded = Vec::new();
        pool.scope(|scope| {
            if let Some(chars) = characters {
                scope.spawn(async {
                    chars.prewarm_stock(vfs);
                    char_shaders = chars.stock_surface_shaders();
                });
            }
            if let Some(weaps) = weapons {
                scope.spawn(async {
                    weap_shaders = weaps.prewarm_stock(vfs);
                });
            }
            scope.spawn(async {
                gm_loaded = parallel_map_chunks(gamemodel_paths, |chunk| {
                    chunk
                        .into_iter()
                        .filter_map(|path| load_gamemodel(vfs, path))
                        .collect()
                });
            });
        });
        model_shader_names.extend(char_shaders);
        model_shader_names.extend(weap_shaders);
        gm_loaded
    } else {
        if let Some(characters) = characters {
            characters.prewarm_stock(vfs);
            model_shader_names.extend(characters.stock_surface_shaders());
        }
        if let Some(weapons) = weapons {
            model_shader_names.extend(weapons.prewarm_stock(vfs));
        }
        gamemodel_paths
            .into_iter()
            .filter_map(|path| load_gamemodel(vfs, path))
            .collect()
    };
    let mut prefetched_gamemodels = HashMap::with_capacity(loaded_gamemodels.len());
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
    (model_shader_names, prefetched_gamemodels)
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
    /// Loads every texture of map material `(shader_idx, has_lightmap)`.
    fn load_map_shader(
        &self,
        shader_idx: usize,
        has_lightmap: bool,
        textures: &mut TextureCache,
        images: &mut StagedImages,
    ) {
        let fallback;
        let def = match self.shader_defs.get(shader_idx) {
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
            self.vfs,
            self.settings,
            textures,
            images,
        );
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

/// Decodes / generates every map, model, and `.script` remap-target texture (diffuse, `animMap`
/// frames, stage layers, procedural PBR maps) plus the sky farbox, in parallel across
/// `ComputeTaskPool`.
fn decode_map_textures(
    src: &MapTextureSources,
    model_shader_names: BTreeSet<String>,
    remap_targets: &[PrewarmRemapTarget],
    textures: &mut TextureCache,
    images: &mut StagedImages,
) -> Option<PrefetchedSkyFarbox> {
    // Ensure the checkerboard fallback handle exists once before forking per-worker caches.
    let _ = textures.missing_fallback(images);
    let workers = ComputeTaskPool::try_get()
        .map_or(1, |p| p.thread_num())
        .max(1);
    if workers <= 1 {
        for &(shader_idx, has_lightmap) in src.material_keys {
            src.load_map_shader(shader_idx, has_lightmap, textures, images);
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
        return crate::render::sky::prefetch_sky_farbox(
            src.bsp,
            src.shaders,
            src.vfs,
            textures,
            images,
        );
    }

    // Group work items by normalized primary diffuse texture so two workers never decode the
    // same diffuse image or generate duplicate PBR maps.
    let mut diffuse_bucket: HashMap<String, usize> = HashMap::new();
    let mut buckets: Vec<Vec<TextureWorkItem>> = (0..workers).map(|_| Vec::new()).collect();
    let mut assign = |def: Option<&ShaderDef>, item: TextureWorkItem| {
        let key = def.map_or_else(
            || "missing".to_owned(),
            |def| normalize_shader_name(def.primary_diffuse_texture().unwrap_or(def.name.as_str())),
        );
        let next = diffuse_bucket.len();
        let bucket = *diffuse_bucket.entry(key).or_insert(next % workers);
        buckets[bucket].push(item);
    };
    for &(shader_idx, has_lightmap) in src.material_keys {
        assign(
            src.shader_defs.get(shader_idx).map(|d| &**d),
            TextureWorkItem::MapShader {
                shader_idx,
                has_lightmap,
            },
        );
    }
    for model_shader in model_shader_names {
        let def = src.shaders.get_or_default_cow(&model_shader);
        assign(Some(&def), TextureWorkItem::ModelShader(model_shader));
    }
    for target in remap_targets {
        let def = src.shaders.get_or_default_cow(&target.shader);
        assign(
            Some(&def),
            TextureWorkItem::RemapShader {
                shader: target.shader.clone(),
                has_lightmap: target.has_lightmap,
                is_model: target.is_model,
            },
        );
    }

    let base_sidecar_hits = textures.sidecar_hits;
    let base_textures = &*textures;
    let base_images = &*images;
    let mut sky_farbox = None;
    let shards = ComputeTaskPool::get().scope(|scope| {
        scope.spawn(async {
            let mut local_tex = base_textures.staging_copy();
            let mut local_img = base_images.fork();
            sky_farbox = crate::render::sky::prefetch_sky_farbox(
                src.bsp,
                src.shaders,
                src.vfs,
                &mut local_tex,
                &mut local_img,
            );
            (local_tex, local_img)
        });
        for bucket in buckets.into_iter().filter(|bucket| !bucket.is_empty()) {
            scope.spawn(async move {
                let mut local_tex = base_textures.staging_copy();
                let mut local_img = base_images.fork();
                for item in bucket {
                    match item {
                        TextureWorkItem::MapShader {
                            shader_idx,
                            has_lightmap,
                        } => {
                            src.load_map_shader(
                                shader_idx,
                                has_lightmap,
                                &mut local_tex,
                                &mut local_img,
                            );
                        }
                        TextureWorkItem::ModelShader(name) => {
                            src.load_model_shader(&name, &mut local_tex, &mut local_img);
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
        // `textures` (or the sky farbox) so they are not uploaded as orphans (#363).
        local_img.pending.retain(|(h, _)| !only_cache_holds(h));
        images.extend(local_img);
    }
    textures.sidecar_hits = base_sidecar_hits + added_sidecar_hits;
    sky_farbox
}

/// Extracts sunlit stained/tinted-glass interior sunlight projections (#314).
fn tinted_glass_projections(
    bsp: &BspMap,
    clip: &ClipMap,
    shaders: &ShaderLibrary,
    shader_defs: &[Cow<'_, ShaderDef>],
    vfs: &Vfs,
) -> TintedGlassProjections {
    let Some(sun) = crate::render::lighting::find_map_sun_light(bsp, shaders) else {
        return TintedGlassProjections::default();
    };
    let mut shader_tints: HashMap<usize, (Vec3, f32)> = HashMap::new();
    for (shader_idx, def) in shader_defs.iter().enumerate() {
        if !is_translucent_glass_shader(def) {
            continue;
        }
        let diffuse_path = def.primary_diffuse_texture().unwrap_or(def.name.as_str());
        let rgba = decode_rgba_from_vfs(vfs, diffuse_path);
        if let Some(tint) = evaluate_tinted_glass_color(rgba.as_ref(), def) {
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
