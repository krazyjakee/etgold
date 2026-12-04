//! Runtime remap material building, async texture decoding, and ECS surface application.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::AssetId;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use bevy::tasks::AsyncComputeTaskPool;
use etgold_shader::{ShaderDef, ShaderLibrary, normalize_shader_name};

use super::script_scan::{
    PreparedMapRemaps, PrewarmedRemapWarmupEntry, resolve_script_remap_targets_from_usage,
    scan_map_script_remaps, take_prepared_map_remaps,
};
use super::table::{
    RemapBaseKey, RemapTargetKey, ShaderRemapEvent, ShaderRemapState, StagedRemapTextures,
    time_offset_bits,
};
use crate::render::PresentationClock;
use crate::render::bsp_loader::{
    LoadedMapAssets, MapVfsResource, MergedSunShadowSource, StagedImages, SunShadowCasterBatch,
    SunShadowCasterMeta, TextureCache, build_model_shader_material, build_shader_material,
    load_shader_textures, should_skip_shadow_caster,
};
use crate::render::material::{
    LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
    map_alpha_mode,
};
use crate::render::presets::RenderSettings;

/// Where a surface's original material came from.
struct SurfaceSource {
    /// Normalized shader name.
    shader: String,
    /// BSP lightmap (map surfaces).
    has_lightmap: bool,
    /// Model template lightgrid key (`Some(None)` = template itself), `None` for map surfaces.
    model: Option<Option<LightgridVariantKey>>,
}

/// Original (unremapped) state of a surface whose material or visibility is currently remapped.
#[derive(Component, Debug, Clone)]
pub struct RemappedSurface {
    /// Material the surface was spawned with.
    pub original: Handle<Q3EnhancedMaterial>,
    /// Mesh stashed while the surface is remapped to a `surfaceparm nodraw` target.
    pub stashed_mesh: Option<Handle<Mesh>>,
    /// Whether the surface carried [`NotShadowCaster`] before it was remapped.
    pub original_not_shadow_caster: bool,
}

/// Bundled asset access for building remap target materials.
#[derive(bevy::ecs::system::SystemParam)]
pub struct RemapBuildParams<'w> {
    vfs_res: Option<Res<'w, MapVfsResource>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    settings: Res<'w, RenderSettings>,
    images: ResMut<'w, Assets<Image>>,
    materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    animations: ResMut<'w, Q3MaterialAnimations>,
    texture_cache: ResMut<'w, TextureCache>,
    model_cache: Option<ResMut<'w, ModelMaterialCache>>,
    time: Option<Res<'w, Time>>,
    clock: Option<Res<'w, PresentationClock>>,
}

/// Map or model source of material `id`.
fn surface_source(
    state: &ShaderRemapState,
    model_cache: Option<&ModelMaterialCache>,
    id: AssetId<Q3EnhancedMaterial>,
) -> Option<SurfaceSource> {
    if let Some((shader, has_lightmap)) = state.material_shaders.get(&id) {
        return Some(SurfaceSource {
            shader: shader.clone(),
            has_lightmap: *has_lightmap,
            model: None,
        });
    }
    let (name, key) = model_cache?.q3_source(id)?;
    Some(SurfaceSource {
        shader: normalize_shader_name(name),
        has_lightmap: false,
        model: Some(key),
    })
}

/// Whether remapping a baked opaque world shader to `target` invalidates a merged
/// [`SunShadowCasterBatch`]. Merged opaque casters render two-sided (`cull_mode: None`), so
/// only remaps to non-shadow-casting or non-opaque targets invalidate the cell caster.
fn remap_invalidates_merged_caster(shaders: &ShaderLibrary, target: &str) -> bool {
    let def = shaders.get_or_default_cow(target);
    should_skip_shadow_caster(&def, true) || map_alpha_mode(&def) != AlphaMode::Opaque
}

fn current_shader_clock(build: &RemapBuildParams) -> f32 {
    match (build.clock.as_deref(), build.time.as_deref()) {
        (Some(c), _) if c.is_deterministic() => c.elapsed_secs_wrapped(),
        (_, Some(t)) => t.elapsed_secs_wrapped(),
        _ => 0.0,
    }
}

/// Clones an already-built base remap template (`time_offset = 0.0`) with a restarted stage clock,
/// performing zero VFS I/O or texture decoding.
fn clone_remap_template_with_clock(
    build: &mut RemapBuildParams,
    base: &Handle<Q3EnhancedMaterial>,
    time_offset: f32,
) -> Option<Handle<Q3EnhancedMaterial>> {
    let mut mat = build.materials.get(base)?.clone();
    if time_offset != 0.0 {
        mat.extension.params.light_params.w = current_shader_clock(build);
    }
    let handle = build.materials.add(mat);
    build.animations.clone_entry(base, &handle);
    Some(handle)
}

/// Synchronously builds the template material of remap target `key` (model lightgrid variants are
/// derived on demand from this cached template through [`ModelMaterialCache::q3_variant`]).
///
/// Called for pre-staged map targets (warm `TextureCache` hit), after an async texture-decode job
/// commits, or inline in headless worlds without an [`AsyncComputeTaskPool`].
fn build_remap_template_sync(
    build: &mut RemapBuildParams,
    shaders: &ShaderLibrary,
    key: &RemapTargetKey,
    time_offset: f32,
) -> Option<Handle<Q3EnhancedMaterial>> {
    let def = shaders.get_or_default(&key.shader);
    let settings = build.settings.clone();
    let vfs = Arc::clone(&build.vfs_res.as_ref()?.vfs);
    let handle = if key.is_model {
        build_model_shader_material(
            &def,
            &vfs,
            &settings,
            &mut build.texture_cache,
            &mut build.images,
            &mut build.materials,
            &mut build.animations,
        )
    } else {
        build_shader_material(
            &def,
            key.has_lightmap,
            &vfs,
            &settings,
            &mut build.texture_cache,
            &mut build.images,
            &mut build.materials,
            &mut build.animations,
        )
    };
    if time_offset != 0.0 {
        let now = current_shader_clock(build);
        if let Some(mut material) = build.materials.get_mut(&handle) {
            material.extension.params.light_params.w = now;
        }
    }
    Some(handle)
}

/// Queues a background texture-decode job on [`AsyncComputeTaskPool`] for an unknown runtime
/// remap target, returning `true` when the surface should stay on its original material until
/// the job finishes. Returns `false` when no task pool exists (caller builds inline).
fn try_spawn_async_remap_decode(
    state: &mut ShaderRemapState,
    build: &mut RemapBuildParams,
    shaders: &ShaderLibrary,
    base_key: RemapBaseKey,
) -> bool {
    if state.pending_async.contains_key(&base_key) {
        return true;
    }
    #[cfg(test)]
    let pool: Option<&bevy::tasks::TaskPool> = state
        .test_task_pool
        .as_ref()
        .or_else(|| AsyncComputeTaskPool::try_get().map(std::ops::Deref::deref));
    #[cfg(not(test))]
    let pool: Option<&bevy::tasks::TaskPool> =
        AsyncComputeTaskPool::try_get().map(std::ops::Deref::deref);
    let Some(pool) = pool else {
        return false;
    };
    let Some(vfs_res) = build.vfs_res.as_ref() else {
        return true;
    };
    let vfs = Arc::clone(&vfs_res.vfs);
    build.texture_cache.sync_vfs(&vfs);
    let _ = build.texture_cache.missing_fallback(&mut *build.images);
    let cache_epoch = build.texture_cache.epoch();
    let mut staged_textures = build.texture_cache.staging_copy();
    let mut staged_images = StagedImages::new(&build.images);
    let def = shaders.get_or_default(&base_key.shader);
    let settings = build.settings.clone();
    let has_lightmap = base_key.has_lightmap;
    let is_model = base_key.is_model;
    let task = pool.spawn(async move {
        load_shader_textures(
            &def,
            has_lightmap,
            is_model,
            &vfs,
            &settings,
            &mut staged_textures,
            &mut staged_images,
        );
        StagedRemapTextures {
            textures: staged_textures,
            images: staged_images,
            cache_epoch,
        }
    });
    state.pending_async.insert(base_key, task);
    true
}

/// Polls completed async remap texture-decode jobs, commits their staged images into
/// `Assets<Image>` / [`TextureCache`], builds their base templates, and marks `state.dirty` so
/// waiting surfaces swap immediately on this frame.
fn poll_pending_async_remaps(state: &mut ShaderRemapState, build: &mut RemapBuildParams) {
    let mut ready: Vec<(RemapBaseKey, StagedRemapTextures)> = Vec::new();
    state.pending_async.retain(|key, task| {
        if let Some(staged) = bevy::tasks::futures::check_ready(task) {
            ready.push((key.clone(), staged));
            false
        } else {
            true
        }
    });
    if ready.is_empty() {
        return;
    }
    let shaders = build.vfs_res.as_ref().map(|r| Arc::clone(&r.shaders));
    let current_epoch = build.texture_cache.epoch();
    for (base_key, staged) in ready {
        let still_active = state
            .table
            .entries
            .values()
            .any(|e| e.new_shader == base_key.shader);
        if !still_active {
            continue;
        }
        if staged.cache_epoch != current_epoch {
            // Texture cache cleared mid-decode (e.g. `vid_restart`); re-queue cleanly.
            state.dirty = true;
            continue;
        }
        staged.images.commit(&mut build.images);
        build.texture_cache.absorb_staged(staged.textures);
        let target_key = RemapTargetKey {
            shader: base_key.shader,
            has_lightmap: base_key.has_lightmap,
            is_model: base_key.is_model,
            time_offset: 0,
        };
        if !state.remap_materials.contains_key(&target_key)
            && let Some(shaders) = shaders.as_deref()
            && let Some(handle) = build_remap_template_sync(build, shaders, &target_key, 0.0)
        {
            state.remap_materials.insert(target_key, handle);
        }
        state.dirty = true;
    }
}

/// Pre-builds template materials for every `.script` `remapshader` target of the newly committed
/// map (hitting warm `TextureCache` entries decoded off-thread in `prepare_map`) so mid-match
/// remaps perform zero VFS I/O or texture decoding and Phase-2 pipeline warmup compiles their
/// shaders upfront.
fn prewarm_map_remap_targets(
    state: &mut ShaderRemapState,
    build: &mut RemapBuildParams,
    current_bsp_ptr: Option<usize>,
) {
    state.prewarmed_bsp_ptr = current_bsp_ptr;
    state.prewarmed_targets.clear();
    state.prewarmed_warmup.clear();
    let Some(bsp_ptr) = current_bsp_ptr else {
        return;
    };
    let Some(vfs_res) = build.vfs_res.as_ref() else {
        let _ = take_prepared_map_remaps(bsp_ptr);
        return;
    };
    let vfs = Arc::clone(&vfs_res.vfs);
    let shaders = Arc::clone(&vfs_res.shaders);
    let prepared = take_prepared_map_remaps(bsp_ptr).unwrap_or_else(|| {
        let Some(map_name) = build
            .loaded_map
            .as_deref()
            .and_then(|m| m.map_name.as_deref())
        else {
            return PreparedMapRemaps::default();
        };
        let pairs = scan_map_script_remaps(&vfs, map_name);
        if pairs.is_empty() {
            return PreparedMapRemaps::default();
        }
        let mut bsp_usage: HashMap<String, (bool, bool)> = HashMap::new();
        for (shader, has_lightmap) in state.material_shaders.values() {
            let entry = bsp_usage.entry(shader.clone()).or_default();
            if *has_lightmap {
                entry.0 = true;
            } else {
                entry.1 = true;
            }
        }
        resolve_script_remap_targets_from_usage(&pairs, &shaders, &bsp_usage, &HashSet::new())
    });
    if prepared.targets.is_empty() {
        return;
    }

    let mut sources_by_target: HashMap<&str, Vec<String>> = HashMap::new();
    for pair in &prepared.pairs {
        let entry = sources_by_target.entry(pair.to.as_str()).or_default();
        if !entry.iter().any(|s| s == &pair.from) {
            entry.push(pair.from.clone());
        }
    }

    for target in &prepared.targets {
        let def = shaders.get_or_default_cow(&target.shader);
        if def.is_nodraw() || def.is_sky() {
            continue;
        }
        let key = RemapTargetKey {
            shader: target.shader.clone(),
            has_lightmap: target.has_lightmap,
            is_model: target.is_model,
            time_offset: 0,
        };
        let handle = if let Some(existing) = state.remap_materials.get(&key) {
            existing.clone()
        } else if let Some(built) = build_remap_template_sync(build, &shaders, &key, 0.0) {
            state.remap_materials.insert(key.clone(), built.clone());
            built
        } else {
            continue;
        };
        state.prewarmed_targets.insert(key);
        state.prewarmed_warmup.push(PrewarmedRemapWarmupEntry {
            source_shaders: sources_by_target
                .get(target.shader.as_str())
                .cloned()
                .unwrap_or_default(),
            material: handle,
            has_lightmap: target.has_lightmap,
            casts_shadows: !should_skip_shadow_caster(&def, target.has_lightmap),
        });
    }
    tracing::debug!(
        prewarmed = state.prewarmed_warmup.len(),
        "pre-built map script remapShader target materials"
    );
}

fn sync_not_shadow_caster(
    commands: &mut Commands,
    entity: Entity,
    want_not_shadow_caster: bool,
    has_not_shadow_caster: bool,
) {
    if want_not_shadow_caster && !has_not_shadow_caster {
        commands.entity(entity).insert(NotShadowCaster);
    } else if !want_not_shadow_caster && has_not_shadow_caster {
        commands.entity(entity).remove::<NotShadowCaster>();
    }
}

/// Re-evaluates one surface. `state` and `material` stay behind their change-detecting smart
/// pointers and are only dereferenced mutably when something actually changes: a full pass over
/// every world surface must not flag the untouched ones.
#[allow(clippy::too_many_arguments)]
fn apply_remap_to_surface(
    commands: &mut Commands,
    state: &mut ResMut<ShaderRemapState>,
    build: &mut RemapBuildParams,
    shaders: Option<&Arc<ShaderLibrary>>,
    entity: Entity,
    material: &mut Mut<MeshMaterial3d<Q3EnhancedMaterial>>,
    mesh3d: Option<&Mesh3d>,
    remapped: Option<&RemappedSurface>,
    merged_source: Option<&MergedSunShadowSource>,
    has_not_shadow_caster: bool,
) {
    // A surface whose material is an original (map / model) material was (re)assigned by its
    // owner (spawn, model lightgrid bucket change): that is its new original.
    let current = material.0.id();
    let (original, source) =
        if let Some(source) = surface_source(state, build.model_cache.as_deref(), current) {
            (material.0.clone(), source)
        } else if let Some(remapped) = remapped
            && let Some(source) =
                surface_source(state, build.model_cache.as_deref(), remapped.original.id())
        {
            (remapped.original.clone(), source)
        } else {
            return;
        };
    let target = state.table.resolve(&source.shader);
    if target == source.shader.as_str() {
        if let Some(remapped) = remapped {
            if material.0.id() != original.id() {
                material.0 = original;
            }
            if let Some(stashed) = &remapped.stashed_mesh
                && mesh3d.is_none()
            {
                commands.entity(entity).insert(Mesh3d(stashed.clone()));
            }
            let want_not_shadow_caster = match merged_source {
                Some(src) => !state.suspended_casters.contains(&src.caster),
                None => remapped.original_not_shadow_caster,
            };
            sync_not_shadow_caster(
                commands,
                entity,
                want_not_shadow_caster,
                has_not_shadow_caster,
            );
            commands.entity(entity).remove::<RemappedSurface>();
        } else if let Some(src) = merged_source {
            // Sibling unremapped opaque world batch in a cell whose merged sun caster was
            // suspended or restored: take over or return shadow casting seamlessly.
            let want_not_shadow_caster = !state.suspended_casters.contains(&src.caster);
            sync_not_shadow_caster(
                commands,
                entity,
                want_not_shadow_caster,
                has_not_shadow_caster,
            );
        }
        return;
    }

    let target = target.to_owned();
    let time_offset = state
        .table
        .get(&source.shader)
        .map_or(0.0, |e| e.time_offset);
    let original_not_shadow_caster =
        remapped.map_or(has_not_shadow_caster, |r| r.original_not_shadow_caster);
    let existing_stashed = remapped.and_then(|r| r.stashed_mesh.clone());
    let target_def = shaders.map(|s| s.get_or_default_cow(&target));

    // `surfaceparm nodraw` targets hide the entity by stashing/removing `Mesh3d` instead of
    // allocating a `Q3_FLAG_NODRAW` material and compiling an un-warmed pipeline.
    if target_def.as_deref().is_some_and(ShaderDef::is_nodraw) {
        if material.0.id() != original.id() {
            material.0 = original.clone();
        }
        let stashed = mesh3d.map(|m| m.0.clone()).or(existing_stashed);
        if mesh3d.is_some() {
            commands.entity(entity).remove::<Mesh3d>();
        }
        sync_not_shadow_caster(commands, entity, true, has_not_shadow_caster);
        let needs_update = remapped.is_none_or(|r| {
            r.original.id() != original.id()
                || r.stashed_mesh.as_ref().map(Handle::id) != stashed.as_ref().map(Handle::id)
                || r.original_not_shadow_caster != original_not_shadow_caster
        });
        if needs_update {
            commands.entity(entity).insert(RemappedSurface {
                original,
                stashed_mesh: stashed,
                original_not_shadow_caster,
            });
        }
        return;
    }

    let key = RemapTargetKey {
        shader: target,
        has_lightmap: source.has_lightmap,
        is_model: source.model.is_some(),
        time_offset: time_offset_bits(time_offset),
    };
    let template = if let Some(handle) = state.remap_materials.get(&key) {
        handle.clone()
    } else if time_offset != 0.0
        && let Some(handle) = state
            .remap_materials
            .get(&RemapTargetKey {
                time_offset: 0,
                ..key.clone()
            })
            .cloned()
            .and_then(|base| clone_remap_template_with_clock(build, &base, time_offset))
    {
        state.remap_materials.insert(key, handle.clone());
        handle
    } else {
        let Some(shaders) = shaders else {
            return;
        };
        let base_key = RemapBaseKey {
            shader: key.shader.clone(),
            has_lightmap: key.has_lightmap,
            is_model: key.is_model,
        };
        if try_spawn_async_remap_decode(state, build, shaders, base_key) {
            return;
        }
        let Some(handle) = build_remap_template_sync(build, shaders, &key, time_offset) else {
            return;
        };
        state.remap_materials.insert(key, handle.clone());
        handle
    };
    let handle = if let Some(Some(variant_key)) = source.model
        && let Some(cache) = build.model_cache.as_mut()
    {
        // Delegate lightgrid variant caching solely to `ModelMaterialCache` so
        // `prune_unused_variants` can evict unused buckets.
        cache.q3_variant(
            &template,
            variant_key,
            &mut build.materials,
            &mut build.animations,
        )
    } else {
        template
    };

    if let Some(stashed) = existing_stashed
        && mesh3d.is_none()
    {
        commands.entity(entity).insert(Mesh3d(stashed));
    }

    let target_casts_shadows = if let Some(def) = target_def.as_deref() {
        !should_skip_shadow_caster(def, source.has_lightmap)
    } else if let Some(mat) = build.materials.get(&handle) {
        matches!(mat.base.alpha_mode, AlphaMode::Opaque | AlphaMode::Mask(_))
    } else {
        !original_not_shadow_caster
    };
    let orig_shader_casts_shadows = shaders
        .map(|s| {
            let orig_def = s.get_or_default_cow(&source.shader);
            !should_skip_shadow_caster(&orig_def, source.has_lightmap)
        })
        .unwrap_or(!original_not_shadow_caster);
    // Entities spawned with `NotShadowCaster` despite a shadow-casting original shader (e.g.
    // foliage-only batches, viewmodels, preview rigs) keep shadows disabled across remaps.
    let force_no_shadow = original_not_shadow_caster && orig_shader_casts_shadows;
    let want_not_shadow_caster = match merged_source {
        Some(src) => !state.suspended_casters.contains(&src.caster) || !target_casts_shadows,
        None => force_no_shadow || !target_casts_shadows,
    };
    sync_not_shadow_caster(
        commands,
        entity,
        want_not_shadow_caster,
        has_not_shadow_caster,
    );

    if remapped.is_none_or(|r| {
        r.original.id() != original.id()
            || r.stashed_mesh.is_some()
            || r.original_not_shadow_caster != original_not_shadow_caster
    }) {
        commands.entity(entity).insert(RemappedSurface {
            original,
            stashed_mesh: None,
            original_not_shadow_caster,
        });
    }
    if material.0 != handle {
        material.0 = handle;
    }
}

/// Applies queued [`ShaderRemapEvent`]s and swaps the materials of affected surfaces (also
/// handles surfaces spawned or re-assigned while remaps are active, e.g. brush models placed by
/// the bridge, new model entities and model lightgrid variant swaps).
#[allow(clippy::type_complexity)]
pub fn apply_shader_remaps_system(
    mut commands: Commands,
    mut events: MessageReader<ShaderRemapEvent>,
    mut state: ResMut<ShaderRemapState>,
    mut build: RemapBuildParams,
    sun_casters: Query<
        (Entity, &SunShadowCasterMeta, Has<Mesh3d>),
        (
            With<SunShadowCasterBatch>,
            Without<MeshMaterial3d<Q3EnhancedMaterial>>,
        ),
    >,
    mut surfaces: ParamSet<(
        Query<
            (
                Entity,
                &mut MeshMaterial3d<Q3EnhancedMaterial>,
                Option<&Mesh3d>,
                Option<&RemappedSurface>,
                Option<&MergedSunShadowSource>,
                Has<NotShadowCaster>,
            ),
            Changed<MeshMaterial3d<Q3EnhancedMaterial>>,
        >,
        Query<(
            Entity,
            &mut MeshMaterial3d<Q3EnhancedMaterial>,
            Option<&Mesh3d>,
            Option<&RemappedSurface>,
            Option<&MergedSunShadowSource>,
            Has<NotShadowCaster>,
        )>,
    )>,
) {
    for event in events.read() {
        state.apply_event(event);
    }

    // Pre-build `.script` remap targets once when a new map commits (before `PostUpdate` runs
    // `spawn_map_pipeline_warmup_system` on the same frame).
    let current_bsp_ptr = build
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize));
    if current_bsp_ptr.is_some() && current_bsp_ptr != state.prewarmed_bsp_ptr {
        prewarm_map_remap_targets(&mut state, &mut build, current_bsp_ptr);
    }

    // Poll background texture decodes for unscripted runtime remaps without touching `state`
    // mutably on steady frames.
    if !state.pending_async.is_empty() {
        poll_pending_async_remaps(&mut state, &mut build);
    }

    let full_pass = state.dirty;
    if !full_pass && state.table.is_empty() {
        return;
    }
    if full_pass {
        // Only clear the flag when it is set: an unconditional write would flag
        // `ShaderRemapState` changed on every frame a remap is active.
        state.dirty = false;
    }

    if !full_pass && surfaces.p0().is_empty() {
        return;
    }

    let shaders: Option<Arc<ShaderLibrary>> =
        build.vfs_res.as_ref().map(|r| Arc::clone(&r.shaders));
    if full_pass {
        let mut next_suspended: HashSet<Entity> = HashSet::new();
        for (caster_entity, meta, has_mesh) in &sun_casters {
            let invalidated = shaders.as_deref().is_some_and(|shaders| {
                meta.shaders.iter().any(|s| {
                    let target = state.table.resolve(s);
                    target != s.as_str() && remap_invalidates_merged_caster(shaders, target)
                })
            });
            if invalidated {
                next_suspended.insert(caster_entity);
                if has_mesh {
                    commands.entity(caster_entity).remove::<Mesh3d>();
                }
            } else if !has_mesh {
                commands
                    .entity(caster_entity)
                    .insert(Mesh3d(meta.mesh.clone()));
            }
        }
        if state.suspended_casters != next_suspended {
            state.suspended_casters = next_suspended;
        }

        for (entity, mut material, mesh3d, remapped, merged_source, has_not_shadow_caster) in
            &mut surfaces.p1()
        {
            apply_remap_to_surface(
                &mut commands,
                &mut state,
                &mut build,
                shaders.as_ref(),
                entity,
                &mut material,
                mesh3d,
                remapped,
                merged_source,
                has_not_shadow_caster,
            );
        }
        state.prune_unused_remap_materials();
    } else {
        for (entity, mut material, mesh3d, remapped, merged_source, has_not_shadow_caster) in
            &mut surfaces.p0()
        {
            apply_remap_to_surface(
                &mut commands,
                &mut state,
                &mut build,
                shaders.as_ref(),
                entity,
                &mut material,
                mesh3d,
                remapped,
                merged_source,
                has_not_shadow_caster,
            );
        }
    }
}
