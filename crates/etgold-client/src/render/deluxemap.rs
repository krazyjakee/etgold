//! Load-time directional BSP deluxemaps for normal-map diffuse relief and baked-light GGX
//! specular on world geometry (Issue #9).
//!
//! IBSP v47 lightmaps encode scalar irradiance only (`lightmap_RGB * albedo`). Because real-time
//! directional sun and static point lights disable diffuse contribution on lightmapped meshes to
//! avoid double-lighting Q3Map2's baked shadows, normal maps otherwise have zero effect on diffuse
//! wall shading and baked indoor lamps produce zero specular highlights.
//!
//! This module synthesizes a matched directional atlas (`Rgba8Unorm`, linear) on the background
//! map-prep worker thread using the already-built [`etgold_physics::ClipMap`], `q3map_sun` /
//! `q3map_sunExt`, BSP `light` entities, and `LUMP_LIGHTGRID` fallback:
//! - `RGB` encodes the dominant incoming light direction `L` in **Bevy Y-up** unit space
//!   (`L * 0.5 + 0.5`), converted from native id Tech 3 Z-up via [`et_to_bevy_normal`].
//! - `A` encodes the directionality weight `d` in `[0, 1]` (`0` = purely ambient/omnidirectional,
//!   `1` = strongly directional sun or point lamp).
//!
//! Results are cached deterministically under `<homepath>/etgold_cache/deluxemaps/<map>_<hash>.dlm`
//! and may be overridden by optional curated pre-baked sidecars under
//! `<homepath>/etgold_pbr/deluxemaps/<map>_deluxe.{dlm,png}`. Cache I/O is skipped whenever no
//! explicit `fs_homepath` is configured.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::tasks::ComputeTaskPool;
use etgold_bsp::{BspEntity, BspFace, BspMap, FaceType};
use etgold_physics::{ClipMap, MASK_OPAQUE, SURF_SKY};
use etgold_shader::{ShaderDef, ShaderLibrary, SunLightDef};
use image::{ImageFormat, Limits};
use sha2::{Digest, Sha256};

use super::bsp_loader::ImageSink;
use super::coords::et_to_bevy_normal;
use super::lighting::{LightmapTile, MapLightmaps, find_map_sun_light};

/// Subdirectory under `fs_homepath` storing synthesized deluxemap disk caches.
pub const DELUXE_CACHE_SUBDIR: &str = "etgold_cache/deluxemaps";

/// Subdirectory under `fs_homepath` scanned for optional pre-baked deluxemap sidecars.
pub const DELUXE_SIDECAR_SUBDIR: &str = "etgold_pbr/deluxemaps";

/// Binary magic header of versioned `.dlm` deluxemap cache / sidecar files.
pub const DELUXE_FILE_MAGIC: [u8; 8] = *b"ETGDLM01";

/// Binary format & synthesis algorithm version (bumped whenever encoding or math changes).
pub const DELUXE_FORMAT_VERSION: u32 = 1;

/// Maximum per-page dimension synthesized at load time (`512×512` caps RAM/CPU on huge maps).
pub const MAX_DELUXE_PAGE_DIM: u32 = 512;

/// Minimum per-page dimension synthesized for lightmapped maps.
pub const MIN_DELUXE_PAGE_DIM: u32 = 32;

/// Maximum per-page dimension accepted from an untrusted `.dlm` cache or sidecar PNG.
pub const MAX_DELUXE_SIDECAR_DIM: u32 = 2048;

/// Maximum number of deluxemap atlas pages accepted from disk or synthesized per map.
pub const MAX_DELUXE_PAGES: usize = 16;

/// Hard byte cap (16 MiB) when reading any `.dlm` cache or sidecar file from disk.
pub const MAX_DELUXE_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Hard cap on parsed BSP point light entities considered during synthesis.
pub const MAX_DELUXE_LIGHTS: usize = 1024;

/// Maximum candidate point lights attached to a single BSP face after AABB pre-filtering.
pub const MAX_LIGHTS_PER_FACE: usize = 8;

/// Maximum point light line-of-sight traces per covered texel.
pub const MAX_TRACED_LIGHTS_PER_TEXEL: usize = 4;

/// Sun trace distance in native Quake units (covers full IBSP coordinate span).
const SUN_TRACE_DIST: f32 = 16_384.0;

/// Normal-axis offset (Quake units) lifting trace origins cleanly off brush planes.
const TRACE_NORMAL_BIAS: f32 = 2.0;

/// Coarse Bezier subdivision level used when rasterizing `FaceType::Patch` surfaces.
const DELUXE_PATCH_SUBDIVISIONS: usize = 3;

/// Rec.709 luminance weights for scalar radiance estimation.
const LUMA_WEIGHTS: glam::Vec3 = glam::Vec3::new(0.2126, 0.7152, 0.0722);

/// Strength `k` of the zero-flat-shift normal-difference diffuse modulation
/// (mirrors `q3_enhanced.wgsl`).
pub const DELUXE_DIFFUSE_MOD_STRENGTH: f32 = 1.35;

/// Lower clamp of diffuse modulation (prevents mortar crevices from crushing to black).
pub const DELUXE_DIFFUSE_MOD_MIN: f32 = 0.45;

/// Upper clamp of diffuse modulation (prevents grazing bump spikes from clipping walls).
pub const DELUXE_DIFFUSE_MOD_MAX: f32 = 1.65;

/// Calibration scale of the baked-light GGX specular lobe (mirrors `q3_enhanced.wgsl`).
pub const DELUXE_SPEC_SCALE: f32 = 0.42;

/// Minimum GGX `alpha` for baked area/lightmap specular (prevents Dirac firefly spikes).
pub const DELUXE_SPEC_ALPHA_MIN: f32 = 0.04;

/// Provenance of the active map's deluxemaps (for telemetry & diagnostics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeluxemapSource {
    /// Map has no lightmapped pages.
    #[default]
    None,
    /// Loaded from `<homepath>/etgold_pbr/deluxemaps/`.
    Sidecar,
    /// Loaded from `<homepath>/etgold_cache/deluxemaps/`.
    Cache,
    /// Synthesized at load time on the map-prep worker.
    Synthesized,
}

/// CPU-side linear `Rgba8Unorm` deluxemap atlas page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeluxemapPageData {
    /// Page width in texels.
    pub width: u32,
    /// Page height in texels.
    pub height: u32,
    /// Row-major `Rgba8Unorm` bytes (`width * height * 4`).
    pub pixels: Vec<u8>,
}

/// GPU deluxemap atlas pages aligned 1:1 with [`MapLightmaps::pages`].
#[derive(Debug, Clone, Default)]
pub struct MapDeluxemaps {
    /// Linear `Rgba8Unorm` deluxemap page handles, indexed by [`LightmapTile::page`].
    pub pages: Vec<Handle<Image>>,
    /// Where the pages came from (sidecar, disk cache, synthesized, or none).
    pub source: DeluxemapSource,
}

impl MapDeluxemaps {
    /// Returns the deluxemap image handle for lightmap atlas `page`, if available.
    #[must_use]
    pub fn page(&self, page: usize) -> Option<&Handle<Image>> {
        self.pages.get(page)
    }

    /// Number of deluxemap atlas pages.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pages.len()
    }

    /// Returns `true` when no deluxemap pages exist for this map.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }
}

/// Point light emitter parsed from BSP entities for deluxemap synthesis (native Z-up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeluxemapPointLight {
    /// World-space emitter origin in native id Tech 3 Z-up units.
    pub origin_et: glam::Vec3,
    /// Raw Q3Map2 intensity (`light` / `_light` key).
    pub intensity: f32,
    /// Relative RGB luminance in `[0.15, 1.0]`.
    pub luma: f32,
    /// Effective illumination radius in Quake units.
    pub radius: f32,
}

/// Encodes a Bevy Y-up incoming light direction `dir_bevy` and `directionality` in `[0, 1]`
/// into a linear `Rgba8Unorm` deluxemap texel (`RGB = L * 0.5 + 0.5`, `A = d`).
#[inline]
#[must_use]
pub fn encode_deluxemap_texel(dir_bevy: Vec3, directionality: f32) -> [u8; 4] {
    let n = if dir_bevy.is_finite() && dir_bevy.length_squared() > 1e-6 {
        dir_bevy.normalize()
    } else {
        Vec3::Y
    };
    let d = if directionality.is_finite() {
        directionality.clamp(0.0, 1.0)
    } else {
        0.0
    };
    [
        ((n.x * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((n.y * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((n.z * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
        (d * 255.0).round() as u8,
    ]
}

/// Decodes a linear `Rgba8Unorm` deluxemap texel back into `(unit_dir_bevy, directionality)`.
#[inline]
#[must_use]
pub fn decode_deluxemap_texel(rgba: [u8; 4]) -> (Vec3, f32) {
    let raw = Vec3::new(
        f32::from(rgba[0]) / 255.0 * 2.0 - 1.0,
        f32::from(rgba[1]) / 255.0 * 2.0 - 1.0,
        f32::from(rgba[2]) / 255.0 * 2.0 - 1.0,
    );
    let dir = if raw.is_finite() && raw.length_squared() > 1e-6 {
        raw.normalize()
    } else {
        Vec3::Y
    };
    let d = (f32::from(rgba[3]) / 255.0).clamp(0.0, 1.0);
    (dir, d)
}

/// Neutral fallback texel (`+Y` up, `0.0` directionality -> diffuse mod `1.0`, zero specular).
#[inline]
#[must_use]
pub const fn neutral_deluxemap_texel() -> [u8; 4] {
    [128, 255, 128, 0]
}

/// Builds a GPU-only linear `Rgba8Unorm` Bevy [`Image`] from encoded deluxemap page bytes.
#[must_use]
pub fn deluxemap_image(width: u32, height: u32, pixels: Vec<u8>) -> Image {
    let w = width.max(1);
    let h = height.max(1);
    let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    let data = if pixels.len() == expected {
        pixels
    } else {
        neutral_deluxemap_texel().to_vec()
    };
    let (img_w, img_h) = if data.len() == expected {
        (w, h)
    } else {
        (1, 1)
    };
    let mut image = Image::new(
        Extent3d {
            width: img_w,
            height: img_h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        // Strictly linear `Rgba8Unorm` (never sRGB!) so direction vectors decode linearly.
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: None,
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..Default::default()
    });
    image
}

/// Sanitizes a map name (`"maps/oasis.bsp"` -> `"oasis"`) into a safe filename stem with no path
/// separators or traversal characters.
#[must_use]
pub fn sanitize_map_stem(map_name: &str) -> String {
    let normalized = map_name.trim().replace('\\', "/");
    let stripped = normalized.strip_prefix("maps/").unwrap_or(&normalized);
    let stem = stripped
        .strip_suffix(".bsp")
        .or_else(|| stripped.strip_suffix(".BSP"))
        .unwrap_or(stripped);
    let base = stem.rsplit('/').next().unwrap_or(stem);
    let cleaned: String = base
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        "map".to_owned()
    } else {
        cleaned
    }
}

/// Computes a deterministic 64-bit hash identifying the BSP geometry, light sources, sun shader,
/// and lightmap atlas layout for cache keying.
#[must_use]
pub fn compute_bsp_deluxe_hash(
    bsp: &BspMap,
    sun: Option<&SunLightDef>,
    lightmaps: &MapLightmaps,
) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(DELUXE_FILE_MAGIC);
    hasher.update(DELUXE_FORMAT_VERSION.to_le_bytes());
    hasher.update(bsp.header.magic);
    hasher.update(bsp.header.version.to_le_bytes());
    for entry in bsp.header.lumps {
        hasher.update(entry.offset.to_le_bytes());
        hasher.update(entry.length.to_le_bytes());
    }
    hasher.update((bsp.faces.len() as u64).to_le_bytes());
    hasher.update((bsp.draw_verts.len() as u64).to_le_bytes());
    hasher.update((bsp.entities.len() as u64).to_le_bytes());
    hasher.update((bsp.light_grid.cells.len() as u64).to_le_bytes());
    hasher.update((lightmaps.pages.len() as u64).to_le_bytes());
    hasher.update((lightmaps.tiles.len() as u64).to_le_bytes());
    for tile in &lightmaps.tiles {
        hasher.update((tile.page as u32).to_le_bytes());
        hasher.update(tile.uv_rect.min.x.to_bits().to_le_bytes());
        hasher.update(tile.uv_rect.min.y.to_bits().to_le_bytes());
        hasher.update(tile.uv_rect.max.x.to_bits().to_le_bytes());
        hasher.update(tile.uv_rect.max.y.to_bits().to_le_bytes());
    }
    if let Some(s) = sun {
        hasher.update([1u8]);
        hasher.update(s.yaw_deg.to_bits().to_le_bytes());
        hasher.update(s.pitch_deg.to_bits().to_le_bytes());
        hasher.update(s.intensity.to_bits().to_le_bytes());
        hasher.update(s.color.x.to_bits().to_le_bytes());
        hasher.update(s.color.y.to_bits().to_le_bytes());
        hasher.update(s.color.z.to_bits().to_le_bytes());
    } else {
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    u64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

/// Serializes `pages` into the versioned `.dlm` binary format with a trailing SHA-256 integrity
/// checksum.
#[must_use]
pub fn encode_dlm_bytes(bsp_hash: u64, pages: &[DeluxemapPageData]) -> Vec<u8> {
    let body_cap: usize = pages.iter().map(|p| 12 + p.pixels.len()).sum();
    let mut buf = Vec::with_capacity(28 + body_cap + 8);
    buf.extend_from_slice(&DELUXE_FILE_MAGIC);
    buf.extend_from_slice(&DELUXE_FORMAT_VERSION.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // flags (0 = raw linear RGBA8)
    buf.extend_from_slice(&bsp_hash.to_le_bytes());
    buf.extend_from_slice(&(pages.len() as u32).to_le_bytes());
    for page in pages {
        buf.extend_from_slice(&page.width.to_le_bytes());
        buf.extend_from_slice(&page.height.to_le_bytes());
        buf.extend_from_slice(&(page.pixels.len() as u32).to_le_bytes());
        buf.extend_from_slice(&page.pixels);
    }
    let digest = Sha256::digest(&buf);
    buf.extend_from_slice(&digest[..8]);
    buf
}

/// Validates and decodes a `.dlm` binary payload, returning `None` on any corruption, truncation,
/// hash/page-count mismatch, or out-of-bounds dimension. Never panics or OOMs on untrusted input.
#[must_use]
pub fn decode_dlm_bytes(
    bytes: &[u8],
    expected_hash: Option<u64>,
    expected_pages: usize,
) -> Option<Vec<DeluxemapPageData>> {
    // 28-byte header + 8-byte trailing checksum minimum.
    if bytes.len() < 36 || bytes.len() > MAX_DELUXE_FILE_BYTES {
        return None;
    }
    let (body, trailing_sum) = bytes.split_at(bytes.len() - 8);
    let digest = Sha256::digest(body);
    if trailing_sum != &digest[..8] {
        return None;
    }
    if body.get(0..8)? != DELUXE_FILE_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(body.get(8..12)?.try_into().ok()?);
    if version != DELUXE_FORMAT_VERSION {
        return None;
    }
    let flags = u32::from_le_bytes(body.get(12..16)?.try_into().ok()?);
    if flags != 0 {
        return None;
    }
    let file_hash = u64::from_le_bytes(body.get(16..24)?.try_into().ok()?);
    if let Some(expected) = expected_hash
        && file_hash != expected
    {
        return None;
    }
    let page_count =
        usize::try_from(u32::from_le_bytes(body.get(24..28)?.try_into().ok()?)).ok()?;
    if page_count == 0
        || page_count > MAX_DELUXE_PAGES
        || (expected_pages > 0 && page_count != expected_pages)
    {
        return None;
    }

    let mut cursor = 28usize;
    let mut pages = Vec::with_capacity(page_count);
    for _ in 0..page_count {
        let header_end = cursor.checked_add(12)?;
        let header = body.get(cursor..header_end)?;
        let width = u32::from_le_bytes(header[0..4].try_into().ok()?);
        let height = u32::from_le_bytes(header[4..8].try_into().ok()?);
        let payload_len =
            usize::try_from(u32::from_le_bytes(header[8..12].try_into().ok()?)).ok()?;
        cursor = header_end;
        if width == 0
            || height == 0
            || width > MAX_DELUXE_SIDECAR_DIM
            || height > MAX_DELUXE_SIDECAR_DIM
        {
            return None;
        }
        let expected_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if payload_len != expected_len {
            return None;
        }
        let end = cursor.checked_add(payload_len)?;
        let slice = body.get(cursor..end)?;
        pages.push(DeluxemapPageData {
            width,
            height,
            pixels: slice.to_vec(),
        });
        cursor = end;
    }
    if cursor != body.len() {
        return None;
    }
    Some(pages)
}

/// Reads a bounded file from disk (rejecting missing or oversized files before allocating).
fn read_bounded_file(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    std::fs::read(path).ok().filter(|b| b.len() <= max_bytes)
}

/// Decodes a pre-baked PNG deluxemap sidecar with strict dimension and allocation limits.
fn decode_sidecar_png(path: &Path) -> Option<DeluxemapPageData> {
    let bytes = read_bounded_file(path, MAX_DELUXE_FILE_BYTES)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DELUXE_SIDECAR_DIM);
    limits.max_image_height = Some(MAX_DELUXE_SIDECAR_DIM);
    limits.max_alloc = Some(MAX_DELUXE_FILE_BYTES as u64);
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), ImageFormat::Png);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0
        || height == 0
        || width > MAX_DELUXE_SIDECAR_DIM
        || height > MAX_DELUXE_SIDECAR_DIM
    {
        return None;
    }
    Some(DeluxemapPageData {
        width,
        height,
        pixels: rgba.into_raw(),
    })
}

/// Cache file path: `<homepath>/etgold_cache/deluxemaps/<stem>_<hash16>.dlm`.
#[must_use]
pub fn deluxemap_cache_path(homepath: &Path, map_name: &str, bsp_hash: u64) -> PathBuf {
    let stem = sanitize_map_stem(map_name);
    homepath
        .join(DELUXE_CACHE_SUBDIR)
        .join(format!("{stem}_{bsp_hash:016x}.dlm"))
}

/// Attempts to load an optional curated pre-baked deluxemap sidecar from
/// `<homepath>/etgold_pbr/deluxemaps/` (`.dlm` multi-page or `.png` per-page).
#[must_use]
pub fn load_deluxemap_sidecar(
    homepath: &Path,
    map_name: &str,
    expected_pages: usize,
) -> Option<Vec<DeluxemapPageData>> {
    if expected_pages == 0 || expected_pages > MAX_DELUXE_PAGES {
        return None;
    }
    let dir = homepath.join(DELUXE_SIDECAR_SUBDIR);
    let stem = sanitize_map_stem(map_name);

    // 1. Prefer versioned `.dlm` sidecar (supports multi-page atlases natively).
    let dlm_path = dir.join(format!("{stem}_deluxe.dlm"));
    if let Some(bytes) = read_bounded_file(&dlm_path, MAX_DELUXE_FILE_BYTES) {
        if let Some(pages) = decode_dlm_bytes(&bytes, None, expected_pages) {
            return Some(pages);
        }
        tracing::warn!(path = %dlm_path.display(), "ignoring invalid deluxemap .dlm sidecar");
    }

    // 2. Single-page PNG sidecar `<stem>_deluxe.png` (or `<stem>_deluxe_p{idx}.png` for
    //    multi-page maps).
    if expected_pages == 1 {
        let png_path = dir.join(format!("{stem}_deluxe.png"));
        if png_path.is_file() {
            if let Some(page) = decode_sidecar_png(&png_path) {
                return Some(vec![page]);
            }
            tracing::warn!(path = %png_path.display(), "ignoring invalid deluxemap PNG sidecar");
        }
    } else {
        let mut pages = Vec::with_capacity(expected_pages);
        for idx in 0..expected_pages {
            let png_path = dir.join(format!("{stem}_deluxe_p{idx}.png"));
            let page = decode_sidecar_png(&png_path)?;
            pages.push(page);
        }
        return Some(pages);
    }

    None
}

/// Attempts to load a cached synthesized deluxemap from `<homepath>/etgold_cache/deluxemaps/`.
#[must_use]
pub fn load_deluxemap_cache(
    homepath: &Path,
    map_name: &str,
    bsp_hash: u64,
    expected_pages: usize,
) -> Option<Vec<DeluxemapPageData>> {
    let path = deluxemap_cache_path(homepath, map_name, bsp_hash);
    let bytes = read_bounded_file(&path, MAX_DELUXE_FILE_BYTES)?;
    let decoded = decode_dlm_bytes(&bytes, Some(bsp_hash), expected_pages);
    if decoded.is_none() {
        tracing::warn!(path = %path.display(), "ignoring corrupt or stale deluxemap cache file");
    }
    decoded
}

/// Writes synthesized deluxemap pages atomically to `<homepath>/etgold_cache/deluxemaps/`.
pub fn save_deluxemap_cache(
    homepath: &Path,
    map_name: &str,
    bsp_hash: u64,
    pages: &[DeluxemapPageData],
) -> std::io::Result<PathBuf> {
    let path = deluxemap_cache_path(homepath, map_name, bsp_hash);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = encode_dlm_bytes(bsp_hash, pages);
    if bytes.len() > MAX_DELUXE_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "deluxemap cache payload exceeds size cap",
        ));
    }
    let tmp_path = path.with_extension(format!("dlm.tmp.{}", std::process::id()));
    std::fs::write(&tmp_path, &bytes)?;
    if let Err(err) = std::fs::rename(&tmp_path, &path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(path)
}

/// Extracts bounded static point light emitters from `bsp.entities` for deluxemap synthesis.
///
/// Unlike the real-time dynamic `PointLight` pool (capped at 32), deluxemap baking considers up
/// to [`MAX_DELUXE_LIGHTS`] baked `light`, `lightjunior`, `corona`, `dlight`, and fire/lamp
/// entities so indoor rooms across the entire map receive directional highlights.
#[must_use]
pub fn extract_deluxemap_point_lights(bsp: &BspMap) -> Vec<DeluxemapPointLight> {
    let mut lights = Vec::new();
    for ent in &bsp.entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let Some(origin_et) = ent.origin() else {
            continue;
        };
        if !origin_et.is_finite() {
            continue;
        }
        let lower = classname.to_ascii_lowercase();
        let is_light =
            lower == "light" || lower == "lightjunior" || lower == "corona" || lower == "dlight";
        let is_lamp = lower.contains("fire")
            || lower.contains("flame")
            || lower.contains("torch")
            || lower.contains("campfire")
            || lower.contains("lamp");
        if !is_light && !is_lamp {
            continue;
        }
        let intensity = ent
            .get_f32("light")
            .filter(|v| v.is_finite())
            .or_else(|| ent.get_f32("_light").filter(|v| v.is_finite()))
            .unwrap_or_else(|| {
                if lower == "light" {
                    // Q3Map2 default `light` entity intensity.
                    300.0
                } else if lower == "corona" {
                    let scale = ent
                        .get_f32("scale")
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0)
                        .clamp(0.4, 4.0);
                    (200.0 * scale.sqrt()).clamp(160.0, 400.0)
                } else {
                    220.0
                }
            });
        if !intensity.is_finite() || intensity <= 1.0 {
            continue;
        }
        let intensity = intensity.min(50_000.0);
        let luma = parse_entity_light_luma(ent);
        let radius = (intensity * 2.2).clamp(160.0, 1024.0);
        lights.push(DeluxemapPointLight {
            origin_et,
            intensity,
            luma,
            radius,
        });
    }
    if lights.len() > MAX_DELUXE_LIGHTS {
        lights.sort_by(|a, b| (b.intensity * b.luma).total_cmp(&(a.intensity * a.luma)));
        lights.truncate(MAX_DELUXE_LIGHTS);
    }
    lights
}

fn parse_entity_light_luma(ent: &BspEntity) -> f32 {
    let Some(c) = ent
        .get_vec3("_color")
        .or_else(|| ent.get_vec3("color"))
        .filter(|v| v.is_finite())
    else {
        return 1.0;
    };
    let max_c = c.x.max(c.y).max(c.z);
    let norm = if max_c > 1.0 && max_c.is_finite() {
        (c / max_c).clamp(glam::Vec3::ZERO, glam::Vec3::ONE)
    } else {
        c.clamp(glam::Vec3::ZERO, glam::Vec3::ONE)
    };
    norm.dot(LUMA_WEIGHTS).clamp(0.15, 1.0)
}

/// Evaluates the dominant incoming light direction (converted to Bevy Y-up) and directionality
/// weight `d` in `[0, 1]` at a single native Z-up surface point `(pos_et, normal_et)`.
#[must_use]
pub fn evaluate_surface_deluxemap_sample(
    pos_et: glam::Vec3,
    normal_et: glam::Vec3,
    bsp: &BspMap,
    clip: &ClipMap,
    sun: Option<&SunLightDef>,
    lights: &[DeluxemapPointLight],
    face_lights: &[usize],
) -> (Vec3, f32) {
    let n = if normal_et.is_finite() && normal_et.length_squared() > 1e-6 {
        normal_et.normalize()
    } else {
        glam::Vec3::Z
    };
    if !pos_et.is_finite() {
        return (et_to_bevy_normal(n), 0.0);
    }

    let ray_start = pos_et + n * TRACE_NORMAL_BIAS;
    let mut dir_sum = glam::Vec3::ZERO;
    let mut dir_energy = 0.0_f32;
    let mut amb_energy = 0.08_f32;

    // 1. Directional sun (`q3map_sun` / `q3map_sunExt`) with ClipMap sky-visibility trace.
    if let Some(sun) = sun
        && sun.intensity.is_finite()
        && sun.intensity > 0.5
    {
        let sun_dir = sun.sun_direction_zup();
        let ndotl = n.dot(sun_dir);
        if sun_dir.is_finite() && sun_dir.length_squared() > 0.5 && ndotl > 0.02 {
            let trace_end = ray_start + sun_dir * SUN_TRACE_DIST;
            let tr = clip.box_trace(
                ray_start,
                trace_end,
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_OPAQUE,
            );
            let visible =
                !tr.start_solid && (tr.fraction >= 0.999 || (tr.surface_flags & SURF_SKY) != 0);
            if visible {
                let sun_rgb = if sun.color.is_finite() {
                    let m = sun.color.max_element();
                    if m > 1.0 {
                        sun.color / m
                    } else {
                        sun.color.clamp(glam::Vec3::ZERO, glam::Vec3::ONE)
                    }
                } else {
                    glam::Vec3::ONE
                };
                let sun_luma = sun_rgb.dot(LUMA_WEIGHTS).clamp(0.2, 1.0);
                let sun_scale = (sun.intensity / 100.0).clamp(0.15, 3.0);
                let weight = sun_luma * sun_scale * ndotl * 2.5;
                dir_sum += sun_dir * weight;
                dir_energy += weight;
            }
        }
    }

    // 2. Nearby BSP `light` entities (bounded top-K line-of-sight traces per texel).
    if !face_lights.is_empty() {
        let mut ranked: [(usize, f32, glam::Vec3, f32); MAX_LIGHTS_PER_FACE] =
            [(0, 0.0, glam::Vec3::ZERO, 0.0); MAX_LIGHTS_PER_FACE];
        let mut count = 0usize;
        for &light_idx in face_lights.iter().take(MAX_LIGHTS_PER_FACE) {
            let Some(light) = lights.get(light_idx) else {
                continue;
            };
            let to_light = light.origin_et - ray_start;
            let dist_sq = to_light.length_squared();
            let radius_sq = light.radius * light.radius;
            if dist_sq <= 1.0 || dist_sq >= radius_sq {
                continue;
            }
            let dist = dist_sq.sqrt();
            let l_dir = to_light / dist;
            let ndotl = n.dot(l_dir);
            if ndotl <= 0.02 {
                continue;
            }
            let ratio = dist / light.radius;
            let falloff = (1.0 - ratio * ratio).max(0.0);
            let weight =
                (light.intensity * light.luma * 32.0 / (dist_sq + 2048.0)) * falloff * ndotl;
            if weight <= 1e-4 {
                continue;
            }
            ranked[count] = (light_idx, weight, l_dir, dist);
            count += 1;
        }
        // Sort the small stack array descending by unoccluded potential weight.
        ranked[..count].sort_by(|a, b| b.1.total_cmp(&a.1));
        for &(_, weight, l_dir, dist) in ranked[..count].iter().take(MAX_TRACED_LIGHTS_PER_TEXEL) {
            let pull_back = (dist * 0.05).min(8.0);
            let trace_end = ray_start + l_dir * (dist - pull_back).max(1.0);
            let tr = clip.box_trace(
                ray_start,
                trace_end,
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_OPAQUE,
            );
            if !tr.start_solid && tr.fraction >= 0.99 {
                dir_sum += l_dir * weight;
                dir_energy += weight;
            }
        }
    }

    // 3. BSP `LUMP_LIGHTGRID` ambient estimate & directional fallback when no explicit sun/point
    //    light illuminates this surface directly.
    if !bsp.light_grid.is_empty() {
        let mut lg = bsp.sample_lightgrid(pos_et + n * 16.0);
        if lg.ambient.length_squared() <= 1e-6 && lg.directed.length_squared() <= 1e-6 {
            lg = bsp.sample_lightgrid(pos_et + n * 32.0);
        }
        let amb_luma = lg.ambient.max(glam::Vec3::ZERO).dot(LUMA_WEIGHTS);
        let dir_luma = lg.directed.max(glam::Vec3::ZERO).dot(LUMA_WEIGHTS);
        amb_energy += amb_luma * 1.2;

        if dir_luma > 1e-4 && lg.direction.is_finite() && lg.direction.length_squared() > 1e-6 {
            let lg_dir = lg.direction.normalize();
            let lg_ndotl = n.dot(lg_dir);
            if lg_ndotl > 0.02 {
                let scale = if dir_energy > 0.05 { 0.25 } else { 1.5 };
                let weight = dir_luma * lg_ndotl * scale;
                dir_sum += lg_dir * weight;
                dir_energy += weight;
            }
        }
    }

    let vec_len = dir_sum.length();
    let total_energy = dir_energy + amb_energy;
    let (l_et, d) = if vec_len > 1e-5 && total_energy > 1e-5 {
        let dir = dir_sum / vec_len;
        let directionality = (vec_len / total_energy).clamp(0.0, 1.0);
        (dir, directionality)
    } else {
        (n, 0.0)
    };

    let l_bevy = et_to_bevy_normal(l_et);
    let safe_bevy = if l_bevy.is_finite() && l_bevy.length_squared() > 1e-6 {
        l_bevy.normalize()
    } else {
        Vec3::Y
    };
    (safe_bevy, d)
}

/// Computes target `(width, height)` for each deluxemap atlas page aligned with `MapLightmaps`.
fn compute_page_dimensions(lightmaps: &MapLightmaps) -> Vec<(u32, u32)> {
    let page_count = lightmaps.pages.len().min(MAX_DELUXE_PAGES);
    let mut min_fracs = vec![(1.0_f32, 1.0_f32); page_count];
    for tile in &lightmaps.tiles {
        if let Some(entry) = min_fracs.get_mut(tile.page) {
            let w = tile.uv_rect.width();
            let h = tile.uv_rect.height();
            if w > 1e-4 {
                entry.0 = entry.0.min(w);
            }
            if h > 1e-4 {
                entry.1 = entry.1.min(h);
            }
        }
    }
    min_fracs
        .into_iter()
        .map(|(min_w, min_h)| {
            // External 512px lightmaps pack <= 4x4 per page (min_frac >= 0.20) -> 64px per tile
            // (256x256 page); dense 128px embedded slabs (min_frac < 0.20) -> 32px per tile
            // (up to 512x512 page).
            let target_tile_w = if min_w >= 0.20 { 64.0 } else { 32.0 };
            let target_tile_h = if min_h >= 0.20 { 64.0 } else { 32.0 };
            let pw = (target_tile_w / min_w.max(1.0 / 32.0))
                .round()
                .clamp(MIN_DELUXE_PAGE_DIM as f32, MAX_DELUXE_PAGE_DIM as f32)
                as u32;
            let ph = (target_tile_h / min_h.max(1.0 / 32.0))
                .round()
                .clamp(MIN_DELUXE_PAGE_DIM as f32, MAX_DELUXE_PAGE_DIM as f32)
                as u32;
            (pw, ph)
        })
        .collect()
}

/// Per-texel G-buffer entry filled during Pass 1 triangle rasterization.
#[derive(Clone, Copy)]
struct TexelSample {
    pos_et: [f32; 3],
    normal_et: [f32; 3],
    face_idx: u32,
}

impl Default for TexelSample {
    fn default() -> Self {
        Self {
            pos_et: [0.0; 3],
            normal_et: [0.0; 3],
            face_idx: u32::MAX,
        }
    }
}

impl TexelSample {
    #[inline]
    fn is_covered(self) -> bool {
        self.face_idx != u32::MAX
    }
}

/// Pixel-space inclusive-exclusive bounds of a [`LightmapTile`] inside a deluxemap page.
#[inline]
fn tile_pixel_bounds(tile: LightmapTile, page_w: u32, page_h: u32) -> (u32, u32, u32, u32) {
    let x0 = (tile.uv_rect.min.x * page_w as f32)
        .floor()
        .clamp(0.0, (page_w - 1) as f32) as u32;
    let y0 = (tile.uv_rect.min.y * page_h as f32)
        .floor()
        .clamp(0.0, (page_h - 1) as f32) as u32;
    let x1 = (tile.uv_rect.max.x * page_w as f32)
        .ceil()
        .clamp((x0 + 1) as f32, page_w as f32) as u32;
    let y1 = (tile.uv_rect.max.y * page_h as f32)
        .ceil()
        .clamp((y0 + 1) as f32, page_h as f32) as u32;
    (x0, y0, x1, y1)
}

/// Rasterizes one triangle into the page G-buffer in lightmap-atlas pixel space.
#[allow(clippy::too_many_arguments)]
fn rasterize_deluxe_triangle(
    page_w: u32,
    page_h: u32,
    tile: LightmapTile,
    tile_bounds: (u32, u32, u32, u32),
    face_idx: u32,
    p: [glam::Vec3; 3],
    n: [glam::Vec3; 3],
    uv1: [glam::Vec2; 3],
    gbuf: &mut [TexelSample],
) {
    let geo_n = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero();
    let to_px = |uv: glam::Vec2| -> Vec2 {
        let mapped = tile.remap(Vec2::new(uv.x, uv.y));
        Vec2::new(mapped.x * page_w as f32, mapped.y * page_h as f32)
    };
    let t0 = to_px(uv1[0]);
    let t1 = to_px(uv1[1]);
    let t2 = to_px(uv1[2]);

    let (tx0, ty0, tx1, ty1) = tile_bounds;
    let min_x = t0.x.min(t1.x).min(t2.x).floor().max(tx0 as f32) as u32;
    let max_x = t0.x.max(t1.x).max(t2.x).ceil().min(tx1 as f32) as u32;
    let min_y = t0.y.min(t1.y).min(t2.y).floor().max(ty0 as f32) as u32;
    let max_y = t0.y.max(t1.y).max(t2.y).ceil().min(ty1 as f32) as u32;

    let edge = |a: Vec2, b: Vec2, c: Vec2| -> f32 {
        (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
    };
    let area = edge(t0, t1, t2);
    let mut wrote_any = false;

    if area.abs() > 1e-5 {
        let inv_area = 1.0 / area;
        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            let row = (y as usize) * (page_w as usize);
            for x in min_x..max_x {
                let pt = Vec2::new(x as f32 + 0.5, py);
                let w0 = edge(t1, t2, pt) * inv_area;
                let w1 = edge(t2, t0, pt) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 >= -0.05 && w1 >= -0.05 && w2 >= -0.05 {
                    let pos = p[0] * w0 + p[1] * w1 + p[2] * w2;
                    let mut norm = (n[0] * w0 + n[1] * w1 + n[2] * w2).normalize_or_zero();
                    if norm.length_squared() <= 1e-6 {
                        norm = geo_n;
                    }
                    if pos.is_finite() && norm.is_finite() && norm.length_squared() > 1e-6 {
                        gbuf[row + x as usize] = TexelSample {
                            pos_et: pos.to_array(),
                            normal_et: norm.to_array(),
                            face_idx,
                        };
                        wrote_any = true;
                    }
                }
            }
        }
    }

    // Sliver / sub-texel triangle fallback: stamp the triangle centroid into its nearest pixel.
    if !wrote_any {
        let centroid_px = (t0 + t1 + t2) / 3.0;
        let cx = centroid_px.x.floor().clamp(tx0 as f32, (tx1 - 1) as f32) as u32;
        let cy = centroid_px.y.floor().clamp(ty0 as f32, (ty1 - 1) as f32) as u32;
        let idx = (cy as usize) * (page_w as usize) + (cx as usize);
        if let Some(slot) = gbuf.get_mut(idx)
            && !slot.is_covered()
        {
            let pos = (p[0] + p[1] + p[2]) / 3.0;
            let mut norm = (n[0] + n[1] + n[2]).normalize_or_zero();
            if norm.length_squared() <= 1e-6 {
                norm = geo_n;
            }
            if pos.is_finite() && norm.is_finite() && norm.length_squared() > 1e-6 {
                *slot = TexelSample {
                    pos_et: pos.to_array(),
                    normal_et: norm.to_array(),
                    face_idx,
                };
            }
        }
    }
}

/// Returns `true` when `shader` should skip deluxemap synthesis (non-world/non-opaque-lit faces).
fn should_skip_deluxemap_shader(shader: &ShaderDef) -> bool {
    shader.is_sky() || shader.is_nodraw() || shader.pbr_hint.is_water || shader.pbr_hint.is_glass
}

/// Maps each inline brush submodel index (`1..`) to its initial entity world origin (Z-up),
/// so lightmapped submodel faces with `origin` brushes trace from their placed world position.
fn inline_model_origins_et(bsp: &BspMap) -> HashMap<usize, glam::Vec3> {
    let mut map = HashMap::new();
    for ent in &bsp.entities {
        if let Some(idx) = ent.inline_model_index()
            && idx > 0
            && let Some(origin) = ent.origin()
            && origin.is_finite()
        {
            map.entry(idx).or_insert(origin);
        }
    }
    map
}

/// Returns the world origin offset (Z-up) for every face index in `bsp.faces`.
fn face_origin_offsets(bsp: &BspMap) -> Vec<glam::Vec3> {
    let mut offsets = vec![glam::Vec3::ZERO; bsp.faces.len()];
    let origins = inline_model_origins_et(bsp);
    for sub in bsp.inline_models() {
        if let Some(&origin) = origins.get(&sub.index)
            && origin != glam::Vec3::ZERO
        {
            for face_idx in sub.face_range {
                if let Some(slot) = offsets.get_mut(face_idx) {
                    *slot = origin;
                }
            }
        }
    }
    offsets
}

/// Computes the world-space Z-up AABB of a face's vertices (shifted by `offset`), for fast
/// per-face point light pre-filtering.
fn face_world_aabb(
    bsp: &BspMap,
    face: &BspFace,
    offset: glam::Vec3,
) -> Option<(glam::Vec3, glam::Vec3)> {
    let verts = bsp.face_vertices(face)?;
    let mut mins = glam::Vec3::splat(f32::INFINITY);
    let mut maxs = glam::Vec3::splat(f32::NEG_INFINITY);
    let mut any = false;
    for v in verts {
        let p = v.position + offset;
        if p.is_finite() {
            mins = mins.min(p);
            maxs = maxs.max(p);
            any = true;
        }
    }
    any.then_some((mins, maxs))
}

/// Pre-filters `lights` to at most [`MAX_LIGHTS_PER_FACE`] nearest overlapping emitters for `aabb`.
fn collect_face_lights(
    aabb: (glam::Vec3, glam::Vec3),
    lights: &[DeluxemapPointLight],
) -> Vec<usize> {
    let (mins, maxs) = aabb;
    let center = (mins + maxs) * 0.5;
    let mut candidates: Vec<(usize, f32)> = Vec::new();
    for (idx, light) in lights.iter().enumerate() {
        let closest = light.origin_et.clamp(mins, maxs);
        let dist_sq = closest.distance_squared(light.origin_et);
        if dist_sq >= light.radius * light.radius {
            continue;
        }
        let center_dist_sq = center.distance_squared(light.origin_et);
        let score = light.intensity * light.luma / (center_dist_sq + 2048.0);
        candidates.push((idx, score));
    }
    if candidates.len() > MAX_LIGHTS_PER_FACE {
        candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
        candidates.truncate(MAX_LIGHTS_PER_FACE);
    }
    candidates.into_iter().map(|(idx, _)| idx).collect()
}

/// Runs 2-pass 8-neighbor gutter dilation inside each tile's pixel bounds so bilinear sampling
/// near lightmap UV island boundaries never bleeds neutral background pixels or adjacent tiles.
fn dilate_page_tile_gutters(
    width: u32,
    height: u32,
    tile_bounds_list: &[(u32, u32, u32, u32)],
    covered: &mut [bool],
    pixels: &mut [u8],
) {
    let w = width as usize;
    let mut next_covered = covered.to_vec();
    let mut next_pixels = pixels.to_vec();

    for _pass in 0..2 {
        next_covered.copy_from_slice(covered);
        next_pixels.copy_from_slice(pixels);
        for &(x0, y0, x1, y1) in tile_bounds_list {
            let x1 = x1.min(width);
            let y1 = y1.min(height);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            for y in y0..y1 {
                for x in x0..x1 {
                    let idx = (y as usize) * w + (x as usize);
                    if covered[idx] {
                        continue;
                    }
                    let mut sum_dir = Vec3::ZERO;
                    let mut sum_d = 0.0_f32;
                    let mut count = 0.0_f32;
                    let ny0 = y.saturating_sub(1).max(y0);
                    let ny1 = (y + 1).min(y1 - 1);
                    let nx0 = x.saturating_sub(1).max(x0);
                    let nx1 = (x + 1).min(x1 - 1);
                    for ny in ny0..=ny1 {
                        for nx in nx0..=nx1 {
                            if nx == x && ny == y {
                                continue;
                            }
                            let nidx = (ny as usize) * w + (nx as usize);
                            if covered[nidx] {
                                let base = nidx * 4;
                                let (dir, d) = decode_deluxemap_texel([
                                    pixels[base],
                                    pixels[base + 1],
                                    pixels[base + 2],
                                    pixels[base + 3],
                                ]);
                                sum_dir += dir;
                                sum_d += d;
                                count += 1.0;
                            }
                        }
                    }
                    if count > 0.0 {
                        let encoded = encode_deluxemap_texel(sum_dir, sum_d / count);
                        let dst = idx * 4;
                        next_pixels[dst..dst + 4].copy_from_slice(&encoded);
                        next_covered[idx] = true;
                    }
                }
            }
        }
        covered.copy_from_slice(&next_covered);
        pixels.copy_from_slice(&next_pixels);
    }
}

/// Synthesizes directional deluxemap atlas pages aligned 1:1 with `lightmaps`.
///
/// Runs deterministically in 3 bounded passes:
/// 1. Rasterize lightmapped faces (planar, mesh, curved patches) into per-page G-buffers.
/// 2. Shade every covered texel via sun visibility, bounded point light LOS, and lightgrid fallback
///    (parallelized across Bevy's [`ComputeTaskPool`] when available).
/// 3. Dilate UV island gutters strictly within each [`LightmapTile`] rect.
#[must_use]
pub fn synthesize_deluxemap_pages(
    bsp: &BspMap,
    clip: &ClipMap,
    shaders: &ShaderLibrary,
    lightmaps: &MapLightmaps,
) -> Vec<DeluxemapPageData> {
    if lightmaps.pages.is_empty() || lightmaps.tiles.is_empty() {
        return Vec::new();
    }

    let page_dims = compute_page_dimensions(lightmaps);
    let page_count = page_dims.len();
    let sun = find_map_sun_light(bsp, shaders);
    let lights = extract_deluxemap_point_lights(bsp);
    let offsets = face_origin_offsets(bsp);

    let mut gbufs: Vec<Vec<TexelSample>> = page_dims
        .iter()
        .map(|&(w, h)| vec![TexelSample::default(); (w as usize) * (h as usize)])
        .collect();
    let mut face_lights: Vec<Vec<usize>> = vec![Vec::new(); bsp.faces.len()];

    // Pass 1: rasterize every lightmapped face into its deluxemap page G-buffer.
    for (face_idx, face) in bsp.faces.iter().enumerate() {
        if matches!(face.face_type, FaceType::Flare | FaceType::Foliage) {
            continue;
        }
        let Some(tile) = lightmaps.tile(face.lightmap_num) else {
            continue;
        };
        if tile.page >= page_count {
            continue;
        }
        if let Ok(shader_idx) = usize::try_from(face.shader_num)
            && let Some(bsp_shader) = bsp.shaders.get(shader_idx)
        {
            let def = shaders.get_or_default_cow(&bsp_shader.name);
            if should_skip_deluxemap_shader(&def) {
                continue;
            }
        }
        let offset = offsets[face_idx];
        if !lights.is_empty()
            && let Some(aabb) = face_world_aabb(bsp, face, offset)
        {
            face_lights[face_idx] = collect_face_lights(aabb, &lights);
        }

        let (page_w, page_h) = page_dims[tile.page];
        let tile_bounds = tile_pixel_bounds(tile, page_w, page_h);
        let gbuf = &mut gbufs[tile.page];
        let f_u32 = face_idx as u32;

        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                let (Some(verts), Some(indices)) =
                    (bsp.face_vertices(face), bsp.face_indices(face))
                else {
                    continue;
                };
                for tri in indices.as_chunks::<3>().0 {
                    let (Ok(i0), Ok(i1), Ok(i2)) = (
                        usize::try_from(tri[0]),
                        usize::try_from(tri[1]),
                        usize::try_from(tri[2]),
                    ) else {
                        continue;
                    };
                    let (Some(v0), Some(v1), Some(v2)) =
                        (verts.get(i0), verts.get(i1), verts.get(i2))
                    else {
                        continue;
                    };
                    rasterize_deluxe_triangle(
                        page_w,
                        page_h,
                        tile,
                        tile_bounds,
                        f_u32,
                        [
                            v0.position + offset,
                            v1.position + offset,
                            v2.position + offset,
                        ],
                        [v0.normal, v1.normal, v2.normal],
                        [v0.uv1, v1.uv1, v2.uv1],
                        gbuf,
                    );
                }
            }
            FaceType::Patch => {
                let Ok(patch) = bsp.tessellate_face(face_idx, DELUXE_PATCH_SUBDIVISIONS) else {
                    continue;
                };
                for tri in patch.indices.as_chunks::<3>().0 {
                    let (Some(v0), Some(v1), Some(v2)) = (
                        patch.vertices.get(tri[0] as usize),
                        patch.vertices.get(tri[1] as usize),
                        patch.vertices.get(tri[2] as usize),
                    ) else {
                        continue;
                    };
                    rasterize_deluxe_triangle(
                        page_w,
                        page_h,
                        tile,
                        tile_bounds,
                        f_u32,
                        [
                            v0.position + offset,
                            v1.position + offset,
                            v2.position + offset,
                        ],
                        [v0.normal, v1.normal, v2.normal],
                        [v0.uv1, v1.uv1, v2.uv1],
                        gbuf,
                    );
                }
            }
            FaceType::Flare | FaceType::Foliage => {}
        }
    }

    // Group tile pixel bounds per page for Pass 3 in-tile gutter dilation.
    let mut page_tile_bounds: Vec<Vec<(u32, u32, u32, u32)>> = vec![Vec::new(); page_count];
    for tile in &lightmaps.tiles {
        if tile.page < page_count {
            let (pw, ph) = page_dims[tile.page];
            page_tile_bounds[tile.page].push(tile_pixel_bounds(*tile, pw, ph));
        }
    }

    // Pass 2 & Pass 3: shade covered texels (parallelized per row block) and dilate tile gutters.
    let sun_ref = sun.as_ref();
    let lights_ref = lights.as_slice();
    let face_lights_ref = face_lights.as_slice();
    let neutral = neutral_deluxemap_texel();

    let mut pages_out = Vec::with_capacity(page_count);
    for (page_idx, (&(width, height), gbuf)) in page_dims.iter().zip(gbufs.iter()).enumerate() {
        let total = (width as usize) * (height as usize);
        let mut pixels = vec![0u8; total * 4];
        let mut covered = vec![false; total];
        for (idx, sample) in gbuf.iter().enumerate() {
            covered[idx] = sample.is_covered();
            let dst = idx * 4;
            pixels[dst..dst + 4].copy_from_slice(&neutral);
        }

        let shade_slice = |start_idx: usize, slice: &mut [u8]| {
            for (local_i, chunk) in slice.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let sample = gbuf[start_idx + local_i];
                if !sample.is_covered() {
                    continue;
                }
                let f_lights = face_lights_ref
                    .get(sample.face_idx as usize)
                    .map_or(&[][..], Vec::as_slice);
                let (dir_bevy, d) = evaluate_surface_deluxemap_sample(
                    glam::Vec3::from_array(sample.pos_et),
                    glam::Vec3::from_array(sample.normal_et),
                    bsp,
                    clip,
                    sun_ref,
                    lights_ref,
                    f_lights,
                );
                chunk.copy_from_slice(&encode_deluxemap_texel(dir_bevy, d));
            }
        };

        if let Some(pool) = ComputeTaskPool::try_get()
            && pool.thread_num() > 1
            && total >= 256
        {
            let workers = pool.thread_num().max(1);
            let texels_per_chunk = total.div_ceil(workers).max(64);
            let bytes_per_chunk = texels_per_chunk * 4;
            let shade_slice = &shade_slice;
            pool.scope(|scope| {
                for (chunk_idx, pixel_chunk) in pixels.chunks_mut(bytes_per_chunk).enumerate() {
                    let start_texel = chunk_idx * texels_per_chunk;
                    scope.spawn(async move {
                        shade_slice(start_texel, pixel_chunk);
                    });
                }
            });
        } else {
            shade_slice(0, &mut pixels);
        }

        dilate_page_tile_gutters(
            width,
            height,
            &page_tile_bounds[page_idx],
            &mut covered,
            &mut pixels,
        );

        pages_out.push(DeluxemapPageData {
            width,
            height,
            pixels,
        });
    }

    pages_out
}

/// Loads (from sidecar or disk cache) or synthesizes the map's deluxemap atlas pages and registers
/// them into `images`.
///
/// Disk sidecars and cache files are accessed ONLY when `homepath` is `Some(path)` with a
/// non-empty path; never falls back to `~/.etgold`.
pub fn build_map_deluxemaps<S: ImageSink + ?Sized>(
    bsp: &BspMap,
    clip: &ClipMap,
    shaders: &ShaderLibrary,
    lightmaps: &MapLightmaps,
    map_name: &str,
    homepath: Option<&Path>,
    images: &mut S,
) -> MapDeluxemaps {
    if lightmaps.pages.is_empty() || lightmaps.tiles.is_empty() {
        return MapDeluxemaps::default();
    }
    let expected_pages = lightmaps.pages.len().min(MAX_DELUXE_PAGES);
    let home = homepath.filter(|p| !p.as_os_str().is_empty());
    let sun = find_map_sun_light(bsp, shaders);
    let bsp_hash = compute_bsp_deluxe_hash(bsp, sun.as_ref(), lightmaps);

    // 1. Optional curated pre-baked sidecar (`<homepath>/etgold_pbr/deluxemaps/`).
    if let Some(home_dir) = home
        && let Some(pages) = load_deluxemap_sidecar(home_dir, map_name, expected_pages)
    {
        let handles = pages
            .into_iter()
            .map(|p| images.add_image(deluxemap_image(p.width, p.height, p.pixels)))
            .collect();
        return MapDeluxemaps {
            pages: handles,
            source: DeluxemapSource::Sidecar,
        };
    }

    // 2. Disk cache (`<homepath>/etgold_cache/deluxemaps/<map>_<hash>.dlm`).
    if let Some(home_dir) = home
        && let Some(pages) = load_deluxemap_cache(home_dir, map_name, bsp_hash, expected_pages)
    {
        let handles = pages
            .into_iter()
            .map(|p| images.add_image(deluxemap_image(p.width, p.height, p.pixels)))
            .collect();
        return MapDeluxemaps {
            pages: handles,
            source: DeluxemapSource::Cache,
        };
    }

    // 3. Load-time synthesis on the background worker thread + atomic cache write.
    let pages = synthesize_deluxemap_pages(bsp, clip, shaders, lightmaps);
    if pages.is_empty() {
        return MapDeluxemaps::default();
    }
    if let Some(home_dir) = home
        && let Err(err) = save_deluxemap_cache(home_dir, map_name, bsp_hash, &pages)
    {
        tracing::debug!(map = %map_name, %err, "failed to persist deluxemap disk cache");
    }
    let handles = pages
        .into_iter()
        .map(|p| images.add_image(deluxemap_image(p.width, p.height, p.pixels)))
        .collect();
    MapDeluxemaps {
        pages: handles,
        source: DeluxemapSource::Synthesized,
    }
}

/// CPU mirror of `q3_deluxemap_diffuse_mod` in `q3_enhanced.wgsl` (Issue #9).
///
/// Mathematically equals `1.0` whenever `n_detail == n_geom` (zero flat-wall brightness shift) or
/// `directionality == 0.0`, while revealing crisp normal-map relief at grazing light angles.
#[must_use]
pub fn deluxemap_diffuse_mod(
    n_geom: Vec3,
    n_detail: Vec3,
    light_dir: Vec3,
    directionality: f32,
) -> f32 {
    let ng = n_geom.normalize_or(Vec3::Y);
    let nd = n_detail.normalize_or(ng);
    let l = light_dir.normalize_or(ng);
    let d = directionality.clamp(0.0, 1.0);
    let ndotl_geom = ng.dot(l).max(0.0);
    let ndotl_detail = nd.dot(l).max(0.0);
    (1.0 + DELUXE_DIFFUSE_MOD_STRENGTH * d * (ndotl_detail - ndotl_geom))
        .clamp(DELUXE_DIFFUSE_MOD_MIN, DELUXE_DIFFUSE_MOD_MAX)
}

/// CPU mirror of `q3_deluxemap_ggx_specular` in `q3_enhanced.wgsl` (Issue #9).
///
/// Evaluates a physically-based Cook-Torrance GGX specular lobe driven by the directional
/// fraction of baked lightmap irradiance `(lightmap_irradiance * d, L, N_detail, V, roughness,
/// metallic, F0)`, keeping rough rock/sand (`roughness >= 0.85`) matte while giving metallic and
/// wet surfaces crisp baked-lamp highlights.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn deluxemap_ggx_specular(
    n_detail: Vec3,
    view_dir: Vec3,
    light_dir: Vec3,
    lightmap_irradiance: Vec3,
    directionality: f32,
    perceptual_roughness: f32,
    metallic: f32,
    base_color: Vec3,
    reflectance: Vec3,
) -> Vec3 {
    let d = directionality.clamp(0.0, 1.0);
    if d <= 1e-4 {
        return Vec3::ZERO;
    }
    let n = n_detail.normalize_or(Vec3::Y);
    let v = view_dir.normalize_or(n);
    let l = light_dir.normalize_or(n);
    let ndotl = n.dot(l).max(0.0);
    if ndotl <= 1e-4 {
        return Vec3::ZERO;
    }
    let ndotv = n.dot(v).max(1e-4);
    let h = (l + v).normalize_or(n);
    let ndoth = n.dot(h).max(0.0);
    let vdoth = v.dot(h).max(0.0);

    let rough = perceptual_roughness.clamp(0.089, 1.0);
    let alpha = (rough * rough).max(DELUXE_SPEC_ALPHA_MIN);
    let alpha2 = alpha * alpha;

    // Trowbridge-Reitz GGX NDF.
    let denom = ndoth * ndoth * (alpha2 - 1.0) + 1.0;
    let ndf = alpha2 / (std::f32::consts::PI * denom * denom).max(1e-6);

    // Height-correlated Smith-GGX visibility term.
    let ggx_v = ndotl * (ndotv * ndotv * (1.0 - alpha2) + alpha2).sqrt();
    let ggx_l = ndotv * (ndotl * ndotl * (1.0 - alpha2) + alpha2).sqrt();
    let vis = 0.5 / (ggx_v + ggx_l).max(1e-5);

    // Schlick Fresnel with Bevy's dielectric F0 = 0.16 * reflectance^2.
    let m = metallic.clamp(0.0, 1.0);
    let f0_dielectric = 0.16 * reflectance * reflectance;
    let f0 = f0_dielectric.lerp(base_color.max(Vec3::ZERO), m);
    let fresnel = f0 + (Vec3::ONE - f0) * (1.0 - vdoth).clamp(0.0, 1.0).powi(5);

    // Gently damp dielectric grazing sheen on very rough matte stone/sand (>= 0.80) while
    // preserving full GGX response on metals and wet/glossy surfaces.
    let rough_t = ((rough - 0.78) / (0.96 - 0.78)).clamp(0.0, 1.0);
    let smooth_rough = rough_t * rough_t * (3.0 - 2.0 * rough_t);
    let matte_damp = 1.0 - smooth_rough * 0.65 * (1.0 - m);

    let radiance =
        lightmap_irradiance.max(Vec3::ZERO) * (d * std::f32::consts::PI * DELUXE_SPEC_SCALE);
    let raw_spec = radiance * fresnel * (ndf * vis * ndotl * matte_damp);
    // Soft highlight cap prevents narrow grazing peaks from creating bloom fireflies.
    raw_spec.min(radiance * 2.5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_bsp::{
        BspBrush, BspBrushSide, BspDrawVert, BspEntity, BspHeader, BspLeaf, BspModel, BspPlane,
        BspShader, BspVisData, LightGrid, LightGridCell, LumpDirEntry,
    };
    use etgold_physics::{CONTENTS_SOLID, SURF_SKY};

    /// Builds a minimal valid `BspMap` with optional solid occluder brushes, a sky ceiling,
    /// entities, and lightgrid cells for deterministic deluxemap unit tests.
    fn make_test_bsp(
        brushes: Vec<(glam::Vec3, glam::Vec3, u32)>,
        entities: Vec<BspEntity>,
        light_grid: LightGrid,
        faces: Vec<BspFace>,
        draw_verts: Vec<BspDrawVert>,
        draw_indexes: Vec<i32>,
    ) -> BspMap {
        let shaders = vec![
            BspShader {
                name: "textures/test/stone".to_owned(),
                surface_flags: 0,
                content_flags: CONTENTS_SOLID as i32,
            },
            BspShader {
                name: "textures/test/sky".to_owned(),
                surface_flags: SURF_SKY as i32,
                content_flags: CONTENTS_SOLID as i32,
            },
        ];
        let mut planes = Vec::new();
        let mut bsp_brushes = Vec::new();
        let mut brush_sides = Vec::new();
        let mut leaf_brushes = Vec::new();

        for (b_idx, (mins, maxs, surf_flags)) in brushes.into_iter().enumerate() {
            let shader_idx = if (surf_flags & SURF_SKY) != 0 { 1 } else { 0 };
            let first_side = brush_sides.len() as i32;
            let side_planes = [
                (glam::Vec3::X, maxs.x),
                (glam::Vec3::NEG_X, -mins.x),
                (glam::Vec3::Y, maxs.y),
                (glam::Vec3::NEG_Y, -mins.y),
                (glam::Vec3::Z, maxs.z),
                (glam::Vec3::NEG_Z, -mins.z),
            ];
            for (normal, dist) in side_planes {
                let plane_num = planes.len() as i32;
                planes.push(BspPlane { normal, dist });
                brush_sides.push(BspBrushSide {
                    plane_num,
                    shader_num: shader_idx,
                });
            }
            bsp_brushes.push(BspBrush {
                first_side,
                num_sides: 6,
                shader_num: shader_idx,
            });
            leaf_brushes.push(b_idx as i32);
        }

        let num_faces = faces.len() as i32;
        let num_brushes = bsp_brushes.len() as i32;
        BspMap {
            header: BspHeader {
                magic: *b"IBSP",
                version: 47,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; 17],
            },
            entities,
            shaders,
            planes,
            nodes: Vec::new(),
            leaves: vec![BspLeaf {
                cluster: 0,
                area: 0,
                mins: [-2048, -2048, -2048],
                maxs: [2048, 2048, 2048],
                first_leaf_face: 0,
                num_leaf_faces: num_faces,
                first_leaf_brush: 0,
                num_leaf_brushes: num_brushes,
            }],
            leaf_faces: (0..num_faces).collect(),
            leaf_brushes,
            models: vec![BspModel {
                mins: glam::Vec3::splat(-2048.0),
                maxs: glam::Vec3::splat(2048.0),
                first_face: 0,
                num_faces,
                first_brush: 0,
                num_brushes,
            }],
            brushes: bsp_brushes,
            brush_sides,
            draw_verts,
            draw_indexes,
            fogs: Vec::new(),
            faces,
            lightmaps: Vec::new(),
            light_grid,
            vis_data: BspVisData {
                num_vecs: 0,
                vec_size: 0,
                vecs: Vec::new(),
            },
        }
    }

    fn make_entity(pairs: &[(&str, &str)]) -> BspEntity {
        let mut properties = std::collections::HashMap::new();
        for &(k, v) in pairs {
            properties.insert(k.to_owned(), v.to_owned());
        }
        BspEntity { properties }
    }

    #[test]
    fn encode_decode_deluxemap_texel_roundtrip() {
        let cases = [
            (Vec3::X, 1.0),
            (Vec3::Y, 0.0),
            (Vec3::NEG_Z, 0.5),
            (Vec3::new(0.6, 0.7, -0.387).normalize(), 0.82),
            (Vec3::new(-0.3, -0.4, 0.866).normalize(), 0.35),
        ];
        for (dir, d) in cases {
            let encoded = encode_deluxemap_texel(dir, d);
            let (dec_dir, dec_d) = decode_deluxemap_texel(encoded);
            assert!(
                dec_dir.dot(dir) > 0.999,
                "direction roundtrip drift for {dir:?}: got {dec_dir:?}"
            );
            assert!(
                (dec_d - d).abs() < 0.01,
                "directionality roundtrip drift for {d}: got {dec_d}"
            );
        }

        // Degenerate/NaN inputs fall back cleanly to +Y with clamped directionality.
        let bad = encode_deluxemap_texel(Vec3::ZERO, f32::NAN);
        assert_eq!(bad, neutral_deluxemap_texel());
        let (dec_dir, dec_d) = decode_deluxemap_texel(neutral_deluxemap_texel());
        assert!(dec_dir.dot(Vec3::Y) > 0.999);
        assert_eq!(dec_d, 0.0);
    }

    #[test]
    fn sun_visibility_vs_shadowed_wall() {
        // Place a solid occluder roof above x in [-200, 200], y in [-200, 200], z in [120, 160].
        let bsp = make_test_bsp(
            vec![(
                glam::Vec3::new(-200.0, -200.0, 120.0),
                glam::Vec3::new(200.0, 200.0, 160.0),
                0,
            )],
            Vec::new(),
            LightGrid::empty(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let clip = ClipMap::from_bsp(&bsp);
        let sun = SunLightDef {
            color: glam::Vec3::ONE,
            intensity: 180.0,
            yaw_deg: 0.0,
            pitch_deg: 45.0,
            deviance: None,
            samples: None,
        };
        let expected_sun_bevy = et_to_bevy_normal(sun.sun_direction_zup());

        // Sunlit ground point outside the roof (x = 400): clear line of sight to sun.
        let (lit_dir, lit_d) = evaluate_surface_deluxemap_sample(
            glam::Vec3::new(400.0, 0.0, 0.0),
            glam::Vec3::Z,
            &bsp,
            &clip,
            Some(&sun),
            &[],
            &[],
        );
        assert!(
            lit_dir.dot(expected_sun_bevy) > 0.99,
            "sunlit floor should point toward sun: got {lit_dir:?}, expected {expected_sun_bevy:?}"
        );
        assert!(
            lit_d > 0.85,
            "sunlit floor should have strong directionality, got {lit_d}"
        );

        // Shadowed floor point directly under the solid roof (x = 0, y = 0, z = 0).
        let (_shad_dir, shad_d) = evaluate_surface_deluxemap_sample(
            glam::Vec3::new(0.0, 0.0, 0.0),
            glam::Vec3::Z,
            &bsp,
            &clip,
            Some(&sun),
            &[],
            &[],
        );
        assert!(
            shad_d < 0.05,
            "shadowed floor under roof without other lights must have ~0 directionality: {shad_d}"
        );
    }

    #[test]
    fn point_light_dominance_and_occlusion() {
        // Solid dividing wall at x in [-10, 10], y in [-256, 256], z in [-64, 256].
        let lights_ents = vec![
            make_entity(&[
                ("classname", "light"),
                ("origin", "128 0 64"),
                ("light", "300"),
            ]),
            make_entity(&[
                ("classname", "light"),
                ("origin", "-128 0 64"),
                ("light", "600"),
            ]),
        ];
        let bsp = make_test_bsp(
            vec![(
                glam::Vec3::new(-10.0, -256.0, -64.0),
                glam::Vec3::new(10.0, 256.0, 256.0),
                0,
            )],
            lights_ents,
            LightGrid::empty(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let clip = ClipMap::from_bsp(&bsp);
        let lights = extract_deluxemap_point_lights(&bsp);
        assert_eq!(lights.len(), 2);

        // Floor point on the +X side (x = 64, y = 0, z = 0) can see light[0] at (128, 0, 64),
        // while the brighter light[1] at (-128, 0, 64) is occluded by the solid wall!
        let (dir_bevy, d) = evaluate_surface_deluxemap_sample(
            glam::Vec3::new(64.0, 0.0, 0.0),
            glam::Vec3::Z,
            &bsp,
            &clip,
            None,
            &lights,
            &[0, 1],
        );
        let expected_et =
            (glam::Vec3::new(128.0, 0.0, 64.0) - glam::Vec3::new(64.0, 0.0, 2.0)).normalize();
        let expected_bevy = et_to_bevy_normal(expected_et);
        assert!(
            dir_bevy.dot(expected_bevy) > 0.99,
            "visible +X lamp should dominate occluded -X lamp: {dir_bevy:?} vs {expected_bevy:?}"
        );
        assert!(
            d > 0.7,
            "nearby indoor lamp should produce strong directionality, got {d}"
        );
    }

    #[test]
    fn lightgrid_fallback_populates_direction_when_no_explicit_lights() {
        // Lightgrid cell pointing along +X (lat = 64 -> sin=1, cos=0; lng = 0 -> cos=1, sin=0).
        let cell = LightGridCell {
            ambient: [40, 40, 40],
            directed: [200, 180, 160],
            lat_long: [64, 0],
        };
        let grid = LightGrid {
            origin: glam::Vec3::splat(-128.0),
            cell_size: glam::Vec3::splat(64.0),
            bounds: [4, 4, 4],
            cells: vec![cell; 64],
        };
        let bsp = make_test_bsp(
            Vec::new(),
            Vec::new(),
            grid,
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let clip = ClipMap::from_bsp(&bsp);

        // Wall facing +X at origin with no sun and no point lights: falls back to lightgrid +X.
        let (dir_bevy, d) = evaluate_surface_deluxemap_sample(
            glam::Vec3::ZERO,
            glam::Vec3::X,
            &bsp,
            &clip,
            None,
            &[],
            &[],
        );
        let expected_bevy = et_to_bevy_normal(glam::Vec3::X);
        assert!(
            dir_bevy.dot(expected_bevy) > 0.98,
            "expected lightgrid +X fallback, got {dir_bevy:?}"
        );
        assert!(
            d > 0.5,
            "strong directed lightgrid should yield noticeable directionality, got {d}"
        );
    }

    #[test]
    fn dlm_cache_roundtrip_and_corrupt_rejection() {
        let pages = vec![DeluxemapPageData {
            width: 4,
            height: 4,
            pixels: (0..16)
                .flat_map(|i| {
                    encode_deluxemap_texel(
                        Vec3::new(i as f32 * 0.1 - 0.8, 0.7, 0.2).normalize(),
                        (i as f32) / 15.0,
                    )
                })
                .collect(),
        }];
        let hash = 0x1234_5678_9abc_def0_u64;
        let encoded = encode_dlm_bytes(hash, &pages);

        // Exact roundtrip.
        let decoded = decode_dlm_bytes(&encoded, Some(hash), 1).expect("valid decode");
        assert_eq!(decoded, pages);

        // Wrong hash rejected.
        assert!(decode_dlm_bytes(&encoded, Some(hash ^ 1), 1).is_none());
        // Wrong page count rejected.
        assert!(decode_dlm_bytes(&encoded, Some(hash), 2).is_none());
        // Truncated rejected.
        assert!(decode_dlm_bytes(&encoded[..encoded.len() - 1], Some(hash), 1).is_none());
        // Bit flip rejected by trailing SHA-256 checksum.
        let mut flipped = encoded.clone();
        flipped[30] ^= 0xFF;
        assert!(decode_dlm_bytes(&flipped, Some(hash), 1).is_none());
        // Bad magic rejected.
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert!(decode_dlm_bytes(&bad_magic, None, 1).is_none());

        // Disk cache roundtrip inside an isolated temp directory (never touches ~/.etgold).
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp_home = std::env::temp_dir().join(format!("etgold_deluxe_test_{unique}"));
        let saved =
            save_deluxemap_cache(&tmp_home, "maps/oasis.bsp", hash, &pages).expect("save cache");
        assert!(saved.is_file());
        let loaded =
            load_deluxemap_cache(&tmp_home, "maps/oasis.bsp", hash, 1).expect("load cache");
        assert_eq!(loaded, pages);

        // Sidecar PNG override test.
        let sidecar_dir = tmp_home.join(DELUXE_SIDECAR_SUBDIR);
        std::fs::create_dir_all(&sidecar_dir).expect("mkdir sidecar");
        let sidecar_png = sidecar_dir.join("oasis_deluxe.png");
        let img = image::RgbaImage::from_raw(4, 4, pages[0].pixels.clone()).expect("rgba");
        img.save(&sidecar_png).expect("save png sidecar");
        let from_sidecar =
            load_deluxemap_sidecar(&tmp_home, "maps/oasis.bsp", 1).expect("load png sidecar");
        assert_eq!(from_sidecar, pages);

        let _ = std::fs::remove_dir_all(&tmp_home);
    }

    #[test]
    fn zero_flat_shift_and_ggx_metallic_vs_matte_stone() {
        let n_geom = Vec3::Y;
        let l_grazing = Vec3::new(0.9, 0.3, 0.0).normalize();
        // Flat normal (N_detail == N_geom) MUST produce exact 1.0 diffuse modulation.
        let flat_mod = deluxemap_diffuse_mod(n_geom, n_geom, l_grazing, 0.9);
        assert!(
            (flat_mod - 1.0).abs() < 1e-6,
            "flat normal must not shift brightness, got {flat_mod}"
        );
        // Zero directionality MUST produce exact 1.0 even with a tilted detail normal.
        let tilted_toward = Vec3::new(0.5, 0.866, 0.0).normalize();
        assert!((deluxemap_diffuse_mod(n_geom, tilted_toward, l_grazing, 0.0) - 1.0).abs() < 1e-6);

        // Grazing sunlight on stone bevel: facing sun brightens, facing away darkens.
        let tilted_away = Vec3::new(-0.5, 0.866, 0.0).normalize();
        let mod_lit = deluxemap_diffuse_mod(n_geom, tilted_toward, l_grazing, 0.85);
        let mod_shadow = deluxemap_diffuse_mod(n_geom, tilted_away, l_grazing, 0.85);
        assert!(
            mod_lit > 1.25,
            "sun-facing brick bevel should brighten: {mod_lit}"
        );
        assert!(
            mod_shadow < 0.80,
            "away-facing brick bevel should darken: {mod_shadow}"
        );

        // GGX specular at the mirror reflection half-vector: smooth metal & wet stone glint
        // brightly, while rough sandstone stays matte.
        let v = Vec3::new(-0.6, 0.8, 0.0).normalize();
        let l = Vec3::new(0.6, 0.8, 0.0).normalize();
        let lm = Vec3::splat(0.65);

        let spec_metal = deluxemap_ggx_specular(
            Vec3::Y,
            v,
            l,
            lm,
            0.85,
            0.32,
            0.85,
            Vec3::splat(0.6),
            Vec3::splat(0.5),
        );
        let spec_wet_stone = deluxemap_ggx_specular(
            Vec3::Y,
            v,
            l,
            lm,
            0.85,
            0.22,
            0.0,
            Vec3::splat(0.4),
            Vec3::splat(0.65),
        );
        let spec_rough_stone = deluxemap_ggx_specular(
            Vec3::Y,
            v,
            l,
            lm,
            0.85,
            0.90,
            0.0,
            Vec3::splat(0.5),
            Vec3::splat(0.5),
        );
        assert!(
            spec_metal.x > 0.4,
            "smooth metal should produce strong baked GGX highlight, got {spec_metal:?}"
        );
        assert!(
            spec_wet_stone.x > 0.2,
            "wet stone should produce clear baked GGX highlight, got {spec_wet_stone:?}"
        );
        assert!(
            spec_rough_stone.x < 0.01,
            "rough stone must stay matte, got {spec_rough_stone:?}"
        );
    }

    #[test]
    fn synthesize_pages_rasterizes_planar_face_and_respects_none_homepath() {
        let verts = vec![
            BspDrawVert {
                position: glam::Vec3::new(0.0, 0.0, 0.0),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::new(0.1, 0.1),
                normal: glam::Vec3::Z,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(256.0, 0.0, 0.0),
                uv0: glam::Vec2::X,
                uv1: glam::Vec2::new(0.9, 0.1),
                normal: glam::Vec3::Z,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(256.0, 256.0, 0.0),
                uv0: glam::Vec2::ONE,
                uv1: glam::Vec2::new(0.9, 0.9),
                normal: glam::Vec3::Z,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(0.0, 256.0, 0.0),
                uv0: glam::Vec2::Y,
                uv1: glam::Vec2::new(0.1, 0.9),
                normal: glam::Vec3::Z,
                color: [255; 4],
            },
        ];
        let face = BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert: 0,
            num_verts: 4,
            first_index: 0,
            num_indexes: 6,
            lightmap_num: 0,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 128,
            lightmap_height: 128,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
            patch_width: 0,
            patch_height: 0,
        };
        let bsp = make_test_bsp(
            Vec::new(),
            vec![make_entity(&[
                ("classname", "light"),
                ("origin", "128 128 96"),
                ("light", "350"),
            ])],
            LightGrid::empty(),
            vec![face],
            verts,
            vec![0, 1, 2, 0, 2, 3],
        );
        let clip = ClipMap::from_bsp(&bsp);
        let shaders = ShaderLibrary::new();
        let mut images = Assets::<Image>::default();
        let lm_handle = images.add(Image::default());
        let lightmaps = MapLightmaps {
            pages: vec![lm_handle],
            tiles: vec![LightmapTile {
                page: 0,
                uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                inset: LightmapTile::half_texel_inset(128, 128),
            }],
        };

        let deluxemaps = build_map_deluxemaps(
            &bsp,
            &clip,
            &shaders,
            &lightmaps,
            "maps/test_room.bsp",
            None,
            &mut images,
        );
        assert_eq!(deluxemaps.source, DeluxemapSource::Synthesized);
        assert_eq!(deluxemaps.len(), 1);
        let img = images
            .get(deluxemaps.page(0).expect("page 0"))
            .expect("uploaded image");
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba8Unorm);
        // Center texel directly beneath the lamp at (128, 128, 96) must point +Y in Bevy space.
        let w = img.texture_descriptor.size.width as usize;
        let h = img.texture_descriptor.size.height as usize;
        let center = ((h / 2) * w + (w / 2)) * 4;
        let data = img.data.as_ref().expect("image bytes");
        let (dir, d) = decode_deluxemap_texel([
            data[center],
            data[center + 1],
            data[center + 2],
            data[center + 3],
        ]);
        assert!(
            dir.dot(Vec3::Y) > 0.95,
            "center under overhead lamp should point +Y, got {dir:?}"
        );
        assert!(
            d > 0.6,
            "center under overhead lamp should be strongly directional, got {d}"
        );
    }
}
