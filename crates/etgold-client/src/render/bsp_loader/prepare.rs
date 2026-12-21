//! Worker half of a map load: BSP preprocessing, mesh batching, inline models, model prefetch,
//! and texture decoding into a [`PreparedMap`], off the main thread.

mod batch;
mod prefetch;
mod scenery;
mod textures;
mod world;

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::sync::Arc;

use etgold_bsp::BspMap;
use etgold_physics::ClipMap;
use etgold_shader::ShaderDef;
use etgold_vfs::Vfs;

pub use batch::find_map_spawn_transform;
pub(crate) use batch::should_skip_shadow_caster;
pub(super) use batch::{
    BatchContext, MapLoadJob, PreparedBatch, PreparedMap, PreparedPart, PreparedPlacement,
    PreparedShadowCaster, take_deform,
};
use batch::{join_scoped, run_bsp_passes};
pub(in crate::render) use batch::{load_worker_threads, parallel_map_chunks};
use prefetch::{ModelPrefetchInput, PrefetchedModels, prefetch_models};
pub(super) use textures::tinted_glass_projections;
use textures::{MapTextureSources, decode_map_textures, texture_stream_bounds};
#[cfg(test)]
pub(super) use textures::{collect_shared_stage_textures, shader_texture_group_key};
pub(super) use world::prepare_world;

use super::inline_models::{inline_placements, prepare_inline_models};
use super::vfs_content_signature;
use super::{MapLoadProgress, MapLoadStep};
use crate::audio::cache::{
    PrefetchedSounds, collect_map_precache_sound_paths, prefetch_sounds_from_vfs,
};
use crate::render::deluxemap::{MapDeluxemaps, build_map_deluxemaps};
use crate::render::shader_remap::{
    ScriptShaderRemap, resolve_script_remap_targets, scan_map_script_remaps,
};
use crate::render::visual_lab::adaptive_patch_subdivisions;

/// Evaluates map-script initial mover/visibility state, scans `remapshader` targets, and prefetches
/// map-referenced audio off the main thread.
fn evaluate_script_and_prefetch_sounds(
    bsp: &BspMap,
    vfs: &Arc<Vfs>,
    map_name: &str,
    cs_sounds: &[String],
) -> (
    Arc<crate::render::map_script::MapScriptInitialState>,
    Vec<ScriptShaderRemap>,
    PrefetchedSounds,
) {
    let initial = Arc::new(crate::render::map_script::evaluate_map_initial_state(
        bsp,
        map_name,
        Some(vfs),
    ));
    let remaps = scan_map_script_remaps(vfs, map_name);
    let sound_paths = collect_map_precache_sound_paths(vfs, map_name, cs_sounds, None);
    let sounds = prefetch_sounds_from_vfs(vfs, &sound_paths);
    (initial, remaps, sounds)
}

/// Worker half of a map load: everything that does not need the ECS world.
pub(super) fn prepare_map(job: MapLoadJob, progress: &MapLoadProgress) -> Option<PreparedMap> {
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
    // from the EGW world.
    let egw = crate::render::egw_world::load_egw_world_for_render(
        &vfs,
        &map_name,
        Some(&shaders),
        cvars.texture,
        settings.profile().procedural_normals,
        progress,
    );
    progress.set(MapLoadStep::Geometry);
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
    // The decoded pages own the lightmap texels now; drop the raw RGB8 lump.
    if let Some(map) = Arc::get_mut(&mut bsp) {
        map.lightmaps = Vec::new();
    }
    // Deprecated opt-in: only synthesize/load BSP deluxemaps when explicitly enabled via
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
    // `remapshader` target discovery), gamestate sound precaching, and
    // character/weapon/gamemodel/`CS_MODELS` prefetching across bounded off-ECS load worker
    // threads so `ComputeTaskPool` stays free for ECS frames.
    let (
        world,
        material_keys,
        inline_parts,
        (script_initial_state, script_remaps, prefetched_sounds),
        prefetched_models,
    ) = if total_load_workers > 1 {
        std::thread::scope(|scope| {
            let script_h = (total_load_workers >= 3).then(|| {
                scope.spawn(|| {
                    evaluate_script_and_prefetch_sounds(&bsp, &vfs, &map_name, &precache.cs_sounds)
                })
            });
            let models_h = scope.spawn(|| {
                let script_inline = (total_load_workers < 3).then(|| {
                    evaluate_script_and_prefetch_sounds(&bsp, &vfs, &map_name, &precache.cs_sounds)
                });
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
        let script =
            evaluate_script_and_prefetch_sounds(&bsp, &vfs, &map_name, &precache.cs_sounds);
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
        (world, material_keys, inline_parts, script, models)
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
    progress.set(MapLoadStep::Textures);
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

    if let Some(world) = &egw {
        scenery::prepare_scenery_textures(
            world,
            &vfs,
            &shaders,
            &settings,
            &mut textures,
            &mut images,
            progress,
        );
    }
    let prewarm_remap_count = prewarm_remaps.targets.len();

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
        prewarm_remaps: Some(prewarm_remaps),
    })
}
