use std::path::PathBuf;
use std::sync::Arc;

use bevy::render::render_resource::TextureFormat;
use etgold_shader::MaterialClass;
use etgold_vfs::{Vfs, VfsConfig};
use image::{ImageFormat, Rgba, RgbaImage};

use super::*;
use crate::render::image_quality::{
    MipFilterMode, SidecarMapKind, StreamReloadSource, TextureLoadFlags,
    procedural_pbr_max_dim_for_budget_mb, streaming_base_dim_for_budget_mb,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "etgold_texcache_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_png(path: &std::path::Path, img: &RgbaImage) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    img.save_with_format(path, ImageFormat::Png)
        .expect("save png");
}

fn make_bc_dds(width: u32, height: u32, mips: u32, dxgi_format: u32) -> Vec<u8> {
    let mut total_bytes = 0usize;
    let (mut w, mut h) = (width, height);
    for _ in 0..mips {
        total_bytes += (w.max(1).div_ceil(4) as usize) * (h.max(1).div_ceil(4) as usize) * 16;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    let mut dds = vec![0u8; 148 + total_bytes];
    dds[0..4].copy_from_slice(b"DDS ");
    dds[4..8].copy_from_slice(&124u32.to_le_bytes());
    dds[12..16].copy_from_slice(&height.to_le_bytes());
    dds[16..20].copy_from_slice(&width.to_le_bytes());
    dds[28..32].copy_from_slice(&mips.to_le_bytes());
    dds[80..84].copy_from_slice(&0x4u32.to_le_bytes()); // DDPF_FOURCC
    dds[84..88].copy_from_slice(b"DX10");
    dds[128..132].copy_from_slice(&dxgi_format.to_le_bytes());
    dds[132..136].copy_from_slice(&3u32.to_le_bytes()); // TEXTURE2D
    dds[140..144].copy_from_slice(&1u32.to_le_bytes()); // arraySize = 1
    dds
}

fn empty_vfs(dir: &std::path::Path) -> Vfs {
    Vfs::mount(VfsConfig::new(dir, dir, "etmain")).expect("mount vfs")
}

#[test]
fn uncompressed_streamed_diffuse_downsamples_directly_to_base_dim_on_load() {
    let dir = temp_dir("direct_base_dim");
    let tex_path = dir.join("etmain/textures/test/hd_wall.png");
    let hd = RgbaImage::from_fn(1024, 1024, |x, y| {
        if (x + y).is_multiple_of(2) {
            Rgba([255, 255, 255, 255])
        } else {
            Rgba([0, 0, 0, 255])
        }
    });
    write_png(&tex_path, &hd);
    let vfs = empty_vfs(&dir);
    let mut images = Assets::<Image>::default();
    let mut cache = TextureCache::default();
    cache.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 256, false);

    let (handle, transient) = cache.load_diffuse(&vfs, &mut images, "textures/test/hd_wall", false);
    assert!(transient.is_some());

    // 1024x1024 with base_dim=256 skips 2 top mips directly -> 256x256 with 9 mip levels.
    let uploaded = images.get(&handle).expect("uploaded diffuse");
    assert_eq!(uploaded.texture_descriptor.size.width, 256);
    assert_eq!(uploaded.texture_descriptor.size.height, 256);
    assert_eq!(uploaded.texture_descriptor.mip_level_count, 9);
    // Linear-light direct downsample preserves 50% physical energy (~188 sRGB).
    let r0 = uploaded.data.as_ref().unwrap()[0];
    assert!((185..=190).contains(&r0), "expected linear ~188, got {r0}");

    let pending = cache.take_pending_stream_entries();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].full_width, 1024);
    assert_eq!(pending[0].full_height, 1024);
    assert_eq!(pending[0].current_mip_skip, 2);
    assert_eq!(pending[0].base_mip_skip, 2);
    assert!(pending[0].demoted_tail.is_some());
    assert!(pending[0].reload_source.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn procedural_pbr_scales_max_dim_on_low_budget_and_tracks_vram_and_toksvig() {
    let dir = temp_dir("pbr_budget");
    let vfs = empty_vfs(&dir);
    let mut images = Assets::<Image>::default();
    let noisy = RgbaImage::from_fn(512, 512, |x, y| {
        let v = if (x + y).is_multiple_of(2) { 240 } else { 20 };
        Rgba([v, v, v, 255])
    });

    // Tiered procedural PBR caps: 256px (<= 256 MiB), 512px (512 MiB), 1024px (>= 1024 MiB).
    assert_eq!(procedural_pbr_max_dim_for_budget_mb(1024), 1024);
    assert_eq!(procedural_pbr_max_dim_for_budget_mb(512), 512);
    assert_eq!(procedural_pbr_max_dim_for_budget_mb(256), 256);

    let mut low_cache = TextureCache::default();
    low_cache.configure_mip_and_streaming(
        MipFilterMode::LinearHighQuality,
        true,
        streaming_base_dim_for_budget_mb(256),
        false,
    );
    assert_eq!(low_cache.procedural_pbr_max_dim(), 256);

    // Even when a caller supplies a 512px MultiscaleLuma, low-budget TextureCache scales
    // procedural PBR maps down to 256px (4x less VRAM) and accounts them in
    // `fixed_pbr_vram_bytes`.
    let big_pyramid = crate::render::material::MultiscaleLuma::from_diffuse(&noisy);
    let n_handle = low_cache
        .load_or_generate_normal(
            &vfs,
            &mut images,
            "textures/test/metal",
            Some(&big_pyramid),
            MaterialClass::BareMetal,
            false,
        )
        .expect("procedural normal");
    let n_img = images.get(&n_handle).expect("normal image");
    assert_eq!(n_img.texture_descriptor.size.width, 256);
    assert_eq!(n_img.texture_descriptor.size.height, 256);
    let after_n = low_cache.fixed_pbr_vram_bytes();
    assert!(after_n > 0);
    // Transient `last_normal_lengths` was populated for the paired roughness call.
    assert!(low_cache.last_normal_lengths.is_some());

    let (r_handle, _) = low_cache
        .load_or_generate_roughness(
            &vfs,
            &mut images,
            "textures/test/metal",
            Some(&big_pyramid),
            0.30,
            0.9,
            MaterialClass::BareMetal,
        )
        .expect("procedural orm");
    let r_img = images.get(&r_handle).expect("orm image");
    assert_eq!(r_img.texture_descriptor.size.width, 256);
    assert_eq!(r_img.texture_descriptor.size.height, 256);
    // Transient `last_normal_lengths` was consumed by `load_or_generate_roughness`.
    assert!(low_cache.last_normal_lengths.is_none());
    assert!(low_cache.fixed_pbr_vram_bytes() > after_n);

    // High budget (512px) produces 512x512 procedural PBR maps (~4x larger VRAM footprint).
    let mut high_cache = TextureCache::default();
    high_cache.configure_mip_and_streaming(
        MipFilterMode::LinearHighQuality,
        true,
        streaming_base_dim_for_budget_mb(1024),
        false,
    );
    let high_n = high_cache
        .load_or_generate_normal(
            &vfs,
            &mut images,
            "textures/test/metal",
            Some(&big_pyramid),
            MaterialClass::BareMetal,
            false,
        )
        .expect("high normal");
    assert_eq!(
        images.get(&high_n).unwrap().texture_descriptor.size.width,
        512
    );
    assert!(high_cache.fixed_pbr_vram_bytes() >= after_n * 3);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bc5_and_bc7_dds_pbr_sidecars_load_compressed_and_register_for_lockstep_streaming() {
    let dir = temp_dir("dds_sidecar");
    let sidecar_root = dir.join("etgold_pbr");
    std::fs::create_dir_all(sidecar_root.join("textures/stone")).expect("mkdir");
    // 1024x1024 BC5 normal sidecar (`DXGI_FORMAT_BC5_UNORM = 83`) + 1024x1024 BC7 ORM sidecar
    // (`DXGI_FORMAT_BC7_UNORM = 98`).
    std::fs::write(
        sidecar_root.join("textures/stone/wall_n.dds"),
        make_bc_dds(1024, 1024, 3, 83),
    )
    .expect("write bc5");
    std::fs::write(
        sidecar_root.join("textures/stone/wall_orm.dds"),
        make_bc_dds(1024, 1024, 3, 98),
    )
    .expect("write bc7");

    let vfs = empty_vfs(&dir);
    let mut images = Assets::<Image>::default();
    let mut cache = TextureCache::default();
    cache.configure_visual_lab(true, Some(sidecar_root));
    cache.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 512, true);

    let n_handle = cache
        .load_or_generate_normal(
            &vfs,
            &mut images,
            "textures/stone/wall",
            None,
            MaterialClass::RoughStone,
            false,
        )
        .expect("bc5 normal");
    let n_img = images.get(&n_handle).expect("n img");
    assert_eq!(n_img.texture_descriptor.format, TextureFormat::Bc5RgUnorm);
    // Streamed from 1024 -> base_dim 512 (`base_skip = 1`).
    assert_eq!(n_img.texture_descriptor.size.width, 512);
    assert_eq!(n_img.texture_descriptor.size.height, 512);

    let (orm_handle, has_m) = cache
        .load_or_generate_roughness(
            &vfs,
            &mut images,
            "textures/stone/wall",
            None,
            0.8,
            0.0,
            MaterialClass::RoughStone,
        )
        .expect("bc7 orm");
    assert!(has_m);
    let orm_img = images.get(&orm_handle).expect("orm img");
    assert_eq!(
        orm_img.texture_descriptor.format,
        TextureFormat::Bc7RgbaUnorm
    );
    assert_eq!(orm_img.texture_descriptor.size.width, 512);

    // Both streamed sidecars are registered under `textures/stone/wall` (lockstep with
    // diffuse) and are NOT double-counted in `fixed_pbr_vram_bytes`.
    assert_eq!(cache.fixed_pbr_vram_bytes(), 0);
    assert_eq!(cache.sidecar_hits(), 2);
    let pending = cache.take_pending_stream_entries();
    assert_eq!(pending.len(), 2);
    assert!(
        pending
            .iter()
            .all(|r| r.normalized_key == "textures/stone/wall")
    );
    assert!(
        pending
            .iter()
            .all(|r| r.compressed_dds && r.base_mip_skip == 1)
    );
    assert!(matches!(
        pending[0].reload_source,
        Some(StreamReloadSource::SidecarFile {
            kind: SidecarMapKind::Normal,
            ..
        })
    ));
    assert!(matches!(
        pending[1].reload_source,
        Some(StreamReloadSource::SidecarFile {
            kind: SidecarMapKind::Orm,
            ..
        })
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn disk_cache_roundtrip_serves_diffuse_and_pbr_byte_identically_without_source_redecode() {
    let dir = temp_dir("disk_cache_e2e");
    let tex_path = dir.join("etmain/textures/test/cached_metal.png");
    let hd = RgbaImage::from_fn(1024, 1024, |x, y| {
        let v = if ((x / 4) + (y / 4)).is_multiple_of(2) {
            220
        } else {
            40
        };
        Rgba([v, v.saturating_sub(20), v.saturating_sub(40), 255])
    });
    write_png(&tex_path, &hd);
    let orig_meta = std::fs::metadata(&tex_path).expect("source png metadata");
    let orig_len = orig_meta.len() as usize;
    let orig_mtime = orig_meta.modified().expect("source png mtime");
    let vfs = Arc::new(empty_vfs(&dir));

    let mut cold_images = Assets::<Image>::default();
    let mut cold = TextureCache::default();
    cold.sync_vfs(&vfs);
    let expected_cache = dir.join("cache/textures");
    assert_eq!(cold.disk_cache_dir(), Some(expected_cache.as_path()));
    cold.configure_visual_lab(true, None);
    cold.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 256, false);

    let (cold_d, transient) =
        cold.load_diffuse(&vfs, &mut cold_images, "textures/test/cached_metal", false);
    let rgba = transient.expect("cold decode returns transient rgba");
    let pyramid = crate::render::material::MultiscaleLuma::from_diffuse_capped(
        &rgba,
        cold.procedural_pbr_max_dim(),
    );
    let cold_n = cold
        .load_or_generate_normal(
            &vfs,
            &mut cold_images,
            "textures/test/cached_metal",
            Some(&pyramid),
            MaterialClass::BareMetal,
            true,
        )
        .expect("cold normal");
    let (cold_r, cold_has_m) = cold
        .load_or_generate_roughness(
            &vfs,
            &mut cold_images,
            "textures/test/cached_metal",
            Some(&pyramid),
            0.30,
            0.9,
            MaterialClass::BareMetal,
        )
        .expect("cold orm");
    let cold_h = cold
        .load_or_generate_height(
            &vfs,
            &mut cold_images,
            "textures/test/cached_metal",
            Some(&pyramid),
        )
        .expect("cold height");

    // Persisted streamed diffuse tail uses zero extra RAM (`DiskCached`) and rebuilds cleanly.
    let cold_pending = cold.take_pending_stream_entries();
    assert_eq!(cold_pending.len(), 1);
    let tail = cold_pending[0].demoted_tail.as_ref().expect("disk tail");
    assert_eq!(tail.memory_bytes(), 0);
    assert!(tail.shared_bytes().is_none());
    let tail_img = tail
        .to_bevy_image(cold.quality().sampler_descriptor(false, true))
        .expect("demoted image from disk cache");
    assert_eq!(tail_img.data, cold_images.get(&cold_d).unwrap().data);

    // Overwrite the source PNG with invalid bytes while preserving length and mtime so the
    // loose-file source fingerprint stays identical, yet any warm-cache miss cannot re-decode.
    {
        use std::io::Write as _;
        let mut f = std::fs::File::create(&tex_path).expect("overwrite source png");
        f.write_all(&vec![0xFFu8; orig_len])
            .expect("write invalid png bytes");
        f.set_modified(orig_mtime).expect("restore source mtime");
    }

    let mut warm_images = Assets::<Image>::default();
    let mut warm = TextureCache::default();
    warm.sync_vfs(&vfs);
    warm.configure_visual_lab(true, None);
    warm.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 256, false);
    assert!(!warm.pbr_maps_missing(
        "textures/test/cached_metal",
        0.30,
        0.9,
        MaterialClass::BareMetal,
        true,
    ));

    let (warm_d, warm_transient) =
        warm.load_diffuse(&vfs, &mut warm_images, "textures/test/cached_metal", false);
    assert!(warm_transient.is_none());
    let warm_n = warm
        .load_or_generate_normal(
            &vfs,
            &mut warm_images,
            "textures/test/cached_metal",
            None,
            MaterialClass::BareMetal,
            true,
        )
        .expect("warm normal from disk cache");
    let (warm_r, warm_has_m) = warm
        .load_or_generate_roughness(
            &vfs,
            &mut warm_images,
            "textures/test/cached_metal",
            None,
            0.30,
            0.9,
            MaterialClass::BareMetal,
        )
        .expect("warm orm from disk cache");
    let warm_h = warm
        .load_or_generate_height(&vfs, &mut warm_images, "textures/test/cached_metal", None)
        .expect("warm height from disk cache");
    assert_eq!(warm_has_m, cold_has_m);

    for (cold_handle, warm_handle) in [
        (&cold_d, &warm_d),
        (&cold_n, &warm_n),
        (&cold_r, &warm_r),
        (&cold_h, &warm_h),
    ] {
        let a = cold_images.get(cold_handle).expect("cold image");
        let b = warm_images.get(warm_handle).expect("warm image");
        assert_eq!(a.texture_descriptor.size, b.texture_descriptor.size);
        assert_eq!(
            a.texture_descriptor.mip_level_count,
            b.texture_descriptor.mip_level_count
        );
        assert_eq!(a.texture_descriptor.format, b.texture_descriptor.format);
        assert_eq!(a.data, b.data);
    }

    // Changing mip filter invalidates the disk cache key cleanly.
    warm.configure_mip_and_streaming(MipFilterMode::ClassicBox, true, 256, false);
    assert!(warm.pbr_maps_missing(
        "textures/test/cached_metal",
        0.30,
        0.9,
        MaterialClass::BareMetal,
        true,
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn streamed_tail_shares_single_arc_without_disk_cache() {
    let dir = temp_dir("shared_tail");
    let tex_path = dir.join("etmain/textures/test/hd_shared.png");
    let hd = RgbaImage::from_pixel(1024, 1024, Rgba([180, 120, 60, 255]));
    write_png(&tex_path, &hd);
    let vfs = empty_vfs(&dir);
    let mut images = Assets::<Image>::default();
    let mut cache = TextureCache::default();
    cache.set_disk_cache_dir(None);
    cache.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 256, false);

    let _ = cache.load_diffuse(&vfs, &mut images, "textures/test/hd_shared", false);
    let _ = cache.load_diffuse(&vfs, &mut images, "textures/test/hd_shared", false);

    let pending = cache.take_pending_stream_entries();
    assert_eq!(pending.len(), 2);
    let tail0 = pending[0].demoted_tail.as_ref().expect("tail0");
    let tail1 = pending[1].demoted_tail.as_ref().expect("tail1");
    assert!(tail0.memory_bytes() > 0);
    assert!(Arc::ptr_eq(
        tail0.shared_bytes().expect("shared0"),
        tail1.shared_bytes().expect("shared1"),
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn non_dds_textures_read_vfs_once_and_missing_paths_short_circuit_before_probing() {
    let dir = temp_dir("single_read_non_dds");
    let brick = RgbaImage::from_pixel(16, 16, Rgba([180, 90, 70, 255]));
    let brick_n = RgbaImage::from_pixel(16, 16, Rgba([128, 128, 255, 255]));
    write_png(&dir.join("etmain/textures/test/brick.png"), &brick);
    write_png(&dir.join("etmain/textures/test/brick_n.png"), &brick_n);
    std::fs::write(
        dir.join("etmain/textures/test/bc_wall.dds"),
        make_bc_dds(64, 64, 3, 99),
    )
    .expect("write bc7 dds");

    let vfs = empty_vfs(&dir);
    let mut images = Assets::<Image>::default();
    let mut cache = TextureCache::default();
    cache.set_disk_cache_dir(None);
    // Enable BC compression so the `.dds` check is active for every load.
    cache.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, false, 256, true);

    // 1. Non-DDS diffuse texture reads VFS exactly once (no probe + re-read).
    let (brick_handle, transient) =
        cache.load_diffuse(&vfs, &mut images, "textures/test/brick", false);
    assert!(transient.is_some());
    let brick_img = images.get(&brick_handle).unwrap();
    assert_eq!(brick_img.texture_descriptor.size.width, 16);
    assert_eq!(cache.vfs_texture_reads, 1);

    // 2. Non-DDS VFS `_n` normal override also reads VFS exactly once.
    let normal_handle = cache.load_or_generate_normal(
        &vfs,
        &mut images,
        "textures/test/brick",
        None,
        MaterialClass::RoughStone,
        false,
    );
    assert!(normal_handle.is_some());
    assert_eq!(cache.vfs_texture_reads, 2);

    // 3. Missing texture probes VFS once and records canonical key in `missing_paths`.
    let (miss1, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/absent.tga", false);
    assert_eq!(Some(&miss1), cache.missing_fallback.as_ref());
    assert!(cache.missing_paths.contains("textures/test/absent"));
    assert_eq!(cache.vfs_texture_reads, 3);

    // 4. Subsequent misses with distinct `(clamped, flags)` keys (so `self.diffuse` misses)
    // and varied extension/casing hit `missing_paths` BEFORE probing VFS (0 extra VFS reads).
    let (miss2, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/absent.tga", true);
    let no_picmip = TextureLoadFlags {
        allow_picmip: false,
        mipmaps: true,
    };
    let (miss3, _) = cache.load_diffuse_with_streaming(
        &vfs,
        &mut images,
        "TEXTURES\\TEST\\ABSENT.PNG",
        true,
        no_picmip,
        true,
    );
    let no_mips = TextureLoadFlags {
        allow_picmip: true,
        mipmaps: false,
    };
    let miss4 =
        cache.load_diffuse_if_present(&vfs, &mut images, "textures/test/absent", false, no_mips);
    assert_eq!(Some(&miss2), cache.missing_fallback.as_ref());
    assert_eq!(Some(&miss3), cache.missing_fallback.as_ref());
    assert!(miss4.is_none());
    assert_eq!(cache.vfs_texture_reads, 3);

    // 5. BC7 `.dds` still takes the compressed pass-through in one VFS read.
    let (dds_handle, dds_transient) =
        cache.load_diffuse(&vfs, &mut images, "textures/test/bc_wall", false);
    assert!(dds_transient.is_none());
    assert_eq!(
        images.get(&dds_handle).unwrap().texture_descriptor.format,
        TextureFormat::Bc7RgbaUnormSrgb
    );
    assert_eq!(cache.vfs_texture_reads, 4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn texture_cache_retains_entries_across_rescoped_vfs_and_clears_on_layer_change() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let dir = temp_dir("rescope_retain");
    let etmain = dir.join("etmain");
    std::fs::create_dir_all(&etmain).unwrap();
    let png = {
        let img = RgbaImage::from_pixel(8, 8, Rgba([180, 120, 60, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        cursor.into_inner()
    };
    let write_pk3 = |name: &str, entries: &[(&str, &[u8])]| {
        let file = std::fs::File::create(etmain.join(name)).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(entry, bytes) in entries {
            writer.start_file(entry, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    };
    write_pk3(
        "pak0.pk3",
        &[
            ("maps/oasis.bsp", b"oasis"),
            ("maps/goldrush.bsp", b"goldrush"),
            ("textures/test/brick.png", &png),
        ],
    );
    write_pk3(
        "custom_map.pk3",
        &[
            ("maps/custom.bsp", b"custom"),
            ("textures/test/custom.png", &png),
        ],
    );

    let base = Vfs::mount(VfsConfig::new(&dir, "", "etmain")).unwrap();
    let mut oasis = base.rescoped();
    oasis.set_local_map_scope(Some("oasis"));
    let vfs_oasis = Arc::new(oasis);

    let mut goldrush = base.rescoped();
    goldrush.set_local_map_scope(Some("goldrush"));
    let vfs_goldrush = Arc::new(goldrush);

    let mut custom = base.rescoped();
    custom.set_local_map_scope(Some("custom"));
    let vfs_custom = Arc::new(custom);

    let mut cache = TextureCache::default();
    cache.set_disk_cache_dir(None);
    let mut images = Assets::<Image>::default();
    cache.sync_vfs(&vfs_oasis);
    let (h1, _) = cache.load_diffuse(&vfs_oasis, &mut images, "textures/test/brick", false);
    assert_eq!(cache.vfs_texture_reads, 1);

    // Rescoped VFS with identical active layers retains cached diffuse handle.
    cache.sync_vfs(&vfs_goldrush);
    assert!(!cache.is_empty());
    let (h2, _) = cache.load_diffuse(&vfs_goldrush, &mut images, "textures/test/brick", false);
    assert_eq!(h1, h2);
    assert_eq!(cache.vfs_texture_reads, 1);

    // Changing active layers (custom_map.pk3 activated) clears cache cleanly.
    cache.sync_vfs(&vfs_custom);
    assert!(cache.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn disk_cache_key_respects_layer_precedence_for_webp_override_of_stock_jpg() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let dir = temp_dir("webp_override_disk_cache");
    let etmain = dir.join("etmain");
    std::fs::create_dir_all(&etmain).unwrap();

    let jpg_bytes = {
        let img = image::RgbImage::from_pixel(16, 16, image::Rgb([40, 40, 200]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, ImageFormat::Jpeg).unwrap();
        cursor.into_inner()
    };
    let webp_bytes = {
        let img = RgbaImage::from_pixel(32, 32, Rgba([220, 60, 40, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, ImageFormat::WebP).unwrap();
        cursor.into_inner()
    };

    let write_pk3 = |path: &std::path::Path, entries: &[(&str, &[u8])]| {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let file = std::fs::File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(entry, bytes) in entries {
            writer.start_file(entry, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    };

    write_pk3(
        &etmain.join("pak0.pk3"),
        &[("textures/broken_castle/wall_c03d.jpg", &jpg_bytes)],
    );

    // First run without the HD pack populates the persistent `.etx` disk cache from `pak0.pk3`.
    let stock_vfs = Arc::new(Vfs::mount(VfsConfig::new(&dir, &dir, "etmain")).unwrap());
    let mut stock_images = Assets::<Image>::default();
    let mut stock_cache = TextureCache::default();
    stock_cache.sync_vfs(&stock_vfs);
    stock_cache.configure_mip_and_streaming(MipFilterMode::ClassicBox, false, 256, false);
    let (stock_h, _) = stock_cache.load_diffuse(
        &stock_vfs,
        &mut stock_images,
        "textures/broken_castle/wall_c03d",
        false,
    );
    assert_eq!(stock_images.get(&stock_h).unwrap().width(), 16);

    // Mount a higher-precedence `.webp` override pack; disk cache MUST miss the stale `.jpg`
    // entry and decode the 32x32 `.webp` override instead.
    let hd_pak = dir.join("etgold-hd/z_etgold_hd_v1.pk3");
    write_pk3(
        &hd_pak,
        &[("textures/broken_castle/wall_c03d.webp", &webp_bytes)],
    );
    let hd_vfs = Arc::new(
        Vfs::mount_with_home_etmain_paks(
            VfsConfig::new(&dir, &dir, "etmain"),
            std::slice::from_ref(&hd_pak),
        )
        .unwrap(),
    );
    let mut hd_images = Assets::<Image>::default();
    let mut hd_cache = TextureCache::default();
    hd_cache.sync_vfs(&hd_vfs);
    hd_cache.configure_mip_and_streaming(MipFilterMode::ClassicBox, false, 256, false);
    let (hd_h, _) = hd_cache.load_diffuse(
        &hd_vfs,
        &mut hd_images,
        "textures/broken_castle/wall_c03d",
        false,
    );
    assert_eq!(hd_images.get(&hd_h).unwrap().width(), 32);

    let _ = std::fs::remove_dir_all(&dir);
}
