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

use std::path::Path;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::BspMap;
use etgold_physics::ClipMap;
use etgold_shader::ShaderLibrary;

use super::bsp_loader::ImageSink;
use super::lighting::{MapLightmaps, find_map_sun_light};

mod cache;
mod synth;
use cache::{
    compute_bsp_deluxe_hash, load_deluxemap_cache, load_deluxemap_sidecar, save_deluxemap_cache,
};
use synth::synthesize_deluxemap_pages;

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
    // Linear clamp-to-edge.
    image.sampler = ImageSampler::linear();
    image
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

#[cfg(test)]
mod tests;
