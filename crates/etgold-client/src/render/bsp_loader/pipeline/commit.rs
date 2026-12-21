//! Main-thread commit of a background-prepared map: bounded-budget staged texture upload,
//! entity/material spawning, [`LoadedMapAssets`] publication, and previous-map texture eviction.

use std::collections::HashMap;

use bevy::camera::visibility::NoAutoAabb;
use bevy::light::NotShadowCaster;
use bevy::pbr::Lightmap;
use bevy::prelude::*;
use bevy_seedling::context::SampleRate;
use etgold_shader::ShaderLibrary;

use super::MapLoaderParams;
use crate::render::bsp_loader::prepare::{PreparedBatch, PreparedMap};
use crate::render::bsp_loader::{
    FoliageBatch, InlineBrushModel, MergedSunShadowSource, PvsCullByLayers, StagedImages,
    SubmodelMeshPart, SunShadowCasterBatch, SunShadowCasterMeta, TextureCache, all_scene_layers,
    build_shader_material, spawn_inline_model_part, sun_shadow_caster_layers,
};
use crate::render::lighting::{MapEntity, spawn_map_lighting};
use crate::render::material::{Q3EnhancedMaterial, Q3MaterialAnimations, attach_deluxemap};
use crate::render::presets::VisualPreset;

/// Target per-frame staged image upload budget while committing a background-loaded map (16 MiB).
/// Keeps animated loading screens responsive instead of uploading hundreds of MiB of textures in
/// a single frame; maps below this threshold (and headless / deterministic capture runs) still
/// commit in one frame.
pub(in crate::render::bsp_loader) const MAP_COMMIT_IMAGE_BYTES_PER_FRAME: usize = 16 * 1024 * 1024;

/// Estimated raw pixel payload size in bytes of a staged [`Image`].
fn staged_image_byte_len(image: &Image) -> usize {
    image.data.as_ref().map_or(0, Vec::len)
}

/// Total raw pixel bytes across all remaining images in `staged`.
pub(in crate::render::bsp_loader) fn staged_images_total_bytes(staged: &StagedImages) -> usize {
    staged
        .pending
        .iter()
        .map(|(_, img)| staged_image_byte_len(img))
        .sum()
}

/// Commits up to `max_bytes` of staged images into `images` (always committing at least one image
/// when `staged` is non-empty so oversized textures still make forward progress).
///
/// Returns `(images_committed, bytes_committed)`.
pub(in crate::render::bsp_loader) fn commit_staged_images_budget(
    staged: &mut StagedImages,
    images: &mut Assets<Image>,
    max_bytes: usize,
) -> (usize, usize) {
    let mut committed = 0usize;
    let mut bytes = 0usize;
    while let Some((handle, image)) = staged.pending.pop() {
        let img_bytes = staged_image_byte_len(&image);
        if images.insert(handle.id(), image).is_err() {
            tracing::warn!("staged map image handle expired before upload");
        }
        committed += 1;
        bytes = bytes.saturating_add(img_bytes);
        if bytes >= max_bytes {
            break;
        }
    }
    (committed, bytes)
}

/// Prepared map whose staged images are being committed incrementally across loading-screen frames
/// within [`MAP_COMMIT_IMAGE_BYTES_PER_FRAME`].
pub(super) struct PendingMapCommit {
    pub(super) prepared: PreparedMap,
    pub(super) total_image_bytes: usize,
    pub(super) uploaded_image_bytes: usize,
}

/// Main-thread half of a map load: uploads the staged assets, builds the materials (all cache
/// hits by now), spawns the map entities and publishes [`LoadedMapAssets`].
pub(super) fn commit_prepared_map(prepared: PreparedMap, params: &mut MapLoaderParams) {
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
        deluxemaps,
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
        water_surface_batches,
        water_subdivided_vertices,
        alpha_shadow_batches,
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
        prewarm_remaps,
    } = prepared;
    let tinted_glass_surfaces = tinted_glass.surface_count;
    // Despawn all entities belonging to the previously loaded map.
    for entity in &params.existing_map_entities {
        params.commands.entity(entity).try_despawn();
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
    if let Some(streaming) = params.texture_streaming.as_deref_mut() {
        streaming.clear();
        let pending = params.texture_cache.take_pending_stream_entries();
        streaming.register_pending(pending, &stream_bounds);
    } else {
        let _ = params.texture_cache.take_pending_stream_entries();
    }
    if let (Some(cache), Some(staged)) = (params.characters.as_deref_mut(), characters) {
        cache.absorb_staged(staged);
    }
    if let (Some(cache), Some(staged)) = (params.weapons.as_deref_mut(), weapons) {
        cache.absorb_staged(staged);
    }
    if let Some(sound_cache) = params.audio_precache.sound_cache.as_deref_mut() {
        let installed = sound_cache.install_prefetched_for_vfs(
            &vfs,
            prefetched_sounds,
            params.audio_precache.audio_samples.as_deref_mut(),
            params
                .audio_precache
                .sample_rate
                .as_deref()
                .map(SampleRate::get),
            params.audio_precache.embedded_assets.as_deref(),
            params.audio_precache.asset_server.as_deref(),
        );
        if installed > 0 {
            tracing::debug!(
                map = %map_name,
                installed,
                "installed background-precached map sounds on commit"
            );
        }
    }
    params.shader_remaps.reset_map_materials();
    params.shader_remaps.set_prepared_remaps(prewarm_remaps);

    let mut material_cache: HashMap<(usize, bool, Option<usize>), Handle<Q3EnhancedMaterial>> =
        HashMap::new();
    let texture_cache = &mut *params.texture_cache;
    let image_assets = &mut *params.images;
    let materials = &mut *params.materials;
    let animations = &mut *params.material_animations;
    let remaps = &mut *params.shader_remaps;
    let mut get_or_build_material = |shader_idx: usize,
                                     has_lightmap: bool,
                                     deluxemap_page: Option<usize>|
     -> Handle<Q3EnhancedMaterial> {
        let deluxe_page = has_lightmap
            .then_some(deluxemap_page)
            .flatten()
            .filter(|&page| deluxemaps.page(page).is_some());
        if let Some(handle) = material_cache.get(&(shader_idx, has_lightmap, deluxe_page)) {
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
        if let Some(page) = deluxe_page
            && let Some(deluxe_img) = deluxemaps.page(page)
            && let Some(mut mat) = materials.get_mut(&handle)
        {
            attach_deluxemap(&mut mat, Some(deluxe_img.clone()));
        }
        // Remaps are keyed by the BSP shader name, which is what `remapShader` names.
        remaps.register_material(&handle, bsp_name.unwrap_or(def.name.as_str()), has_lightmap);
        material_cache.insert((shader_idx, has_lightmap, deluxe_page), handle.clone());
        handle
    };

    // Depth-only sun casters share one plain two-sided material (`cull_mode: None`): their shadow
    // draws need no material bind group so each cascade multi-draws all of them at once, and
    // two-sided rasterization ensures single-sided / `common/caulk`-backed interior ceilings and
    // walls occlude the sun. Spawn them before world batches so merged batches can reference
    // their caster entity. They omit `PvsCluster` so roofs/walls outside the main camera's PVS
    // still cast shadows into interior rooms.
    let shadow_caster_count = shadow_casters.len();
    let mut shared_caster_material: Option<Handle<StandardMaterial>> = None;
    let mut get_caster_material = |std_materials: &mut Assets<StandardMaterial>| {
        shared_caster_material
            .get_or_insert_with(|| {
                std_materials.add(StandardMaterial {
                    cull_mode: None,
                    double_sided: true,
                    unlit: true,
                    ..default()
                })
            })
            .clone()
    };
    let mut caster_entities = Vec::with_capacity(shadow_caster_count);
    for caster in shadow_casters {
        let material = get_caster_material(&mut params.std_materials);
        let caster_mesh = params.meshes.add(caster.mesh);
        let caster_entity = params
            .commands
            .spawn((
                Name::new(caster.name),
                MapEntity,
                SunShadowCasterBatch,
                SunShadowCasterMeta {
                    shaders: caster.shaders,
                    mesh: caster_mesh.clone(),
                },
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
        let material =
            get_or_build_material(batch.shader_idx, batch.has_lightmap, batch.deluxemap_page);
        let caster = batch
            .shadow_caster_group
            .and_then(|group_idx| caster_entities.get(group_idx).copied());
        spawn_world_batch(
            &mut params.commands,
            &mut params.meshes,
            batch,
            material,
            caster,
        );
    }

    let volumetric_beams = params.settings.preset == VisualPreset::EtGold;
    let mut inline_models: HashMap<usize, Vec<SubmodelMeshPart>> = HashMap::new();
    for (model_idx, parts) in inline_parts {
        let parts = parts
            .into_iter()
            .map(|part| {
                let light_beams = if volumetric_beams
                    && !part.shadow_only
                    && bsp
                        .shaders
                        .get(part.shader_idx)
                        .and_then(|s| shaders.get(&s.name))
                        .is_some_and(crate::render::light_beams::is_light_beam_shader)
                {
                    crate::render::light_beams::fit_mesh_beam_cones(&part.mesh)
                } else {
                    Vec::new()
                };
                let (material, shadow_only_material) = if part.shadow_only {
                    let shadow_mat = get_caster_material(&mut params.std_materials);
                    (Handle::default(), Some(shadow_mat))
                } else {
                    (
                        get_or_build_material(
                            part.shader_idx,
                            part.has_lightmap,
                            part.deluxemap_page,
                        ),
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
                    is_liquid_submodel: part.is_liquid_submodel,
                    light_beams,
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
            // A spinning mover's fake light shafts (Battery's lighthouse) become volumetric
            // beams; they keep the mover's markers so the same systems pose and hide them, and
            // each beam parents a subtle real SpotLight so the sweep reflects onto nearby walls.
            if let Some(spin) = placement.spin
                && !part.light_beams.is_empty()
            {
                let spot_shadows = params.settings.profile().directional_shadows;
                for (beam_idx, cone) in part.light_beams.iter().enumerate() {
                    let beam = crate::render::light_beams::light_beam_bundle(
                        *cone,
                        &placement.transform,
                        &mut params.meshes,
                        &mut params.beam_materials,
                    );
                    let beam_entity = params
                        .commands
                        .spawn((
                            Name::new(format!(
                                "InlineModel_{model_idx}_beam_{part_idx}_{beam_idx}"
                            )),
                            MapEntity,
                            beam,
                            placement.transform,
                            if placement.initially_visible {
                                Visibility::Inherited
                            } else {
                                Visibility::Hidden
                            },
                            all_scene_layers(),
                            InlineBrushModel {
                                model_index: model_idx,
                            },
                            spin,
                        ))
                        .id();
                    params.commands.spawn((
                        Name::new(format!(
                            "InlineModel_{model_idx}_beam_spot_{part_idx}_{beam_idx}"
                        )),
                        crate::render::light_beams::light_beam_spotlight_bundle(
                            *cone,
                            spot_shadows,
                        ),
                        ChildOf(beam_entity),
                    ));
                }
                continue;
            }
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
            if let Some(spin) = placement.spin {
                ec.insert(spin);
            }
            if !placement.initially_visible {
                ec.insert(Visibility::Hidden);
            }
            if let Some(pvs) = &placement.static_pvs
                && part.shadow_only_material.is_none()
            {
                // `Visibility` stays owned by the live entity sync (destroyed / hidden brushes).
                // Shadow-only casters skip camera PVS culling so roofs/walls outside the viewer's
                // PVS still occlude the sun.
                ec.insert((pvs.clone(), PvsCullByLayers));
            }
        }
    }

    // Hybrid lighting: sun CSM + budgeted atmospheric point lights.
    let light_entities = spawn_map_lighting(
        &mut params.commands,
        &bsp,
        &shaders,
        &params.settings,
        &mut params.ambient,
        &mut params.shadow_map,
    );

    // Relocate any active FreeCam viewer to the spawn transform.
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
        deluxemap_pages = deluxemaps.len(),
        deluxemap_source = ?deluxemaps.source,
        lights = light_entities.len(),
        cached_textures = params.texture_cache.len(),
        "loaded IBSP v47 scene"
    );

    if let Some(rt) = params.vl_runtime.as_deref_mut() {
        rt.sidecar_hits = params.texture_cache.sidecar_hits();
        rt.water_batches = water_batches;
        rt.water_surface_batches = water_surface_batches;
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
    loaded.deluxemaps = deluxemaps;
    loaded.inline_models = inline_models;
    loaded.spawn_transform = spawn_transform;
    loaded.foliage_instances = foliage_instances;
    loaded.sky_clusters = sky_clusters;
    loaded.prefetched_gamemodels = prefetched_gamemodels;
    loaded.prefetched_glb_overrides = prefetched_glb_overrides;
    loaded.prefetched_models_vfs_sig = prefetched_models_vfs_sig;
    loaded.script_initial_state = Some(script_initial_state);
    loaded.egw = egw;
}

/// Spawns one prepared worldspawn batch; `caster` is its merged [`SunShadowCasterBatch`].
fn spawn_world_batch(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    batch: PreparedBatch,
    material: Handle<Q3EnhancedMaterial>,
    caster: Option<Entity>,
) {
    let mesh = meshes.add(batch.mesh);
    let mut ec = commands.spawn((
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
    if let Some(caster) = caster {
        ec.insert(MergedSunShadowSource { caster });
    }
    if let Some(sway) = batch.sway {
        // Bounds covering every swayed pose: the vertex stage displaces the mesh, so its
        // rest-pose Aabb would cull swaying tips at the screen edge.
        ec.insert((sway.padded_aabb(), NoAutoAabb, sway));
    }
    if let Some(waves) = batch.water_waves {
        // Bounds covering every displaced wave pose: culling stays correct and Bevy never
        // recomputes the Aabb from the rewritten vertices.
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
        // Conservative padded bounds instead of `NoFrustumCulling`: off-screen deformed batches are
        // culled from the main and shadow passes and skipped by `update_q3_deforms_system`.
        ec.insert(surface);
        if let Some(aabb) = batch.deform_aabb {
            ec.insert((aabb, NoAutoAabb));
        }
    }
}

/// Read-only `.run_if(...)` predicate for [`evict_stale_map_textures_system`]: avoids taking
/// exclusive `ResMut<TextureCache>` / `ResMut<Q3MaterialAnimations>` locks when no post-load
/// eviction sweep is scheduled.
pub fn should_run_evict_stale_map_textures(texture_cache: Res<TextureCache>) -> bool {
    texture_cache.eviction_pending()
}

/// Prunes animation entries of dropped materials and runs the scheduled [`TextureCache`]
/// eviction sweep after a map switch or unload.
pub fn evict_stale_map_textures_system(
    mut texture_cache: ResMut<TextureCache>,
    mut animations: ResMut<Q3MaterialAnimations>,
    materials: Res<Assets<Q3EnhancedMaterial>>,
) {
    if !texture_cache.eviction_pending() {
        return;
    }
    // Registered animations hold their `animMap` frame handles: drop those of dead materials
    // first so their textures become evictable.
    if animations
        .entries
        .keys()
        .any(|id| materials.get(*id).is_none())
    {
        animations
            .entries
            .retain(|id, _| materials.get(*id).is_some());
    }
    if let Some(evicted) = texture_cache.tick_eviction()
        && evicted > 0
    {
        tracing::debug!(
            evicted,
            remaining = texture_cache.len(),
            "evicted textures unused by the current map"
        );
    }
}
