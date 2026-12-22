//! Terrain and water texture decoding, off-thread material preparation, CPU splat compositing,
//! and GPU splat material resolution for ETGold World (`.egw`) maps.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest, EgwMaterialRef};
use etgold_shader::normalize_shader_name;
use sha2::{Digest, Sha256};

use super::terrain_mesh::{TerrainTileStyle, default_tile_uv_repeat};
use super::{stock, terrain_material, terrain_quadtree};
use crate::render::bsp_loader::{
    decode_rgba, decode_rgba_from_vfs, fingerprint_vfs_texture, load_worker_threads,
    read_vfs_texture_bytes,
};
use crate::render::image_quality::{
    CachedTextureKind, MAX_TEXTURE_DIM, MipFilterMode, TextureDiskCacheKey, TextureQuality,
    apply_picmip, build_normal_texture_image_from_raw, build_orm_texture_image_from_raw,
    build_texture_image_from_raw, compress_normal_mip_image_bc5, compress_orm_mip_image_bc1,
    compress_rgba8_mip_image_bcn, load_cached_texture, parse_compressed_dds,
    save_cached_texture_slice, texture_disk_cache_dir,
};

/// Maximum dimension of per-layer `.egw` terrain PBR normal / ORM maps (`1024px` BC5 / BC1 is
/// 682 KiB / 341 KiB vs 21.3 MiB for 2048px uncompressed RGBA8, while staying sharper than 4
/// texels per Quake unit on terrain tiles).
const MAX_EGW_TERRAIN_PBR_DIM: u32 = 1024;

/// Mipped and compressed on the map worker. CPU splat compositing still needs diffuse RGBA.
pub(super) struct PreparedTerrainMaterial {
    pub(super) diffuse_rgba: Option<image::RgbaImage>,
    quality: TextureQuality,
    gpu_terrain: bool,
    resolved_with_shaders: bool,
    diffuse: Option<Image>,
    normal: Option<Image>,
    orm: Option<Image>,
}

/// Decoded and uploaded textures for one terrain material reference.
pub(super) struct LoadedEgwMaterial {
    pub(super) diffuse_rgba: Option<image::RgbaImage>,
    pub(super) diffuse_tex: Option<Handle<Image>>,
    pub(super) normal_tex: Option<Handle<Image>>,
    pub(super) orm_tex: Option<Handle<Image>>,
    /// World units per texture repeat on terrain ([`EgwMaterialRef::uv_world_size`]); `None`
    /// uses [`default_tile_uv_repeat`].
    pub(super) uv_world_size: Option<f32>,
}

/// Sanitised [`EgwMaterialRef::uv_world_size`]: out-of-range values (only possible when a
/// manifest skipped validation) are clamped with a warning, non-finite ones are dropped.
fn material_uv_world_size(mat_ref: &EgwMaterialRef) -> Option<f32> {
    use etgold_bsp::egw::{MAX_EGW_MATERIAL_UV_WORLD_SIZE, MIN_EGW_MATERIAL_UV_WORLD_SIZE};
    let size = mat_ref.uv_world_size?;
    if !size.is_finite() {
        tracing::warn!(
            material = %mat_ref.name,
            "ignoring non-finite .egw material uv_world_size"
        );
        return None;
    }
    let clamped = size.clamp(
        MIN_EGW_MATERIAL_UV_WORLD_SIZE,
        MAX_EGW_MATERIAL_UV_WORLD_SIZE,
    );
    if clamped != size {
        tracing::warn!(
            material = %mat_ref.name,
            size,
            clamped,
            "clamping out-of-range .egw material uv_world_size"
        );
    }
    Some(clamped)
}

/// Material bound to an `.egw` terrain tile.
pub(super) enum TileMaterial {
    /// Plain PBR: procedural detail, a tiled layer texture, or the CPU-baked splat albedo.
    Standard(Handle<StandardMaterial>),
    /// GPU splat-blended layer textures ([`terrain_material::EgwTerrainMaterial`]).
    Splat(Handle<terrain_material::EgwTerrainMaterial>),
}

/// GPU splat material inputs, present when [`terrain_material::EgwTerrainMaterialPlugin`] is
/// installed and [`terrain_material::gpu_terrain_enabled`] allows it.
pub(super) struct TerrainGpuContext<'a> {
    pub(super) materials: &'a mut Assets<terrain_material::EgwTerrainMaterial>,
    /// 1×1 white repeating texture bound for splat channels without a layer texture.
    pub(super) white: Handle<Image>,
    /// 1×1 repeating flat normal fallback for layers without a `_n` normal map.
    pub(super) flat_normal: Handle<Image>,
    /// 1×1 repeating default ORM fallback for layers without `_r` / `_orm` sidecars.
    pub(super) default_orm: Handle<Image>,
    /// Whether per-layer normal and ORM maps are active on the current hardware tier / preset.
    pub(super) pbr_maps: bool,
    /// Coarse anti-tiling blend weight (`0.0` in Classic mode for single-tap layer sampling).
    pub(super) coarse_mix: f32,
}

pub(in crate::render) fn load_egw_rgba_image(
    vfs: &etgold_vfs::Vfs,
    path: &str,
) -> Option<image::RgbaImage> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(bytes) = vfs.read_bytes(trimmed)
        && let Some(rgba) = decode_rgba(&bytes, trimmed)
    {
        return Some(rgba);
    }
    decode_rgba_from_vfs(vfs, trimmed)
}

fn cap_dim_skips(width: u32, height: u32, max_dim: u32) -> u32 {
    let mut w = width;
    let mut h = height;
    let mut skips = 0u32;
    while w.max(h) > max_dim && w > 1 && h > 1 {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        skips += 1;
    }
    skips
}

fn finish_egw_image(mut img: Image, repeat: bool, quality: TextureQuality) -> Image {
    let has_mips = img.texture_descriptor.mip_level_count > 1;
    img.asset_usage = RenderAssetUsages::RENDER_WORLD;
    img.sampler = ImageSampler::Descriptor(quality.sampler_descriptor(!repeat, has_mips));
    img
}

pub(super) fn build_egw_image(
    rgba: image::RgbaImage,
    format: TextureFormat,
    repeat: bool,
) -> Image {
    let width = rgba.width();
    let height = rgba.height();
    let raw = rgba.into_raw();
    build_egw_image_raw(width, height, raw, format, repeat)
}

pub(super) fn build_egw_image_raw(
    width: u32,
    height: u32,
    raw: Vec<u8>,
    format: TextureFormat,
    repeat: bool,
) -> Image {
    let has_alpha = format == TextureFormat::Rgba8UnormSrgb
        && raw.as_chunks::<4>().0.iter().any(|px| px[3] < 255);
    let mut img = build_texture_image_from_raw(width, height, raw, format, true);
    if format == TextureFormat::Rgba8UnormSrgb {
        img = compress_rgba8_mip_image_bcn(img, has_alpha);
    }
    finish_egw_image(img, repeat, TextureQuality::default())
}

/// Builds a BCn-compressed sRGB diffuse image for `.egw` terrain/water honoring `quality`.
pub(super) fn build_egw_diffuse_image(
    rgba: image::RgbaImage,
    repeat: bool,
    quality: TextureQuality,
) -> Image {
    let rgba = apply_picmip(rgba, quality.picmip);
    let width = rgba.width();
    let height = rgba.height();
    let raw = rgba.into_raw();
    let has_alpha = raw.as_chunks::<4>().0.iter().any(|px| px[3] < 255);
    let img = build_texture_image_from_raw(width, height, raw, TextureFormat::Rgba8UnormSrgb, true);
    let img = compress_rgba8_mip_image_bcn(img, has_alpha);
    finish_egw_image(img, repeat, quality)
}

/// Builds a BC5-compressed tangent-space normal map with renormalized mipmaps for `.egw` surfaces
/// (4× lower VRAM and GPU memory bandwidth than uncompressed `Rgba8Unorm`).
pub(super) fn build_egw_normal_image(
    rgba: image::RgbaImage,
    repeat: bool,
    quality: TextureQuality,
    max_dim: u32,
) -> Image {
    let skips = quality
        .picmip
        .saturating_add(cap_dim_skips(rgba.width(), rgba.height(), max_dim));
    let rgba = apply_picmip(rgba, skips);
    let (width, height) = rgba.dimensions();
    let (img, _) = build_normal_texture_image_from_raw(width, height, rgba.into_raw(), true);
    let img = compress_normal_mip_image_bc5(img);
    finish_egw_image(img, repeat, quality)
}

/// Builds a BC1-compressed packed ORM (`R = AO`, `G = roughness`) image for `.egw` surfaces
/// (8× lower VRAM and GPU memory bandwidth than uncompressed `Rgba8Unorm`).
pub(super) fn build_egw_orm_image(
    rgba: image::RgbaImage,
    repeat: bool,
    quality: TextureQuality,
    max_dim: u32,
) -> Image {
    let skips = quality
        .picmip
        .saturating_add(cap_dim_skips(rgba.width(), rgba.height(), max_dim));
    let rgba = apply_picmip(rgba, skips);
    let (width, height) = rgba.dimensions();
    let img = build_orm_texture_image_from_raw(width, height, rgba.into_raw(), true, None);
    let img = compress_orm_mip_image_bc1(img);
    finish_egw_image(img, repeat, quality)
}

/// Direct GPU-compressed `.dds` pass-through for `.egw` terrain/water textures when an HD pack
/// ships pre-compressed BCn `.dds` assets, avoiding CPU decode + re-encode.
fn load_egw_dds_image(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    srgb: bool,
    repeat: bool,
    quality: TextureQuality,
    max_dim: u32,
) -> Option<Image> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (resolved, bytes) = read_vfs_texture_bytes(vfs, trimmed)?;
    if !resolved.to_ascii_lowercase().ends_with(".dds") {
        return None;
    }
    let dds = parse_compressed_dds(&bytes, srgb, MAX_TEXTURE_DIM)?;
    let dim_skips = cap_dim_skips(dds.width, dds.height, max_dim);
    let total_skip = quality.picmip.saturating_add(dim_skips);
    let has_mips = dds.mip_level_count.saturating_sub(total_skip) > 1;
    let sampler = quality.sampler_descriptor(!repeat, has_mips);
    dds.to_bevy_image(total_skip, sampler, RenderAssetUsages::RENDER_WORLD)
}

fn load_egw_sidecar_dds(
    vfs: &etgold_vfs::Vfs,
    base_paths: &[&str],
    suffix: &str,
    quality: TextureQuality,
    max_dim: u32,
) -> Option<Image> {
    for &base in base_paths {
        if let Some(first) = terrain_material::derive_sidecar_candidates(base, suffix).first()
            && let Some(img) = load_egw_dds_image(vfs, first, false, true, quality, max_dim)
        {
            return Some(img);
        }
    }
    None
}

fn load_egw_sidecar_rgba(
    vfs: &etgold_vfs::Vfs,
    base_paths: &[&str],
    suffix: &str,
) -> Option<image::RgbaImage> {
    for &base in base_paths {
        for candidate in terrain_material::derive_sidecar_candidates(base, suffix) {
            if let Some(rgba) = load_egw_rgba_image(vfs, &candidate) {
                return Some(rgba);
            }
        }
    }
    None
}

fn is_standalone_roughness_path(path: &str) -> bool {
    let normalized = path.trim().replace('\\', "/");
    let file = normalized.rsplit('/').next().unwrap_or(&normalized);
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let bytes = stem.as_bytes();
    bytes.len() >= 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"_r")
}

fn egw_terrain_cache_key(
    slot: &str,
    entry_stem: &str,
    source_checksum: u64,
    kind: CachedTextureKind,
    mip_filter: MipFilterMode,
    quality: TextureQuality,
    max_dim: u32,
) -> TextureDiskCacheKey {
    TextureDiskCacheKey {
        source_checksum,
        entry_path: format!("egw_terrain/{slot}/{}", normalize_shader_name(entry_stem)),
        kind,
        picmip: quality.picmip,
        mip_filter,
        mipmaps: true,
        clamped: false,
        base_dim: 0,
        target_skip: 0,
        supports_bc: true,
        pbr_params_hash: u64::from(max_dim),
    }
}

fn load_cached_egw_terrain_image(
    cache_dir: Option<&Path>,
    key: Option<&TextureDiskCacheKey>,
    quality: TextureQuality,
) -> Option<Image> {
    let cached = load_cached_texture(cache_dir?, key?)?;
    let sampler = quality.sampler_descriptor(false, cached.mip_level_count > 1);
    Some(cached.into_bevy_image(sampler))
}

fn persist_egw_terrain_image(
    cache_dir: Option<&Path>,
    key: Option<&TextureDiskCacheKey>,
    image: &Image,
) {
    let (Some(cache_dir), Some(key), Some(data)) = (cache_dir, key, image.data.as_deref()) else {
        return;
    };
    let w = image.texture_descriptor.size.width;
    let h = image.texture_descriptor.size.height;
    let mips = image.texture_descriptor.mip_level_count;
    if let Err(err) = save_cached_texture_slice(
        cache_dir,
        key,
        image.texture_descriptor.format,
        w,
        h,
        mips,
        w,
        h,
        0,
        0,
        data,
    ) {
        tracing::debug!(
            texture = %key.entry_path,
            %err,
            "failed to persist .egw terrain texture disk cache"
        );
    }
}

fn fingerprint_sidecar_candidates(
    vfs: &etgold_vfs::Vfs,
    base_paths: &[&str],
    suffix: &str,
) -> Option<(String, u64)> {
    for &base in base_paths {
        for candidate in terrain_material::derive_sidecar_candidates(base, suffix) {
            if let Some(fp) = fingerprint_vfs_texture(vfs, &candidate) {
                return Some((candidate, fp));
            }
        }
    }
    None
}

fn combine_orm_source_fingerprints(
    orm_fp: Option<(&str, u64)>,
    rough_fp: Option<(&str, u64)>,
) -> Option<u64> {
    if orm_fp.is_none() && rough_fp.is_none() {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(b"ETGORM01");
    if let Some((path, fp)) = orm_fp {
        hasher.update([1u8]);
        hasher.update(fp.to_le_bytes());
        hasher.update(normalize_shader_name(path).as_bytes());
    } else {
        hasher.update([0u8]);
    }
    if let Some((path, fp)) = rough_fp {
        hasher.update([1u8]);
        hasher.update(fp.to_le_bytes());
        hasher.update(normalize_shader_name(path).as_bytes());
    } else {
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    Some(
        u64::from_le_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]) | 1,
    )
}

fn prepare_terrain_material(
    vfs: &etgold_vfs::Vfs,
    shaders: Option<&etgold_shader::ShaderLibrary>,
    mat_ref: &EgwMaterialRef,
    quality: TextureQuality,
    gpu_terrain: bool,
) -> (String, PreparedTerrainMaterial) {
    let cache_dir = texture_disk_cache_dir(&vfs.config().home_path);
    let shader_img = shaders.and_then(|lib| stock::shader_image_path(lib, &mat_ref.fallback_path));
    let diffuse_src = fingerprint_vfs_texture(vfs, &mat_ref.fallback_path)
        .map(|fp| (mat_ref.fallback_path.as_str(), fp))
        .or_else(|| {
            let path = shader_img.as_deref()?;
            fingerprint_vfs_texture(vfs, path).map(|fp| (path, fp))
        });
    let diffuse_cache_key = cache_dir.as_ref().and_then(|_| {
        diffuse_src.map(|(path, fp)| {
            egw_terrain_cache_key(
                "diffuse",
                path,
                fp,
                CachedTextureKind::Diffuse,
                MipFilterMode::ClassicBox,
                quality,
                MAX_TEXTURE_DIM,
            )
        })
    });
    let cached_diffuse = gpu_terrain
        .then(|| {
            load_cached_egw_terrain_image(cache_dir.as_deref(), diffuse_cache_key.as_ref(), quality)
        })
        .flatten();
    let (diffuse_rgba, diffuse) = if let Some(cached) = cached_diffuse {
        (None, Some(cached))
    } else {
        let dds_diffuse = gpu_terrain
            .then(|| {
                load_egw_dds_image(
                    vfs,
                    &mat_ref.fallback_path,
                    true,
                    true,
                    quality,
                    MAX_TEXTURE_DIM,
                )
                .or_else(|| {
                    let path = shader_img.as_deref()?;
                    load_egw_dds_image(vfs, path, true, true, quality, MAX_TEXTURE_DIM)
                })
            })
            .flatten();
        if let Some(dds) = dds_diffuse {
            (None, Some(dds))
        } else {
            let rgba = load_egw_rgba_image(vfs, &mat_ref.fallback_path).or_else(|| {
                let path = shader_img.as_deref()?;
                load_egw_rgba_image(vfs, path)
            });
            let built = rgba
                .as_ref()
                .map(|img| build_egw_diffuse_image(img.clone(), true, quality));
            if let Some(ref img) = built {
                persist_egw_terrain_image(cache_dir.as_deref(), diffuse_cache_key.as_ref(), img);
            }
            (rgba, built)
        }
    };

    let mut sidecar_bases = Vec::with_capacity(2);
    sidecar_bases.push(mat_ref.fallback_path.as_str());
    if let Some(shader_path) = shader_img.as_deref() {
        sidecar_bases.push(shader_path);
    }

    let normal_src = mat_ref
        .normal_fallback_path
        .as_deref()
        .and_then(|p| fingerprint_vfs_texture(vfs, p).map(|fp| (p.to_owned(), fp)))
        .or_else(|| fingerprint_sidecar_candidates(vfs, &sidecar_bases, "_n"));
    let normal_cache_key = cache_dir.as_ref().and_then(|_| {
        normal_src.as_ref().map(|(path, fp)| {
            egw_terrain_cache_key(
                "normal",
                path,
                *fp,
                CachedTextureKind::Normal,
                MipFilterMode::LinearHighQuality,
                quality,
                MAX_EGW_TERRAIN_PBR_DIM,
            )
        })
    });
    let normal = if normal_src.is_none() {
        None
    } else {
        load_cached_egw_terrain_image(cache_dir.as_deref(), normal_cache_key.as_ref(), quality)
            .or_else(|| {
                mat_ref
                    .normal_fallback_path
                    .as_deref()
                    .and_then(|p| {
                        load_egw_dds_image(vfs, p, false, true, quality, MAX_EGW_TERRAIN_PBR_DIM)
                    })
                    .or_else(|| {
                        load_egw_sidecar_dds(
                            vfs,
                            &sidecar_bases,
                            "_n",
                            quality,
                            MAX_EGW_TERRAIN_PBR_DIM,
                        )
                    })
            })
            .or_else(|| {
                let built = mat_ref
                    .normal_fallback_path
                    .as_deref()
                    .and_then(|p| load_egw_rgba_image(vfs, p))
                    .or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_n"))
                    .map(|rgba| {
                        build_egw_normal_image(rgba, true, quality, MAX_EGW_TERRAIN_PBR_DIM)
                    });
                if let Some(ref img) = built {
                    persist_egw_terrain_image(cache_dir.as_deref(), normal_cache_key.as_ref(), img);
                }
                built
            })
    };

    let (explicit_orm_fp, explicit_rough_fp) = match mat_ref.orm_fallback_path.as_deref() {
        Some(p) => match fingerprint_vfs_texture(vfs, p) {
            Some(fp) if is_standalone_roughness_path(p) => (None, Some((p.to_owned(), fp))),
            Some(fp) => (Some((p.to_owned(), fp)), None),
            None => (None, None),
        },
        None => (None, None),
    };
    let orm_src_fp = explicit_orm_fp
        .or_else(|| fingerprint_sidecar_candidates(vfs, &sidecar_bases, "_orm"));
    let rough_src_fp = explicit_rough_fp
        .or_else(|| fingerprint_sidecar_candidates(vfs, &sidecar_bases, "_r"));
    let orm_checksum = combine_orm_source_fingerprints(
        orm_src_fp.as_ref().map(|(p, fp)| (p.as_str(), *fp)),
        rough_src_fp.as_ref().map(|(p, fp)| (p.as_str(), *fp)),
    );
    let orm_cache_key = cache_dir.as_ref().and_then(|_| {
        orm_checksum.map(|checksum| {
            egw_terrain_cache_key(
                "orm",
                &mat_ref.name,
                checksum,
                CachedTextureKind::Orm,
                MipFilterMode::LinearHighQuality,
                quality,
                MAX_EGW_TERRAIN_PBR_DIM,
            )
        })
    });
    let orm = if orm_checksum.is_none() {
        None
    } else {
        load_cached_egw_terrain_image(cache_dir.as_deref(), orm_cache_key.as_ref(), quality)
            .or_else(|| {
                mat_ref
                    .orm_fallback_path
                    .as_deref()
                    .filter(|p| !is_standalone_roughness_path(p))
                    .and_then(|p| {
                        load_egw_dds_image(vfs, p, false, true, quality, MAX_EGW_TERRAIN_PBR_DIM)
                    })
                    .or_else(|| {
                        load_egw_sidecar_dds(
                            vfs,
                            &sidecar_bases,
                            "_orm",
                            quality,
                            MAX_EGW_TERRAIN_PBR_DIM,
                        )
                    })
            })
            .or_else(|| {
                let (explicit_orm, explicit_rough) = match mat_ref.orm_fallback_path.as_deref() {
                    Some(path) => match load_egw_rgba_image(vfs, path) {
                        Some(img) if is_standalone_roughness_path(path) => (None, Some(img)),
                        Some(img) => (Some(img), None),
                        None => (None, None),
                    },
                    None => (None, None),
                };
                let orm_src =
                    explicit_orm.or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_orm"));
                let rough_src =
                    explicit_rough.or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_r"));
                let built = terrain_material::compose_terrain_orm_rgba(
                    orm_src.as_ref(),
                    rough_src.as_ref(),
                    terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
                )
                .map(|rgba| build_egw_orm_image(rgba, true, quality, MAX_EGW_TERRAIN_PBR_DIM));
                if let Some(ref img) = built {
                    persist_egw_terrain_image(cache_dir.as_deref(), orm_cache_key.as_ref(), img);
                }
                built
            })
    };

    (
        mat_ref.name.clone(),
        PreparedTerrainMaterial {
            diffuse_rgba,
            quality,
            gpu_terrain,
            resolved_with_shaders: shaders.is_some(),
            diffuse,
            normal,
            orm,
        },
    )
}

pub(super) fn prepare_egw_materials_off_thread(
    vfs: &etgold_vfs::Vfs,
    shaders: Option<&etgold_shader::ShaderLibrary>,
    refs: &[EgwMaterialRef],
    quality: TextureQuality,
    gpu_terrain: bool,
) -> HashMap<String, PreparedTerrainMaterial> {
    if refs.is_empty() {
        return HashMap::new();
    }
    let workers = load_worker_threads().min(refs.len());
    if workers <= 1 {
        return refs
            .iter()
            .map(|mat_ref| prepare_terrain_material(vfs, shaders, mat_ref, quality, gpu_terrain))
            .collect();
    }
    let next_idx = AtomicUsize::new(0);
    let count = refs.len();
    let run_worker = || {
        let mut local = Vec::new();
        loop {
            let idx = next_idx.fetch_add(1, Ordering::Relaxed);
            if idx >= count {
                break;
            }
            local.push(prepare_terrain_material(
                vfs,
                shaders,
                &refs[idx],
                quality,
                gpu_terrain,
            ));
        }
        local
    };
    let run_worker_ref = &run_worker;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers.saturating_sub(1));
        for _ in 1..workers {
            handles.push(scope.spawn(run_worker_ref));
        }
        let mut out = HashMap::with_capacity(count);
        for (name, mat) in run_worker_ref() {
            out.insert(name, mat);
        }
        for handle in handles {
            if let Ok(local) = handle.join() {
                for (name, mat) in local {
                    out.insert(name, mat);
                }
            }
        }
        out
    })
}

/// Build a repeatable procedural surface-grain [`Image`] so large `.egw` terrain tiles and
/// concrete cover brushes read with crisp ground-speed feedback while driving.
pub(super) fn build_egw_detail_texture(size: u32, concrete: bool) -> Image {
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 / size as f32;
            let fy = y as f32 / size as f32;
            let hash = ((x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263))
                .wrapping_mul(1_274_126_177)
                >> 24) as f32
                / 255.0;
            let wave = ((fx * std::f32::consts::TAU * 2.0).sin()
                * (fy * std::f32::consts::TAU * 2.0).cos())
                * 0.5
                + 0.5;
            let shade = if concrete {
                let seam = if x < 2 || y < 2 || (x == size / 2 && y % 4 < 3) {
                    0.82
                } else {
                    1.0
                };
                (0.84 + 0.12 * hash + 0.04 * wave) * seam
            } else {
                0.82 + 0.14 * hash + 0.06 * wave
            };
            let v = (shade.clamp(0.0, 1.0) * 255.0).round() as u8;
            data.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let mut img = Image::new(
        Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        ..ImageSamplerDescriptor::linear()
    });
    img
}

pub(super) fn load_egw_materials(
    vfs_res: &crate::render::MapVfsResource,
    refs: &[EgwMaterialRef],
    mut prepared_materials: Option<&mut HashMap<String, PreparedTerrainMaterial>>,
    images: &mut Assets<Image>,
    quality: TextureQuality,
    gpu_terrain: bool,
) -> HashMap<String, LoadedEgwMaterial> {
    let vfs = vfs_res.vfs.as_ref();
    let mut out = HashMap::with_capacity(refs.len());
    for mat_ref in refs {
        let mut pre = prepared_materials
            .as_deref_mut()
            .and_then(|map| map.remove(&mat_ref.name))
            .filter(|p| p.quality == quality);
        if pre.as_ref().is_some_and(|ready| {
            ready.resolved_with_shaders
                && (ready.gpu_terrain == gpu_terrain
                    || (!gpu_terrain && ready.diffuse_rgba.is_some()))
        }) {
            let ready = pre.take().expect("checked Some");
            if ready.diffuse.is_none()
                && ready.diffuse_rgba.is_none()
                && let Some(ktx2_path) = mat_ref.ktx2_path.as_deref()
                && vfs.exists(ktx2_path)
            {
                tracing::debug!(
                    material = %mat_ref.name,
                    ktx2 = %ktx2_path,
                    fallback = %mat_ref.fallback_path,
                    "KTX2 decoder unavailable and fallback image missing; using procedural detail"
                );
            }
            let diffuse_tex = ready.diffuse.map(|img| images.add(img));
            let normal_tex = ready.normal.map(|img| images.add(img));
            let orm_tex = ready.orm.map(|img| images.add(img));
            if diffuse_tex.is_none() && normal_tex.is_none() && orm_tex.is_none() {
                continue;
            }
            out.insert(
                mat_ref.name.clone(),
                LoadedEgwMaterial {
                    diffuse_rgba: ready.diffuse_rgba,
                    diffuse_tex,
                    normal_tex,
                    orm_tex,
                    uv_world_size: material_uv_world_size(mat_ref),
                },
            );
            continue;
        }
        let shader_img = stock::shader_image_path(&vfs_res.shaders, &mat_ref.fallback_path);
        let pre_diffuse = pre
            .as_mut()
            .filter(|p| p.gpu_terrain == gpu_terrain)
            .and_then(|p| p.diffuse.take());
        let dds_diffuse = if pre_diffuse.is_some() {
            None
        } else {
            gpu_terrain
                .then(|| {
                    load_egw_dds_image(
                        vfs,
                        &mat_ref.fallback_path,
                        true,
                        true,
                        quality,
                        MAX_TEXTURE_DIM,
                    )
                    .or_else(|| {
                        let path = shader_img.as_deref()?;
                        load_egw_dds_image(vfs, path, true, true, quality, MAX_TEXTURE_DIM)
                    })
                })
                .flatten()
        };
        let diffuse_rgba = if dds_diffuse.is_some() {
            None
        } else {
            pre.as_mut()
                .and_then(|p| p.diffuse_rgba.take())
                .or_else(|| load_egw_rgba_image(vfs, &mat_ref.fallback_path))
                .or_else(|| {
                    let path = shader_img.as_deref()?;
                    load_egw_rgba_image(vfs, path)
                })
        };
        if pre_diffuse.is_none()
            && dds_diffuse.is_none()
            && diffuse_rgba.is_none()
            && let Some(ktx2_path) = mat_ref.ktx2_path.as_deref()
            && vfs.exists(ktx2_path)
        {
            tracing::debug!(
                material = %mat_ref.name,
                ktx2 = %ktx2_path,
                fallback = %mat_ref.fallback_path,
                "KTX2 decoder unavailable and fallback image missing; using procedural detail"
            );
        }
        let diffuse_tex = pre_diffuse
            .or(dds_diffuse)
            .or_else(|| pre.as_mut().and_then(|p| p.diffuse.take()))
            .map(|img| images.add(img))
            .or_else(|| {
                diffuse_rgba
                    .clone()
                    .map(|rgba| images.add(build_egw_diffuse_image(rgba, true, quality)))
            });

        let mut sidecar_bases = Vec::with_capacity(2);
        sidecar_bases.push(mat_ref.fallback_path.as_str());
        if let Some(shader_path) = shader_img.as_deref() {
            sidecar_bases.push(shader_path);
        }

        let normal_tex = pre
            .as_mut()
            .and_then(|p| p.normal.take())
            .or_else(|| {
                mat_ref
                    .normal_fallback_path
                    .as_deref()
                    .and_then(|p| {
                        load_egw_dds_image(vfs, p, false, true, quality, MAX_EGW_TERRAIN_PBR_DIM)
                    })
                    .or_else(|| {
                        load_egw_sidecar_dds(
                            vfs,
                            &sidecar_bases,
                            "_n",
                            quality,
                            MAX_EGW_TERRAIN_PBR_DIM,
                        )
                    })
            })
            .map(|img| images.add(img))
            .or_else(|| {
                mat_ref
                    .normal_fallback_path
                    .as_deref()
                    .and_then(|p| load_egw_rgba_image(vfs, p))
                    .or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_n"))
                    .map(|rgba| {
                        images.add(build_egw_normal_image(
                            rgba,
                            true,
                            quality,
                            MAX_EGW_TERRAIN_PBR_DIM,
                        ))
                    })
            });

        let orm_tex = pre
            .as_mut()
            .and_then(|p| p.orm.take())
            .map(|img| images.add(img))
            .or_else(|| {
                let explicit_orm_dds = mat_ref
                    .orm_fallback_path
                    .as_deref()
                    .filter(|p| !is_standalone_roughness_path(p))
                    .and_then(|p| {
                        load_egw_dds_image(vfs, p, false, true, quality, MAX_EGW_TERRAIN_PBR_DIM)
                    });
                let sidecar_orm_dds = explicit_orm_dds.or_else(|| {
                    load_egw_sidecar_dds(
                        vfs,
                        &sidecar_bases,
                        "_orm",
                        quality,
                        MAX_EGW_TERRAIN_PBR_DIM,
                    )
                });
                if let Some(img) = sidecar_orm_dds {
                    return Some(images.add(img));
                }
                let (explicit_orm, explicit_rough) = match mat_ref.orm_fallback_path.as_deref() {
                    Some(path) => match load_egw_rgba_image(vfs, path) {
                        Some(img) if is_standalone_roughness_path(path) => (None, Some(img)),
                        Some(img) => (Some(img), None),
                        None => (None, None),
                    },
                    None => (None, None),
                };
                let orm_rgba =
                    explicit_orm.or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_orm"));
                let rough_rgba =
                    explicit_rough.or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_r"));
                terrain_material::compose_terrain_orm_rgba(
                    orm_rgba.as_ref(),
                    rough_rgba.as_ref(),
                    terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
                )
                .map(|rgba| {
                    images.add(build_egw_orm_image(
                        rgba,
                        true,
                        quality,
                        MAX_EGW_TERRAIN_PBR_DIM,
                    ))
                })
            });

        if diffuse_tex.is_none() && normal_tex.is_none() && orm_tex.is_none() {
            continue;
        }
        out.insert(
            mat_ref.name.clone(),
            LoadedEgwMaterial {
                diffuse_rgba,
                diffuse_tex,
                normal_tex,
                orm_tex,
                uv_world_size: material_uv_world_size(mat_ref),
            },
        );
    }
    out
}

fn sample_rgba_tiled(img: &image::RgbaImage, u: f32, v: f32) -> [f32; 3] {
    let w = img.width().max(1);
    let h = img.height().max(1);
    let tx = (u.rem_euclid(1.0) * w as f32) as u32 % w;
    let ty = (v.rem_euclid(1.0) * h as f32) as u32 % h;
    let px = img.get_pixel(tx, ty).0;
    [
        f32::from(px[0]) / 255.0,
        f32::from(px[1]) / 255.0,
        f32::from(px[2]) / 255.0,
    ]
}

/// Biome tints (sRGB: dirt, grass, rock, sand) standing in for splat channels without a layer
/// texture.
const EGW_BIOME_TINTS: [[f32; 3]; 4] = [
    [0.52, 0.43, 0.31],
    [0.36, 0.48, 0.25],
    [0.46, 0.45, 0.43],
    [0.62, 0.56, 0.42],
];

/// Bilinearly filtered splat weights at tile UV `(u, v)` (`0..=1`, row 0 = tile minimum Y).
fn sample_splat_bilinear(splat: &image::RgbaImage, u: f32, v: f32) -> [f32; 4] {
    let sw = splat.width().max(1);
    let sh = splat.height().max(1);
    let fx = (u * sw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
    let fy = (v * sh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
    let (x0, y0) = (fx.floor() as u32, fy.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let px = |x: u32, y: u32| splat.get_pixel(x, y).0;
    let (p00, p10, p01, p11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
    std::array::from_fn(|c| {
        let top = f32::from(p00[c]) * (1.0 - tx) + f32::from(p10[c]) * tx;
        let bottom = f32::from(p01[c]) * (1.0 - tx) + f32::from(p11[c]) * tx;
        (top * (1.0 - ty) + bottom * ty) / 255.0
    })
}

/// CPU fallback: bake one albedo per tile (up to `max_dim`²) blending the splat channels' layer
/// textures (`None` channels use [`EGW_BIOME_TINTS`]), channel `i` tiled `layer_repeats[i]` times
/// across the tile.
fn composite_splat_albedo(
    splat: &image::RgbaImage,
    layers: &[Option<&image::RgbaImage>],
    layer_repeats: [f32; 4],
    max_dim: u32,
) -> image::RgbaImage {
    let max_dim = max_dim.max(64);
    let out_w = splat.width().clamp(64, max_dim);
    let out_h = splat.height().clamp(64, max_dim);
    let mut out = image::RgbaImage::new(out_w, out_h);
    let layer_count = layers.len().clamp(1, 4);
    let channel_rgb = |i: usize, u: f32, v: f32| -> [f32; 3] {
        match layers.get(i).copied().flatten() {
            Some(layer) => {
                let repeat = layer_repeats[i.min(3)];
                sample_rgba_tiled(layer, u * repeat, v * repeat)
            }
            None => EGW_BIOME_TINTS[i.min(3)],
        }
    };

    for oy in 0..out_h {
        let v = (oy as f32 + 0.5) / out_h as f32;
        for ox in 0..out_w {
            let u = (ox as f32 + 0.5) / out_w as f32;
            let raw_weights = sample_splat_bilinear(splat, u, v);
            let sum: f32 = raw_weights[..layer_count].iter().sum();
            let mut rgb = [0.0_f32; 3];
            if sum > 1e-4 {
                for (i, &w) in raw_weights[..layer_count].iter().enumerate() {
                    if w <= 0.0 {
                        continue;
                    }
                    let weight = w / sum;
                    let sample = channel_rgb(i, u, v);
                    rgb[0] += sample[0] * weight;
                    rgb[1] += sample[1] * weight;
                    rgb[2] += sample[2] * weight;
                }
            } else {
                rgb = channel_rgb(0, u, v);
            }
            out.put_pixel(
                ox,
                oy,
                image::Rgba([
                    (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    255,
                ]),
            );
        }
    }
    out
}

fn composite_splat_detail(splat: &image::RgbaImage) -> image::RgbaImage {
    let sw = splat.width().max(1);
    let sh = splat.height().max(1);
    let out_w = sw.clamp(64, 256);
    let out_h = sh.clamp(64, 256);
    let mut out = image::RgbaImage::new(out_w, out_h);

    for oy in 0..out_h {
        let sy = (oy * sh / out_h).min(sh - 1);
        for ox in 0..out_w {
            let sx = (ox * sw / out_w).min(sw - 1);
            let mask = splat.get_pixel(sx, sy).0;
            let weights = [
                f32::from(mask[0]) / 255.0,
                f32::from(mask[1]) / 255.0,
                f32::from(mask[2]) / 255.0,
                f32::from(mask[3]) / 255.0,
            ];
            let sum: f32 = weights.iter().sum();
            let mut rgb = [0.0_f32; 3];
            if sum > 1e-4 {
                for (w, tint) in weights.iter().zip(EGW_BIOME_TINTS.iter()) {
                    let nw = *w / sum;
                    rgb[0] += tint[0] * nw;
                    rgb[1] += tint[1] * nw;
                    rgb[2] += tint[2] * nw;
                }
            } else {
                rgb = EGW_BIOME_TINTS[0];
            }
            out.put_pixel(
                ox,
                oy,
                image::Rgba([
                    (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    255,
                ]),
            );
        }
    }
    out
}

/// Resolve the material of `tile`: the GPU splat material when available (splat map + at least
/// one layer texture), else a CPU-baked splat albedo (up to `bake_max_dim`²), else the first
/// layer texture tiled, else the procedural default. Splat channel `i` maps to
/// `tile.material_layers[i]` (or `manifest.materials[i]` when the tile lists none), keeping its
/// channel even when another layer failed to load.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_tile_material(
    tile: &EgwHeightfieldTile,
    tile_data: &EgwHeightfieldTileData,
    world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
    manifest: &EgwManifest,
    vfs: Option<&etgold_vfs::Vfs>,
    preloaded_splat: Option<&image::RgbaImage>,
    preloaded_height_data: Option<Image>,
    loaded_materials: &HashMap<String, LoadedEgwMaterial>,
    default_mat: &Handle<StandardMaterial>,
    terrain_detail: &Handle<Image>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    gpu: Option<&mut TerrainGpuContext<'_>>,
    bake_max_dim: u32,
    quadtree_split_scale: f32,
    has_cutout: bool,
) -> (TileMaterial, TerrainTileStyle) {
    let default_repeat = default_tile_uv_repeat(tile);

    let channel_layers: Vec<Option<&LoadedEgwMaterial>> = if tile.material_layers.is_empty() {
        manifest
            .materials
            .iter()
            .map(|m| loaded_materials.get(&m.name))
            .collect()
    } else {
        tile.material_layers
            .iter()
            .map(|name| loaded_materials.get(name))
            .collect()
    };
    // World units per texture repeat of each splat channel: the material's own
    // `uv_world_size`, else the tile default.
    let default_units = tile.tile_size / default_repeat;
    let default_units = if default_units.is_finite() && default_units > 1.0 {
        default_units
    } else {
        384.0
    };
    let layer_units: [f32; 4] = std::array::from_fn(|i| {
        channel_layers
            .get(i)
            .copied()
            .flatten()
            .and_then(|m| m.uv_world_size)
            .unwrap_or(default_units)
    });
    let layer_repeats: [f32; 4] = std::array::from_fn(|i| {
        let repeat = tile.tile_size / layer_units[i];
        if repeat.is_finite() && repeat > 0.0 {
            repeat
        } else {
            default_repeat
        }
    });

    let owned_splat = if preloaded_splat.is_some() {
        None
    } else {
        vfs.and_then(|v| {
            tile.splat_path
                .as_deref()
                .and_then(|p| load_egw_rgba_image(v, p))
        })
    };
    let splat_rgba = preloaded_splat.or(owned_splat.as_ref());

    if let Some(splat) = splat_rgba {
        let channels = &channel_layers[..channel_layers.len().min(4)];
        let normal_handle = channels.iter().flatten().find_map(|m| m.normal_tex.clone());
        let has_normal = normal_handle.is_some();
        let style = TerrainTileStyle {
            uv_repeat: 1.0,
            tangents: has_normal,
            biome_tint: false,
        };
        let has_layer_texture = channels.iter().flatten().any(|m| m.diffuse_tex.is_some());
        if has_layer_texture && let Some(gpu) = gpu {
            let splat_tex = images.add(build_egw_image_raw(
                splat.width(),
                splat.height(),
                splat.as_raw().to_vec(),
                TextureFormat::Rgba8Unorm,
                false,
            ));
            let mut tints = [Vec4::ONE; 4];
            let layers: [Option<Handle<Image>>; 4] = std::array::from_fn(|i| {
                Some(
                    match channels
                        .get(i)
                        .copied()
                        .flatten()
                        .and_then(|m| m.diffuse_tex.clone())
                    {
                        Some(tex) => tex,
                        None => {
                            let t = EGW_BIOME_TINTS[i];
                            let lin = Color::srgb(t[0], t[1], t[2]).to_linear();
                            tints[i] = Vec4::new(lin.red, lin.green, lin.blue, 1.0);
                            gpu.white.clone()
                        }
                    },
                )
            });
            let mut has_layer_normal = [false; 4];
            let normals: [Option<Handle<Image>>; 4] = std::array::from_fn(|i| {
                let tex = if gpu.pbr_maps {
                    channels
                        .get(i)
                        .copied()
                        .flatten()
                        .and_then(|m| m.normal_tex.clone())
                } else {
                    None
                };
                has_layer_normal[i] = tex.is_some();
                Some(tex.unwrap_or_else(|| gpu.flat_normal.clone()))
            });
            let mut has_layer_orm = [false; 4];
            let orms: [Option<Handle<Image>>; 4] = std::array::from_fn(|i| {
                let tex = if gpu.pbr_maps {
                    channels
                        .get(i)
                        .copied()
                        .flatten()
                        .and_then(|m| m.orm_tex.clone())
                } else {
                    None
                };
                has_layer_orm[i] = tex.is_some();
                Some(tex.unwrap_or_else(|| gpu.default_orm.clone()))
            });
            let pbr_flags = terrain_material::pack_terrain_pbr_flags(
                has_layer_normal,
                has_layer_orm,
                gpu.pbr_maps,
            );
            let [layer0, layer1, layer2, layer3] = layers;
            let [normal0, normal1, normal2, normal3] = normals;
            let [orm0, orm1, orm2, orm3] = orms;
            let height_data = images.add(preloaded_height_data.unwrap_or_else(|| {
                terrain_quadtree::build_tile_terrain_data_image(
                    tile,
                    tile_data,
                    &manifest.sun,
                    world_tiles,
                )
            }));
            // Outward-wound skirts and CCW upward GPU patches both support hardware backface
            // culling; cutout tiles disable unit-patch displacement (`tile_bounds.z = 0`) while
            // keeping full GPU 4-layer splat + PBR normal/ORM shading.
            let double_sided = false;
            let cull_mode = Some(bevy::render::render_resource::Face::Back);
            let tile_bounds = if has_cutout {
                Vec4::new(tile.origin_xy[0], tile.origin_xy[1], 0.0, 0.0)
            } else {
                Vec4::new(
                    tile.origin_xy[0],
                    tile.origin_xy[1],
                    tile.tile_size,
                    terrain_quadtree::PATCH_GRID_QUADS as f32,
                )
            };
            let mat = gpu.materials.add(terrain_material::EgwTerrainMaterial {
                base: StandardMaterial {
                    base_color: Color::WHITE,
                    // Per-layer normal maps are blended inside `egw_terrain.wgsl`.
                    normal_map_texture: None,
                    perceptual_roughness: terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
                    reflectance: terrain_material::EGW_TERRAIN_DEFAULT_REFLECTANCE,
                    double_sided,
                    cull_mode,
                    ..default()
                },
                extension: terrain_material::EgwTerrainExtension {
                    params: terrain_material::EgwTerrainUniform {
                        layer_scale: Vec4::from_array(layer_units),
                        layer_tint: tints,
                        info: Vec4::new(
                            channels.len().max(1) as f32,
                            gpu.coarse_mix,
                            quadtree_split_scale,
                            pbr_flags,
                        ),
                        tile_bounds,
                        detail_params: Vec4::new(
                            terrain_material::EGW_TERRAIN_DETAIL_FADE_START,
                            terrain_material::EGW_TERRAIN_DETAIL_FADE_END,
                            terrain_material::EGW_TERRAIN_HORIZON_SHADOW_START,
                            terrain_material::EGW_TERRAIN_HORIZON_SHADOW_STRENGTH,
                        ),
                    },
                    splat: Some(splat_tex),
                    layer0,
                    layer1,
                    layer2,
                    layer3,
                    height_data: Some(height_data),
                    normal0,
                    normal1,
                    normal2,
                    normal3,
                    orm0,
                    orm1,
                    orm2,
                    orm3,
                },
            });
            return (TileMaterial::Splat(mat), style);
        }

        let layer_diffuses: Vec<Option<&image::RgbaImage>> = channels
            .iter()
            .map(|m| m.and_then(|m| m.diffuse_rgba.as_ref()))
            .collect();
        let albedo_rgba = if layer_diffuses.iter().all(Option::is_none) {
            composite_splat_detail(splat)
        } else {
            composite_splat_albedo(splat, &layer_diffuses, layer_repeats, bake_max_dim)
        };
        let albedo_handle = images.add(build_egw_image(
            albedo_rgba,
            TextureFormat::Rgba8UnormSrgb,
            false,
        ));
        let mat = materials.add(StandardMaterial {
            base_color: Color::WHITE,
            base_color_texture: Some(albedo_handle),
            normal_map_texture: normal_handle,
            perceptual_roughness: terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
            reflectance: terrain_material::EGW_TERRAIN_DEFAULT_REFLECTANCE,
            double_sided: false,
            cull_mode: Some(bevy::render::render_resource::Face::Back),
            ..default()
        });
        return (TileMaterial::Standard(mat), style);
    }

    if let Some(primary) = channel_layers.iter().flatten().next()
        && (primary.diffuse_tex.is_some() || primary.normal_tex.is_some())
    {
        let has_normal = primary.normal_tex.is_some();
        let mat = materials.add(StandardMaterial {
            base_color: Color::WHITE,
            base_color_texture: primary
                .diffuse_tex
                .clone()
                .or_else(|| Some(terrain_detail.clone())),
            normal_map_texture: primary.normal_tex.clone(),
            perceptual_roughness: terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
            reflectance: terrain_material::EGW_TERRAIN_DEFAULT_REFLECTANCE,
            double_sided: false,
            cull_mode: Some(bevy::render::render_resource::Face::Back),
            ..default()
        });
        let primary_index = channel_layers.iter().position(Option::is_some).unwrap_or(0);
        let style = TerrainTileStyle {
            uv_repeat: layer_repeats
                .get(primary_index)
                .copied()
                .unwrap_or(default_repeat),
            tangents: has_normal,
            biome_tint: primary.diffuse_tex.is_none(),
        };
        return (TileMaterial::Standard(mat), style);
    }

    (
        TileMaterial::Standard(default_mat.clone()),
        TerrainTileStyle::procedural(tile),
    )
}

/// Resolve diffuse + optional `_n` normal textures for an `.egw` water shader, degrading cleanly
/// to a 1×1 translucent-tinted fallback image when the referenced texture is absent.
pub(super) fn resolve_water_textures(
    vfs_res: Option<&crate::render::MapVfsResource>,
    shader_name: &str,
    fog_color: Vec3,
    images: &mut Assets<Image>,
) -> (Handle<Image>, Option<Handle<Image>>) {
    let mut normal_tex = None;
    if let Some(vfs_res) = vfs_res {
        let vfs = vfs_res.vfs.as_ref();
        let shader_img = stock::shader_image_path(&vfs_res.shaders, shader_name);
        let diffuse_rgba = shader_img
            .as_deref()
            .and_then(|p| load_egw_rgba_image(vfs, p))
            .or_else(|| load_egw_rgba_image(vfs, shader_name));
        let mut sidecar_bases = Vec::with_capacity(2);
        sidecar_bases.push(shader_name);
        if let Some(p) = shader_img.as_deref() {
            sidecar_bases.push(p);
        }
        normal_tex = load_egw_sidecar_rgba(vfs, &sidecar_bases, "_n").map(|rgba| {
            images.add(build_egw_normal_image(
                rgba,
                true,
                TextureQuality::default(),
                MAX_EGW_TERRAIN_PBR_DIM,
            ))
        });
        if let Some(rgba) = diffuse_rgba {
            let diffuse = images.add(build_egw_image(rgba, TextureFormat::Rgba8UnormSrgb, true));
            return (diffuse, normal_tex);
        }
    }
    let r = (fog_color.x.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (fog_color.y.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (fog_color.z.clamp(0.0, 1.0) * 255.0).round() as u8;
    let fallback = images.add(build_egw_image(
        image::RgbaImage::from_pixel(1, 1, image::Rgba([r, g, b, 210])),
        TextureFormat::Rgba8UnormSrgb,
        true,
    ));
    (fallback, normal_tex)
}
