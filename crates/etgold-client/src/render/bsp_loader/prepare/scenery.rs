//! Prepare the embedded images shared by EGW scenery and its detail levels before
//! the main thread builds materials. Unstaged images still use the normal loader.

use std::collections::HashSet;
use std::sync::Mutex;

use bevy::prelude::{Handle, Image, Vec3};
use etgold_bsp::EgwManifest;
use etgold_models::GlbScene;
use etgold_vfs::Vfs;

use super::{MapLoadProgress, MapLoadStep, load_worker_threads, parallel_map_chunks};
use crate::render::bsp_loader::{StagedImages, TextureCache, decode_rgba};
use crate::render::egw_world::{read_glb_scene, stock};
use crate::render::models::{EmbeddedKey, GlbTextureRole, glb_embedded_mime_hint};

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
                let Some(rgba) =
                    decode_rgba(&image.bytes, glb_embedded_mime_hint(&image.mime_type))
                else {
                    continue;
                };
                let average = if role == BaseColor {
                    stock::average_rgba_linear_rgb(&rgba)
                } else {
                    None
                };
                let handle = role.upload(textures, images, rgba);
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
    manifest: &EgwManifest,
    vfs: &Vfs,
    textures: &mut TextureCache,
    images: &mut StagedImages,
    progress: &MapLoadProgress,
) {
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
    if total == 0 {
        return;
    }
    progress.set(MapLoadStep::Scenery { done: 0, total });
    let started = std::time::Instant::now();
    let batch = SceneryBatch::default();
    let shards = parallel_map_chunks(paths, load_worker_threads().min(4), |paths| {
        let mut staged = images.fork();
        let mut entries = Vec::new();
        for path in paths {
            if let Some(scene) = read_glb_scene(vfs, path) {
                batch.stage_scene(&scene, textures, &mut staged, |key, handle, avg| {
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
    tracing::info!(
        models = total,
        textures = textures.staged_embedded.len(),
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
}
