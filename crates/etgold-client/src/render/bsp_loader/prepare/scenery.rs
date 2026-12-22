//! Prepare the embedded images shared by EGW scenery and its detail levels before
//! the main thread builds materials. Unstaged images still use the normal loader.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;

use bevy::prelude::{Handle, Image, Vec3};
use etgold_models::GlbScene;
use etgold_shader::{ShaderLibrary, normalize_shader_name};
use etgold_vfs::Vfs;

use super::textures::decode_model_shader_batch_parallel;
use super::{MapLoadProgress, MapLoadStep, load_worker_threads, parallel_map_chunks};
use crate::render::bsp_loader::{StagedImages, TextureCache};
use crate::render::egw_world::{
    EgwWorldAssets, egw_world_fingerprint, load_egw_rgba_image, peek_prepared_egw_scenery_inputs,
    read_glb_scene, stock, store_prepared_q3_texture_averages,
};
use crate::render::models::{EmbeddedKey, GlbTextureRole};
use crate::render::presets::RenderSettings;

/// Limit the extra memory held while the previous world can still be resident.
const MAX_STAGED_BYTES: usize = 128 * 1024 * 1024;
const MAX_TEXTURES: usize = 4096;

#[derive(Default)]
struct SceneryBatch {
    seen: Mutex<HashSet<EmbeddedKey>>,
    bytes: Mutex<usize>,
}

impl SceneryBatch {
    fn stage_scene(
        &self,
        scene: &GlbScene,
        textures: &TextureCache,
        images: &mut StagedImages,
        mut retain: impl FnMut(EmbeddedKey, Handle<Image>, Option<Vec3>),
    ) {
        use GlbTextureRole::*;
        let mut visited = HashSet::new();
        for idx in scene.primitives.iter().filter_map(|p| p.material) {
            if !visited.insert(idx) {
                continue;
            }
            let Some(mat) = scene.materials.get(idx) else {
                continue;
            };
            if mat.name.as_deref().is_some_and(stock::is_q3_material_name) {
                continue;
            }
            for (slot, role) in [
                (mat.base_color_texture, BaseColor),
                (mat.metallic_roughness_texture, MetallicRoughness),
                (mat.normal_texture, Normal),
                (mat.occlusion_texture, Occlusion),
                (mat.emissive_texture, Emissive),
            ] {
                let Some(image) = slot.and_then(|t| scene.images.get(t.image)) else {
                    continue;
                };
                let key = role.key(&image.bytes);
                {
                    let mut seen = self
                        .seen
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if seen.len() >= MAX_TEXTURES || !seen.insert(key) {
                        continue;
                    }
                }
                let Some((handle, average)) = role.load_or_decode_cached(
                    key,
                    &image.bytes,
                    &image.mime_type,
                    textures,
                    images,
                ) else {
                    continue;
                };
                let bytes = images
                    .pending
                    .last()
                    .and_then(|(_, img)| img.data.as_ref())
                    .map_or(0, Vec::len);
                let mut used = self
                    .bytes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if bytes > MAX_STAGED_BYTES.saturating_sub(*used) {
                    images.pending.pop();
                    continue;
                }
                *used += bytes;
                drop(used);
                retain(key, handle, average);
            }
        }
    }
}

pub(super) fn prepare_scenery_textures(
    world: &EgwWorldAssets,
    vfs: &Vfs,
    shaders: &ShaderLibrary,
    settings: &RenderSettings,
    textures: &mut TextureCache,
    images: &mut StagedImages,
    progress: &MapLoadProgress,
) {
    let manifest = &world.manifest;
    let fingerprint = egw_world_fingerprint(world);
    let preloaded = peek_prepared_egw_scenery_inputs(fingerprint);
    let (parsed_glb_scenes, surface_table, prefetched_q3_models) = match preloaded {
        Some((glbs, surf, q3s)) => (glbs, surf, q3s),
        None => (HashMap::new(), None, HashMap::new()),
    };

    let mut seen = HashSet::new();
    let paths: Vec<_> = manifest
        .instances
        .iter()
        .flat_map(|inst| {
            std::iter::once(inst.model_path.as_str())
                .chain(inst.lod_models.iter().map(|lod| lod.model_path.as_str()))
        })
        .filter(|&p| !stock::is_q3_model_path(p) && seen.insert(p))
        .collect();
    let total = paths.len();
    let workers = load_worker_threads();
    let started = std::time::Instant::now();
    let batch = SceneryBatch::default();

    if total > 0 {
        progress.set(MapLoadStep::Scenery { done: 0, total });
        let parsed_ref = &parsed_glb_scenes;
        let shards = parallel_map_chunks(paths, workers, |paths| {
            let mut staged = images.fork();
            let mut entries = Vec::new();
            for path in paths {
                let owned_scene;
                let scene: Option<&GlbScene> = match parsed_ref.get(path) {
                    Some(arc) => Some(arc.as_ref()),
                    None => {
                        owned_scene = read_glb_scene(vfs, path);
                        owned_scene.as_ref()
                    }
                };
                if let Some(scene) = scene {
                    batch.stage_scene(scene, textures, &mut staged, |key, handle, avg| {
                        entries.push((key, (handle, avg)));
                    });
                }
                progress.model_finished();
            }
            vec![(staged, entries)]
        });
        for (staged, entries) in shards {
            images.extend(staged);
            textures.staged_embedded.extend(entries);
        }
    }

    // Collect every Q3 shader referenced by `.glb` Q3-named materials, `.md3`/`.mdc` props, and
    // `.egwsurf` world + inline brush faces so all of them decode in parallel off-thread with
    // `static_model_streaming` enabled (matching `prepare_egw_stock_assets_system`).
    let mut q3_shader_names: BTreeSet<String> = BTreeSet::new();
    let mut q3_avg_tex_paths: BTreeSet<String> = BTreeSet::new();
    for scene in parsed_glb_scenes.values() {
        for mat in &scene.materials {
            if let Some(name) = mat
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| stock::is_q3_material_name(n))
            {
                q3_shader_names.insert(name.to_owned());
                if mat.base_color_texture.is_none() {
                    let tex_path =
                        stock::shader_image_path(shaders, name).unwrap_or_else(|| name.to_owned());
                    q3_avg_tex_paths.insert(tex_path);
                }
            }
        }
    }
    for set in prefetched_q3_models.values() {
        for lod in &set.lods {
            for idx in 0..lod.surfaces.len() {
                if let Some(shader) = lod.resolve_shader(idx, None) {
                    let trimmed = shader.trim();
                    if !trimmed.is_empty() {
                        q3_shader_names.insert(trimmed.to_owned());
                    }
                }
            }
        }
    }
    if let Some(table) = surface_table.as_deref() {
        for face in table.faces_for(manifest) {
            let trimmed = face.shader.trim();
            if !trimmed.is_empty() {
                q3_shader_names.insert(trimmed.to_owned());
            }
        }
        for face in table.inline_faces_for(manifest) {
            let trimmed = face.shader.trim();
            if !trimmed.is_empty() {
                q3_shader_names.insert(trimmed.to_owned());
            }
        }
    }

    let q3_shader_count = q3_shader_names.len();
    if !q3_shader_names.is_empty() {
        // Keep `pending_stream_entries` clean of EGW static-model entries during commit (so
        // `commit_prepared_map` does not register them with empty BSP bounds); each cached entry
        // retains its `stream_reg` and re-emits it during `prepare_egw_stock_assets_system` when
        // spatial `.egw` bounds are registered.
        let pending_before = textures.pending_stream_entries_len();
        textures.set_static_model_streaming(true);
        textures.set_record_diffuse_averages(true);
        decode_model_shader_batch_parallel(
            vfs,
            shaders,
            settings,
            &q3_shader_names,
            textures,
            images,
        );
        textures.set_record_diffuse_averages(false);
        textures.set_static_model_streaming(false);
        textures.truncate_pending_stream_entries(pending_before);
    }

    if !q3_avg_tex_paths.is_empty() {
        let mut averages: stock::Q3TextureAverageCache =
            HashMap::with_capacity(q3_avg_tex_paths.len());
        let mut missing_paths: Vec<String> = Vec::new();
        for tex_path in q3_avg_tex_paths {
            let norm = normalize_shader_name(&tex_path);
            if let Some(&avg) = textures.diffuse_averages.get(&norm) {
                averages.insert(tex_path, Some(avg));
            } else {
                missing_paths.push(tex_path);
            }
        }
        if !missing_paths.is_empty() {
            // Disk-cache / `.dds` hits skipped RGBA decode; compute their averages in parallel
            // off-thread so `bake_q3_texture_base_color_averages` never touches VFS on main thread.
            let computed = parallel_map_chunks(missing_paths, workers, |chunk| {
                chunk
                    .into_iter()
                    .map(|path| {
                        let avg = load_egw_rgba_image(vfs, &path)
                            .and_then(|rgba| stock::average_rgba_linear_rgb(&rgba));
                        (path, avg)
                    })
                    .collect()
            });
            averages.extend(computed);
        }
        store_prepared_q3_texture_averages(fingerprint, averages);
    }

    tracing::info!(
        models = total,
        textures = textures.staged_embedded.len(),
        q3_shaders = q3_shader_count,
        bytes = batch
            .bytes
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        elapsed_ms = started.elapsed().as_millis(),
        "prepared scenery textures off-thread"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::prelude::Assets;
    use etgold_models::{GlbImage, GlbMaterial, GlbPrimitive, GlbTextureRef};

    #[test]
    fn scenery_reuses_staged_images_across_models_and_keeps_roles_distinct() {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let texture = Some(GlbTextureRef {
            image: 0,
            tex_coord: 0,
        });
        let scene = GlbScene {
            primitives: vec![GlbPrimitive {
                material: Some(0),
                mesh_name: None,
                node_name: None,
                positions: vec![],
                normals: vec![],
                uvs: vec![],
                colors: None,
                indices: vec![],
            }],
            materials: vec![GlbMaterial {
                base_color_texture: texture,
                normal_texture: texture,
                ..Default::default()
            }],
            images: vec![GlbImage {
                name: None,
                mime_type: "image/png".into(),
                bytes: bytes.into_inner(),
            }],
            ..Default::default()
        };
        let mut assets = Assets::default();
        let mut staged = StagedImages::new(&assets);
        let batch = SceneryBatch::default();
        let mut live = TextureCache::default();
        let mut worker = live.staging_copy();
        for _ in 0..2 {
            batch.stage_scene(&scene, &live, &mut staged, |key, handle, avg| {
                worker.staged_embedded.insert(key, (handle, avg));
            });
        }
        assert_eq!(staged.len(), 2);
        let full = SceneryBatch {
            bytes: Mutex::new(MAX_STAGED_BYTES),
            ..Default::default()
        };
        full.stage_scene(&scene, &live, &mut staged, |_, _, _| panic!("over budget"));
        assert_eq!(staged.len(), 2);
        let key = GlbTextureRole::BaseColor.key(&scene.images[0].bytes);
        let (handle, average) = worker.staged_embedded[&key].clone();
        assert_eq!(average, Some(Vec3::X));
        assert!(assets.get(&handle).is_none());
        staged.commit(&mut assets);
        live.absorb_staged(worker);
        assert!(assets.get(&handle).is_some());
        assert_eq!(
            Handle::<Image>::Strong(live.embedded[&key].upgrade().unwrap()),
            handle
        );
        live.begin_map_generation();
        assert!(live.staged_embedded.is_empty());
        assert!(live.embedded.is_empty());
    }

    #[test]
    fn scenery_embedded_textures_hit_disk_cache_and_preserve_average() {
        let dir = std::env::temp_dir().join(format!(
            "etgold_scenery_disk_cache_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let raw_png = bytes.into_inner();
        let key = GlbTextureRole::BaseColor.key(&raw_png);

        let mut live = TextureCache::default();
        live.set_disk_cache_dir(Some(dir.clone()));

        let mut assets = Assets::default();
        let mut staged = StagedImages::new(&assets);
        let (_, avg_cold) = GlbTextureRole::BaseColor
            .load_or_decode_cached(key, &raw_png, "image/png", &live, &mut staged)
            .expect("cold decode");
        assert_eq!(avg_cold, Some(Vec3::X));
        assert_eq!(staged.len(), 1);

        // Passing corrupted bytes with the same key proves the warm path reads straight from
        // the `.etx` disk cache without decoding the embedded PNG.
        let (cached_handle, avg_warm) = GlbTextureRole::BaseColor
            .load_or_decode_cached(key, b"not-a-valid-png", "image/png", &live, &mut staged)
            .expect("warm disk cache hit");
        assert!(
            avg_warm.is_some_and(|v| (v - Vec3::X).length() < 0.01),
            "cached average should round-trip: {avg_warm:?}"
        );
        staged.commit(&mut assets);
        assert!(assets.get(&cached_handle).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
