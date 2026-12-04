use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::batch::{
    MAX_LOAD_WORKER_THREADS, PARALLEL_CHUNK_SIZE, load_worker_threads,
    load_worker_threads_for_cores, parallel_map_chunks,
};
use super::prefetch::{ModelPrefetchInput, prefetch_models};
use crate::render::bsp_loader::{MapPrecacheLists, StagedImages, TextureCache};
use crate::render::image_quality::TextureLoadFlags;
use crate::render::presets::RenderSettings;
use crate::render::weapons::WeaponAssetCache;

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
    let empty: Vec<usize> = parallel_map_chunks(Vec::new(), 4, std::convert::identity);
    assert!(empty.is_empty());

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
