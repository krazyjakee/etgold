//! Parallel map/model/remap texture decoding, translucent glass tint extraction, and localized
//! stream surface bounds for background map loading.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bevy::asset::AssetId;
use bevy::prelude::{Color, Image, Vec3};
use bevy::render::render_resource::TextureFormat;
use etgold_bsp::BspMap;
use etgold_physics::ClipMap;
use etgold_shader::{MapSource, ShaderDef, ShaderLibrary, normalize_shader_name};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::batch::{PreparedPart, PreparedPlacement, join_scoped, load_worker_threads};
use super::world::StreamCells;
use crate::render::bsp_loader::{
    StagedImages, TextureCache, decode_rgba_from_vfs, load_shader_textures, only_cache_holds,
    placed_bounds_et,
};
use crate::render::coords::et_to_bevy_pos;
use crate::render::image_quality::{StreamSurfaceBound, TextureLoadFlags};
use crate::render::material::{plan_stage_layers, primary_diffuse_stage, stage_texture_frames};
use crate::render::presets::RenderSettings;
use crate::render::shader_remap::PrewarmRemapTarget;
use crate::render::sky::PrefetchedSkyFarbox;
use crate::render::visual_lab::tinted_glass::{
    TintedGlassProjections, evaluate_tinted_glass_color, evaluate_tinted_glass_color_rgba,
    extract_tinted_glass_projections, is_translucent_glass_shader,
};

/// Read-only inputs of [`decode_map_textures`].
pub(super) struct MapTextureSources<'a> {
    pub(super) bsp: &'a BspMap,
    pub(super) vfs: &'a Vfs,
    pub(super) shaders: &'a ShaderLibrary,
    pub(super) settings: &'a RenderSettings,
    pub(super) shader_defs: &'a [Cow<'a, ShaderDef>],
    pub(super) material_keys: &'a BTreeSet<(usize, bool)>,
}

impl MapTextureSources<'_> {
    /// Loads every texture of map material `(shader_idx, has_lightmap)`, returning the diffuse
    /// image asset ID when `shader_idx` is a translucent glass candidate so
    /// [`tinted_glass_projections`] can reuse the staged RGBA without re-decoding from VFS.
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

    /// Loads every texture of a `.script` `remapshader` target.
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
    Map {
        shader_idx: usize,
        has_lightmap: bool,
    },
    Model(String),
    Remap {
        shader: String,
        has_lightmap: bool,
        is_model: bool,
    },
}

/// One deduplicated diffuse/stage texture shared across multiple parallel decode groups,
/// pre-decoded once before per-material shader shards run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::render::bsp_loader) struct SharedStageTexture {
    pub(in crate::render::bsp_loader) path: String,
    pub(in crate::render::bsp_loader) clamped: bool,
    pub(in crate::render::bsp_loader) flags: TextureLoadFlags,
    pub(in crate::render::bsp_loader) allow_streaming: bool,
}

/// Canonical grouping key for a shader work item: uses `primary_material_texture` when present so
/// `tcGen environment` coat shaders share a worker group with the base surface shader whose PBR
/// maps they derive from.
pub(in crate::render::bsp_loader) fn shader_texture_group_key(def: Option<&ShaderDef>) -> String {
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
/// worker shards.
pub(in crate::render::bsp_loader) fn collect_shared_stage_textures<'a>(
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
/// Phase-2 workers hit warm cache entries instead of decoding duplicates.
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
    let parent_tex = Arc::new(std::mem::take(textures));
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
    let parent_ref = &parent_tex;
    let shards: Vec<(TextureCache, StagedImages)> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(active_workers.saturating_sub(1));
        for _ in 1..active_workers {
            handles.push(scope.spawn(move || {
                let mut local_tex = TextureCache::delta_child(Arc::clone(parent_ref));
                let mut local_img = base_images.fork();
                run_worker_ref(&mut local_tex, &mut local_img);
                local_tex.detach_parent();
                (local_tex, local_img)
            }));
        }
        let mut local_tex = TextureCache::delta_child(Arc::clone(parent_ref));
        let mut local_img = base_images.fork();
        run_worker_ref(&mut local_tex, &mut local_img);
        local_tex.detach_parent();
        let mut out = Vec::with_capacity(active_workers);
        out.push((local_tex, local_img));
        for handle in handles {
            out.push(join_scoped(handle));
        }
        out
    });
    let mut base = Arc::try_unwrap(parent_tex).unwrap_or_else(|arc| (*arc).clone());
    let mut shards_tex = Vec::with_capacity(shards.len());
    let mut shards_img = Vec::with_capacity(shards.len());
    for (local_tex, local_img) in shards {
        shards_tex.push(local_tex);
        shards_img.push(local_img);
    }
    base.absorb_staged_batch(shards_tex);
    for mut local_img in shards_img {
        local_img.pending.retain(|(h, _)| !only_cache_holds(h));
        images.extend(local_img);
    }
    *textures = base;
}

/// Decodes / generates every map, model, and `.script` remap-target texture (diffuse, `animMap`
/// frames, stage layers, procedural PBR maps) plus the sky farbox using two-pass deduplicated
/// work-stealing across bounded off-ECS load worker threads.
///
/// Also returns `shader_idx -> AssetId<Image>` for translucent glass map shaders so
/// [`tinted_glass_projections`] reuses the already-staged diffuse RGBA without re-reading VFS.
pub(super) fn decode_map_textures(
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
    // for fine-grained dynamic work-stealing.
    let mut diffuse_group: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Vec<TextureWorkItem>> = Vec::new();
    let mut stage_scan: Vec<(usize, Cow<'_, ShaderDef>, bool)> = Vec::new();
    let mut assign = |def: Option<_>, item: TextureWorkItem, allow_primary_streaming: bool| {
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
            TextureWorkItem::Map {
                shader_idx,
                has_lightmap,
            },
            true,
        );
    }
    for model_shader in model_shader_names {
        let def = src.shaders.get_or_default_cow(&model_shader);
        assign(Some(def), TextureWorkItem::Model(model_shader), false);
    }
    for target in remap_targets {
        let def = src.shaders.get_or_default_cow(&target.shader);
        assign(
            Some(def),
            TextureWorkItem::Remap {
                shader: target.shader.clone(),
                has_lightmap: target.has_lightmap,
                is_model: target.is_model,
            },
            !target.is_model,
        );
    }

    // Phase 1: pre-decode stage/diffuse textures shared across >= 2 groups once so Phase-2
    // workers hit warm cache entries instead of decoding duplicate secondary textures.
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
    let parent_tex = Arc::new(std::mem::take(textures));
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
                        TextureWorkItem::Map {
                            shader_idx,
                            has_lightmap,
                        } => {
                            if let Some(glass) =
                                src.load_map_shader(shader_idx, has_lightmap, local_tex, local_img)
                            {
                                local_glass.push(glass);
                            }
                        }
                        TextureWorkItem::Model(name) => {
                            src.load_model_shader(&name, local_tex, local_img);
                        }
                        TextureWorkItem::Remap {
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
    let parent_ref = &parent_tex;
    let shards: Vec<(TextureCache, StagedImages, Vec<(usize, AssetId<Image>)>)> =
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(active_workers.saturating_sub(1));
            for _ in 1..active_workers {
                handles.push(scope.spawn(move || {
                    let mut local_tex = TextureCache::delta_child(Arc::clone(parent_ref));
                    let mut local_img = base_images.fork();
                    let mut local_glass = Vec::new();
                    run_texture_worker_ref(&mut local_tex, &mut local_img, &mut local_glass);
                    local_tex.detach_parent();
                    (local_tex, local_img, local_glass)
                }));
            }
            // Calling thread prefetches the sky farbox first, then joins the dynamic texture queue.
            let mut local_tex = TextureCache::delta_child(Arc::clone(parent_ref));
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
            local_tex.detach_parent();
            let mut out = Vec::with_capacity(active_workers);
            out.push((local_tex, local_img, local_glass));
            for handle in handles {
                out.push(join_scoped(handle));
            }
            out
        });

    let mut base = Arc::try_unwrap(parent_tex).unwrap_or_else(|arc| (*arc).clone());
    let mut added_sidecar_hits = 0usize;
    let mut shards_tex = Vec::with_capacity(shards.len());
    let mut shards_img = Vec::with_capacity(shards.len());
    for (local_tex, local_img, local_glass) in shards {
        added_sidecar_hits += local_tex.sidecar_hits;
        shards_tex.push(local_tex);
        shards_img.push(local_img);
        for (shader_idx, img_id) in local_glass {
            glass_diffuse_ids.entry(shader_idx).or_insert(img_id);
        }
    }
    base.absorb_staged_batch(shards_tex);
    // Drop duplicate images from secondary/sky shards whose handles were not adopted by
    // `textures` (or the sky farbox) so they are not uploaded as orphans.
    for mut local_img in shards_img {
        local_img.pending.retain(|(h, _)| !only_cache_holds(h));
        images.extend(local_img);
    }
    base.sidecar_hits = base_sidecar_hits + added_sidecar_hits;
    *textures = base;
    (sky_farbox, glass_diffuse_ids)
}

/// Parallel two-pass pre-decode of model / `.egwsurf` Q3 shader textures using delta
/// [`TextureCache`] shards (respecting `textures.static_model_streaming()` and
/// `textures.record_diffuse_averages`).
pub(super) fn decode_model_shader_batch_parallel(
    vfs: &Vfs,
    shaders: &ShaderLibrary,
    settings: &RenderSettings,
    shader_names: &BTreeSet<String>,
    textures: &mut TextureCache,
    images: &mut StagedImages,
) {
    if shader_names.is_empty() {
        return;
    }
    let _ = textures.missing_fallback(images);
    let workers = load_worker_threads();
    if workers <= 1 || shader_names.len() == 1 {
        for name in shader_names {
            crate::render::models::prewarm_model_shader_textures(
                name, vfs, shaders, settings, textures, images,
            );
        }
        return;
    }
    let allow_stream = textures.static_model_streaming();
    let mut diffuse_group: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Vec<&str>> = Vec::new();
    let mut stage_scan: Vec<(usize, Cow<'_, ShaderDef>, bool)> = Vec::new();
    for name in shader_names {
        let def = shaders.get_or_default_cow(name);
        let key = shader_texture_group_key(Some(&def));
        let group_idx = *diffuse_group.entry(key).or_insert_with(|| {
            let idx = groups.len();
            groups.push(Vec::new());
            idx
        });
        groups[group_idx].push(name.as_str());
        stage_scan.push((group_idx, def, allow_stream));
    }
    let shared_stage = collect_shared_stage_textures(
        stage_scan
            .iter()
            .map(|(group_idx, def, stream)| (*group_idx, &**def, *stream)),
    );
    drop(stage_scan);
    predecode_shared_stage_textures(vfs, &shared_stage, workers, textures, images);

    let group_slots: Vec<Mutex<Option<Vec<&str>>>> =
        groups.into_iter().map(|g| Mutex::new(Some(g))).collect();
    let group_count = group_slots.len();
    let next_group = AtomicUsize::new(0);
    let active_workers = workers.min(group_count);
    let base_sidecar_hits = textures.sidecar_hits;
    let parent_tex = Arc::new(std::mem::take(textures));
    let base_images = &*images;
    let run_worker = |local_tex: &mut TextureCache, local_img: &mut StagedImages| {
        loop {
            let idx = next_group.fetch_add(1, Ordering::Relaxed);
            if idx >= group_count {
                break;
            }
            let group = group_slots[idx]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let Some(names) = group else {
                continue;
            };
            for name in names {
                crate::render::models::prewarm_model_shader_textures(
                    name, vfs, shaders, settings, local_tex, local_img,
                );
            }
        }
    };
    let run_worker_ref = &run_worker;
    let parent_ref = &parent_tex;
    let shards: Vec<(TextureCache, StagedImages)> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(active_workers.saturating_sub(1));
        for _ in 1..active_workers {
            handles.push(scope.spawn(move || {
                let mut local_tex = TextureCache::delta_child(Arc::clone(parent_ref));
                let mut local_img = base_images.fork();
                run_worker_ref(&mut local_tex, &mut local_img);
                local_tex.detach_parent();
                (local_tex, local_img)
            }));
        }
        let mut local_tex = TextureCache::delta_child(Arc::clone(parent_ref));
        let mut local_img = base_images.fork();
        run_worker_ref(&mut local_tex, &mut local_img);
        local_tex.detach_parent();
        let mut out = Vec::with_capacity(active_workers);
        out.push((local_tex, local_img));
        for handle in handles {
            out.push(join_scoped(handle));
        }
        out
    });
    let mut base = Arc::try_unwrap(parent_tex).unwrap_or_else(|arc| (*arc).clone());
    let mut added_sidecar_hits = 0usize;
    let mut shards_tex = Vec::with_capacity(shards.len());
    let mut shards_img = Vec::with_capacity(shards.len());
    for (local_tex, local_img) in shards {
        added_sidecar_hits += local_tex.sidecar_hits;
        shards_tex.push(local_tex);
        shards_img.push(local_img);
    }
    base.absorb_staged_batch(shards_tex);
    for mut local_img in shards_img {
        local_img.pending.retain(|(h, _)| !only_cache_holds(h));
        images.extend(local_img);
    }
    base.sidecar_hits = base_sidecar_hits + added_sidecar_hits;
    *textures = base;
}

/// Extracts sunlit stained/tinted-glass interior sunlight projections, reusing already staged
/// RGBA8 diffuse images from `decode_map_textures` to avoid decoding glass textures twice.
pub(in crate::render::bsp_loader) fn tinted_glass_projections(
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

/// Per-texture localized surface bounds for HD texture mip streaming: world surface cells plus
/// placed inline brush models (`func_door`, `func_static`, `func_explosive`, `script_mover`), so
/// textures shared with distant worldspawn brushes still promote to mip 0 when the camera
/// approaches a door or interactive brush.
pub(super) fn texture_stream_bounds(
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
