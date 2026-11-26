//! Visual Lab map-derived runtime assets: [`VisualLabRuntimeAssets`], adaptive Bezier patch
//! tessellation (`#199`), the local cosmetic PBR sidecar loader (`#202`), sky-derived IBL cubemap
//! synthesis (`#188`), the `SkyCeilingMap` GPU texture (`#194`) and the per-map refresh system.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{
    Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension,
};
use etgold_bsp::{BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};
use etgold_shader::normalize_shader_name;
use etgold_shader::sky::skybox_face_paths;
use image::{ImageFormat, RgbaImage};

use super::{IblProbeMode, VisualLabConfig, VisualLabDiagnostics, canonical_map_stem};
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource, decode_rgba_from_vfs};
use crate::render::coords::et_to_bevy_normal;
use crate::render::fog::GlobalFogState;
use crate::render::lighting::{f32_to_f16_bits, find_map_sun_light};
use crate::render::presets::RenderSettings;
use crate::render::sky::{SkyPortalState, select_sky_shader};
use crate::vfx::{SkyCeilingMap, WeatherConfig, WeatherKind};

/// Projected patch vertex budget ceiling for adaptive Bezier tessellation (`#199`).
pub const MAX_ADAPTIVE_PATCH_VERTICES: usize = 250_000;

/// Allowed cosmetic-only PBR sidecar suffixes (`#202`). Never includes diffuse or alpha overrides.
pub const ALLOWED_PBR_SIDECAR_SUFFIXES: [&str; 4] = ["_n", "_r", "_m", "_h"];

/// Subdirectory under `fs_homepath` scanned for user-installed cosmetic PBR sidecar packs (`#202`).
pub const PBR_SIDECAR_SUBDIR: &str = "etgold_pbr";

/// Runtime GPU textures and metadata owned by Visual Lab across the active map.
#[derive(Resource, Debug, Clone)]
pub struct VisualLabRuntimeAssets {
    /// Synthesized sky cubemap for `GeneratedEnvironmentMapLight` (`#188`).
    pub ibl_cubemap: Option<Handle<Image>>,
    /// Which probe mode produced [`Self::ibl_cubemap`].
    pub ibl_mode: IblProbeMode,
    /// Map-matched sky reflection tint (linear RGB) for water Fresnel (`#188`).
    pub sky_reflect_tint: Vec3,
    /// Map-matched horizon haze tint (linear RGB) for sky atmosphere blending (`#201`).
    pub sky_horizon_tint: Vec3,
    /// Whether the loaded map defines an explicit `q3map_sun` / `q3map_sunExt`.
    pub has_sun: bool,
    /// Normalized direction toward the sun in Bevy Y-up space.
    pub sun_dir_bevy: Vec3,
    /// Normalized direction toward the sun in ET Z-up space.
    pub sun_dir_et: Vec3,
    /// Sun colour (linear RGB).
    pub sun_color_linear: Vec3,
    /// Uploaded `SkyCeilingMap` `Rgba16Float` texture (`#194`).
    pub ceiling_texture: Option<Handle<Image>>,
    /// `(origin_x, origin_z, inv_world_width, inv_world_depth)` for `ceiling_texture`.
    pub ceiling_bounds: Vec4,
    /// Whether `ceiling_texture` contains valid shelter heights for the loaded map.
    pub ceiling_valid: bool,
    /// Fallback 1x1 white height texture (`r = 0.5`) so POM/ceiling bindings stay valid.
    pub neutral_fallback: Option<Handle<Image>>,
    /// Active volumetric `FogVolume` entity (`#190`).
    pub volumetric_volume: Option<Entity>,
    /// Local cosmetic PBR sidecar root directory (`<homepath>/etgold_pbr`, `#202`).
    pub sidecar_dir: Option<PathBuf>,
    /// Count of cosmetic PBR sidecar textures resolved on the current map (`#202`).
    pub sidecar_hits: usize,
    /// Map world bounds in Bevy space (used to size `FogVolume`).
    pub world_center_bevy: Vec3,
    pub world_extents_bevy: Vec3,
}

impl Default for VisualLabRuntimeAssets {
    fn default() -> Self {
        Self {
            ibl_cubemap: None,
            ibl_mode: IblProbeMode::Off,
            sky_reflect_tint: Vec3::new(0.55, 0.72, 0.88),
            sky_horizon_tint: Vec3::new(0.55, 0.65, 0.78),
            has_sun: false,
            sun_dir_bevy: Vec3::new(0.4, 0.85, 0.35).normalize(),
            sun_dir_et: Vec3::new(0.45, 0.35, 0.82).normalize(),
            sun_color_linear: Vec3::ONE,
            ceiling_texture: None,
            ceiling_bounds: Vec4::ZERO,
            ceiling_valid: false,
            neutral_fallback: None,
            volumetric_volume: None,
            sidecar_dir: None,
            sidecar_hits: 0,
            world_center_bevy: Vec3::ZERO,
            world_extents_bevy: Vec3::splat(4096.0),
        }
    }
}

/// Computes a safe visual-only Bezier patch subdivision level for `bsp` given
/// `r_expPatchSubdivisions` (`0` = stock `DEFAULT_PATCH_SUBDIVISIONS`, `1` = 1.5x, `2` = 2x).
///
/// Caps the subdivision level automatically on patch-heavy custom maps so projected vertex count
/// stays within [`MAX_ADAPTIVE_PATCH_VERTICES`], preventing OOM or map-load stalls. Never affects
/// `etgold-physics::ClipMap` collision tessellation.
#[must_use]
pub fn adaptive_patch_subdivisions(bsp: &BspMap, tier: u8) -> usize {
    let base = DEFAULT_PATCH_SUBDIVISIONS.max(1);
    let desired = match tier {
        0 => return base,
        1 => (base * 3).div_ceil(2),
        _ => base * 2,
    };

    // Estimate total 3x3 Bezier sub-patches across all Patch faces in the BSP.
    let mut subpatch_count: usize = 0;
    for face in &bsp.faces {
        if face.face_type != FaceType::Patch {
            continue;
        }
        let w = usize::try_from(face.patch_width).unwrap_or(0);
        let h = usize::try_from(face.patch_height).unwrap_or(0);
        if w >= 3 && h >= 3 {
            subpatch_count = subpatch_count.saturating_add(((w - 1) / 2) * ((h - 1) / 2));
        }
    }
    if subpatch_count == 0 {
        return desired;
    }

    let mut level = desired;
    while level > base {
        let verts_per_subpatch = (level + 1).saturating_mul(level + 1);
        let projected = subpatch_count.saturating_mul(verts_per_subpatch);
        if projected <= MAX_ADAPTIVE_PATCH_VERTICES {
            break;
        }
        level -= 1;
    }
    level.max(base)
}

/// Resolves an optional user-installed cosmetic PBR sidecar texture (`_n`, `_r`, `_m`, `_h`)
/// from `<homepath>/etgold_pbr/` outside the `sv_pure 1` VFS `.pk3` manifest.
///
/// Rejects any non-cosmetic suffix, absolute paths, or `..` traversal components.
#[must_use]
pub fn resolve_cosmetic_sidecar_image(
    sidecar_root: &Path,
    texture_path: &str,
    suffix: &str,
) -> Option<RgbaImage> {
    if !ALLOWED_PBR_SIDECAR_SUFFIXES.contains(&suffix) {
        return None;
    }
    let normalized = normalize_shader_name(texture_path);
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.contains("..")
        || normalized.contains(':')
    {
        return None;
    }

    const EXTS: [&str; 4] = ["png", "tga", "jpg", "dds"];
    for ext in EXTS {
        let rel = format!("{normalized}{suffix}.{ext}");
        let full = sidecar_root.join(&rel);
        let Ok(bytes) = std::fs::read(&full) else {
            continue;
        };
        if let Some(fmt) = ImageFormat::from_extension(ext)
            && let Ok(img) = image::load_from_memory_with_format(&bytes, fmt)
        {
            return Some(img.to_rgba8());
        }
        if let Ok(img) = image::load_from_memory(&bytes) {
            return Some(img.to_rgba8());
        }
    }
    None
}

/// Power-of-two edge size for runtime sky IBL cubemaps (fast CPU build + GPU prefiltering).
const IBL_CUBEMAP_FACE_SIZE: u32 = 32;

fn srgb_u8_to_linear(v: u8) -> f32 {
    let x = f32::from(v) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    let x = v.clamp(0.0, 1.0);
    let s = if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Evaluates the direction vector in Bevy Y-up space for cubemap `layer` (`0..6`:
/// `+X, -X, +Y, -Y, +Z, -Z`) and face UV `(u, v)` in `[-1, 1]`.
#[inline]
fn cubemap_layer_dir_bevy(layer: usize, u: f32, v: f32) -> Vec3 {
    let raw = match layer {
        0 => Vec3::new(1.0, -v, -u),  // +X
        1 => Vec3::new(-1.0, -v, u),  // -X
        2 => Vec3::new(u, 1.0, v),    // +Y
        3 => Vec3::new(u, -1.0, -v),  // -Y
        4 => Vec3::new(u, -v, 1.0),   // +Z
        _ => Vec3::new(-u, -v, -1.0), // -Z
    };
    raw.normalize_or_zero()
}

/// Samples the 6-face ET Z-up farbox array (in `SKYBOX_SUFFIXES` order:
/// `rt, bk, lf, ft, up, dn`) for a direction vector in ET Z-up space.
fn sample_et_farbox(faces: &[Option<RgbaImage>; 6], dir_et: Vec3) -> Vec3 {
    let d = dir_et.normalize_or_zero();
    let a = d.abs();
    let (side, s, t) = if a.x >= a.y && a.x >= a.z {
        if d.x > 0.0 {
            (0usize, -d.y / a.x, d.z / a.x)
        } else {
            (1usize, d.y / a.x, d.z / a.x)
        }
    } else if a.y >= a.z {
        if d.y > 0.0 {
            (2usize, d.x / a.y, d.z / a.y)
        } else {
            (3usize, -d.x / a.y, d.z / a.y)
        }
    } else if d.z < 0.0 {
        (5usize, -d.y / a.z, d.x / a.z)
    } else {
        (4usize, -d.y / a.z, -d.x / a.z)
    };
    // Match `q3_sky.wgsl::sky_farbox_uv` (`sky_texorder`: swap sides 1 and 2).
    let image_idx = match side {
        1 => 2,
        2 => 1,
        other => other,
    };
    let Some(img) = faces.get(image_idx).and_then(Option::as_ref) else {
        return Vec3::splat(0.18);
    };
    let u = ((s + 1.0) * 0.5).clamp(0.0, 1.0);
    let v = (1.0 - (t + 1.0) * 0.5).clamp(0.0, 1.0);
    let px = ((u * (img.width().saturating_sub(1)) as f32).round() as u32)
        .min(img.width().saturating_sub(1));
    let py = ((v * (img.height().saturating_sub(1)) as f32).round() as u32)
        .min(img.height().saturating_sub(1));
    let p = img.get_pixel(px, py);
    Vec3::new(
        srgb_u8_to_linear(p[0]),
        srgb_u8_to_linear(p[1]),
        srgb_u8_to_linear(p[2]),
    )
}

fn finalize_cubemap_image(data: Vec<u8>, size: u32, label: &str) -> Image {
    let mut image = Image::new(
        Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 6,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.texture_view_descriptor = Some(TextureViewDescriptor {
        dimension: Some(TextureViewDimension::Cube),
        ..default()
    });
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some(label.to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..default()
    });
    image
}

/// Builds a 6-layer Bevy Y-up cubemap [`Image`] from an ET `skyParms` farbox, returning
/// `(cubemap_image, avg_upper_sky_linear, avg_horizon_linear)`.
#[must_use]
pub fn build_sky_ibl_cubemap_from_farbox(
    faces: &[Option<RgbaImage>; 6],
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
) -> Option<(Image, Vec3, Vec3)> {
    if faces.iter().all(Option::is_none) {
        return None;
    }
    let size = IBL_CUBEMAP_FACE_SIZE;
    let mut bytes = Vec::with_capacity((size * size * 6 * 4) as usize);
    let mut upper_sum = Vec3::ZERO;
    let mut upper_count = 0.0_f32;
    let mut horizon_sum = Vec3::ZERO;
    let mut horizon_count = 0.0_f32;

    for layer in 0..6 {
        for y in 0..size {
            let v = ((y as f32 + 0.5) / size as f32) * 2.0 - 1.0;
            for x in 0..size {
                let u = ((x as f32 + 0.5) / size as f32) * 2.0 - 1.0;
                let dir_bevy = cubemap_layer_dir_bevy(layer, u, v);
                let dir_et = Vec3::new(dir_bevy.x, -dir_bevy.z, dir_bevy.y);
                let mut col = sample_et_farbox(faces, dir_et);
                if let Some(sun) = sun_dir_bevy {
                    let lobe = dir_bevy.dot(sun).max(0.0).powf(48.0);
                    col += sun_color_linear * lobe * 0.65;
                }
                if dir_bevy.y > 0.15 {
                    upper_sum += col;
                    upper_count += 1.0;
                }
                if dir_bevy.y.abs() <= 0.2 {
                    horizon_sum += col;
                    horizon_count += 1.0;
                }
                bytes.extend_from_slice(&[
                    linear_to_srgb_u8(col.x),
                    linear_to_srgb_u8(col.y),
                    linear_to_srgb_u8(col.z),
                    255,
                ]);
            }
        }
    }

    let sky_tint = if upper_count > 0.0 {
        (upper_sum / upper_count).clamp(Vec3::splat(0.04), Vec3::ONE)
    } else {
        Vec3::new(0.45, 0.55, 0.68)
    };
    let horizon_tint = if horizon_count > 0.0 {
        (horizon_sum / horizon_count).clamp(Vec3::splat(0.04), Vec3::ONE)
    } else {
        sky_tint
    };
    Some((
        finalize_cubemap_image(bytes, size, "etgold_sky_ibl_farbox"),
        sky_tint,
        horizon_tint,
    ))
}

/// Builds a conservative fallback hemisphere cubemap for custom maps that lack a 6-face farbox
/// (indoor-only maps, cloud-only skies, or `CS_SKYBOXORG` sky portals).
#[must_use]
pub fn build_fallback_hemisphere_cubemap(
    zenith_linear: Vec3,
    horizon_linear: Vec3,
    ground_linear: Vec3,
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
) -> (Image, Vec3) {
    let size = IBL_CUBEMAP_FACE_SIZE;
    let mut bytes = Vec::with_capacity((size * size * 6 * 4) as usize);

    for layer in 0..6 {
        for y in 0..size {
            let v = ((y as f32 + 0.5) / size as f32) * 2.0 - 1.0;
            for x in 0..size {
                let u = ((x as f32 + 0.5) / size as f32) * 2.0 - 1.0;
                let dir = cubemap_layer_dir_bevy(layer, u, v);
                let mut col = if dir.y >= 0.0 {
                    horizon_linear.lerp(zenith_linear, dir.y.powf(0.65))
                } else {
                    horizon_linear.lerp(ground_linear, (-dir.y).powf(0.5))
                };
                if let Some(sun) = sun_dir_bevy {
                    let lobe = dir.dot(sun).max(0.0).powf(32.0);
                    col += sun_color_linear * lobe * 0.45;
                }
                bytes.extend_from_slice(&[
                    linear_to_srgb_u8(col.x),
                    linear_to_srgb_u8(col.y),
                    linear_to_srgb_u8(col.z),
                    255,
                ]);
            }
        }
    }

    let sky_tint = horizon_linear
        .lerp(zenith_linear, 0.5)
        .clamp(Vec3::splat(0.04), Vec3::ONE);
    (
        finalize_cubemap_image(bytes, size, "etgold_sky_ibl_fallback"),
        sky_tint,
    )
}

/// Encodes a [`SkyCeilingMap`] into a universally filterable `Rgba16Float` GPU texture (`#194`):
/// `R = ceiling_y` (Bevy Y-up), `G = 1.0` when valid (`0.0` when open sky / unknown).
#[must_use]
pub fn build_sky_ceiling_gpu_texture(ceiling: &SkyCeilingMap) -> Option<(Image, Vec4)> {
    let (width, depth, origin_x, origin_z, cell_size, heights) = ceiling.raw_grid()?;
    if width == 0 || depth == 0 || heights.len() != width * depth {
        return None;
    }
    let any_valid = heights.iter().any(|h| h.is_finite());
    if !any_valid {
        return None;
    }

    let mut bytes = Vec::with_capacity(width * depth * 8);
    let zero_f16 = f32_to_f16_bits(0.0).to_le_bytes();
    let one_f16 = f32_to_f16_bits(1.0).to_le_bytes();
    for &h in heights {
        if h.is_finite() {
            bytes.extend_from_slice(&f32_to_f16_bits(h.clamp(-60_000.0, 60_000.0)).to_le_bytes());
            bytes.extend_from_slice(&one_f16);
        } else {
            bytes.extend_from_slice(&zero_f16);
            bytes.extend_from_slice(&zero_f16);
        }
        bytes.extend_from_slice(&zero_f16);
        bytes.extend_from_slice(&one_f16);
    }

    let mut image = Image::new(
        Extent3d {
            width: width as u32,
            height: depth as u32,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("etgold_sky_ceiling_map".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Nearest,
        ..default()
    });

    let world_w = (width as f32 * cell_size).max(1.0);
    let world_d = (depth as f32 * cell_size).max(1.0);
    let bounds = Vec4::new(origin_x, origin_z, 1.0 / world_w, 1.0 / world_d);
    Some((image, bounds))
}

/// Ensures the 1x1 neutral fallback texture (`r=128, g=128, b=128, a=255`) exists.
pub fn ensure_neutral_fallback_image(
    runtime: &mut VisualLabRuntimeAssets,
    images: &mut Assets<Image>,
) -> Handle<Image> {
    if let Some(h) = &runtime.neutral_fallback {
        return h.clone();
    }
    let mut image = Image::new(
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        vec![128, 128, 128, 255],
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("etgold_visual_lab_neutral".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    let handle = images.add(image);
    runtime.neutral_fallback = Some(handle.clone());
    handle
}

/// Estimates an average linear ambient tint from a map's BSP lightgrid (used to keep fallback IBL
/// dark and realistic on indoor/night custom maps).
fn average_lightgrid_linear(bsp: &BspMap) -> Option<Vec3> {
    if bsp.light_grid.cells.is_empty() {
        return None;
    }
    let step = (bsp.light_grid.cells.len() / 256).max(1);
    let mut sum = Vec3::ZERO;
    let mut count = 0.0_f32;
    for cell in bsp.light_grid.cells.iter().step_by(step) {
        let amb = Vec3::new(
            srgb_u8_to_linear(cell.ambient[0]),
            srgb_u8_to_linear(cell.ambient[1]),
            srgb_u8_to_linear(cell.ambient[2]),
        );
        let dir = Vec3::new(
            srgb_u8_to_linear(cell.directed[0]),
            srgb_u8_to_linear(cell.directed[1]),
            srgb_u8_to_linear(cell.directed[2]),
        );
        sum += amb + dir * 0.35;
        count += 1.0;
    }
    (count > 0.0).then(|| (sum / count).clamp(Vec3::splat(0.03), Vec3::ONE))
}

/// Refreshes Visual Lab map-derived GPU resources (sky IBL cubemap, `SkyCeilingMap` GPU texture,
/// sun/horizon hints, and custom-map diagnostics) whenever a new BSP or weather ceiling loads.
#[allow(clippy::too_many_arguments)]
pub fn refresh_visual_lab_map_assets_system(
    loaded_map: Res<LoadedMapAssets>,
    vfs_res: Option<Res<MapVfsResource>>,
    fog_state: Res<GlobalFogState>,
    portal_state: Res<SkyPortalState>,
    weather: Option<Res<WeatherConfig>>,
    ceiling: Option<Res<SkyCeilingMap>>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    mut images: ResMut<Assets<Image>>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
    mut last_bsp: Local<Option<usize>>,
    mut last_ceiling_dims: Local<(usize, usize)>,
) {
    // Only borrow `runtime` mutably when something actually changes: a blanket `&mut` here marked
    // `VisualLabRuntimeAssets` changed every frame, defeating `sync_visual_lab_materials_system`'s
    // change-detection early-out (every material rewritten per frame, even with Visual Lab off).
    if runtime.neutral_fallback.is_none() {
        let _ = ensure_neutral_fallback_image(&mut runtime, &mut images);
    }

    let ceiling_dims = ceiling.as_ref().map_or((0, 0), |c| c.dimensions());
    let bsp_ptr = loaded_map.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
    let bsp_changed = bsp_ptr != *last_bsp;
    let ceiling_changed = ceiling_dims != *last_ceiling_dims;

    if ceiling_changed {
        *last_ceiling_dims = ceiling_dims;
        if let Some(c) = ceiling.as_deref()
            && let Some((img, bounds)) = build_sky_ceiling_gpu_texture(c)
        {
            runtime.ceiling_texture = Some(images.add(img));
            runtime.ceiling_bounds = bounds;
            runtime.ceiling_valid = true;
        } else {
            runtime.ceiling_texture = None;
            runtime.ceiling_bounds = Vec4::ZERO;
            runtime.ceiling_valid = false;
        }
    }

    if !bsp_changed {
        return;
    }
    *last_bsp = bsp_ptr;

    let Some(bsp) = loaded_map.bsp.as_ref() else {
        runtime.ibl_cubemap = None;
        runtime.ibl_mode = IblProbeMode::Off;
        runtime.has_sun = false;
        *diag = VisualLabDiagnostics::default();
        return;
    };

    let map_name = loaded_map
        .map_name
        .as_deref()
        .map(canonical_map_stem)
        .unwrap_or_default();

    // Compute world bounds in Bevy Y-up space for volumetric FogVolume sizing.
    if let Some(ws) = bsp.worldspawn_model() {
        let min_b = crate::render::coords::et_to_bevy_pos(ws.mins);
        let max_b = crate::render::coords::et_to_bevy_pos(ws.maxs);
        let lo = min_b.min(max_b);
        let hi = min_b.max(max_b);
        runtime.world_center_bevy = (lo + hi) * 0.5;
        runtime.world_extents_bevy = (hi - lo).max(Vec3::splat(512.0));
    }

    let sky_def = vfs_res
        .as_ref()
        .and_then(|res| select_sky_shader(bsp, &res.shaders));
    let sun_def = vfs_res
        .as_ref()
        .and_then(|res| find_map_sun_light(bsp, &res.shaders));

    let (has_sun, sun_dir_et, sun_dir_bevy, sun_color_linear) = if let Some(sun) = sun_def {
        let dir_et = sun.sun_direction_zup();
        let dir_bevy = et_to_bevy_normal(dir_et).normalize_or(Vec3::Y);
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
        (
            true,
            Vec3::new(dir_et.x, dir_et.y, dir_et.z),
            dir_bevy,
            Vec3::new(lin.red, lin.green, lin.blue),
        )
    } else {
        (
            false,
            Vec3::new(0.45, 0.35, 0.82).normalize(),
            Vec3::new(0.4, 0.85, 0.35).normalize(),
            Vec3::new(0.95, 0.92, 0.85),
        )
    };
    runtime.has_sun = has_sun;
    runtime.sun_dir_et = sun_dir_et;
    runtime.sun_dir_bevy = sun_dir_bevy;
    runtime.sun_color_linear = sun_color_linear;

    // Synthesize IBL cubemap from skyParms farbox if present, else conservative fallback hemisphere.
    let farbox_result = vfs_res.as_ref().and_then(|res| {
        let base = sky_def.as_ref()?.sky_parms.as_ref()?.farbox.as_deref()?;
        let paths = skybox_face_paths(base);
        let faces: [Option<RgbaImage>; 6] =
            std::array::from_fn(|i| decode_rgba_from_vfs(&res.vfs, &paths[i]));
        build_sky_ibl_cubemap_from_farbox(&faces, has_sun.then_some(sun_dir_bevy), sun_color_linear)
    });

    if let Some((cubemap, sky_tint, horizon_tint)) = farbox_result {
        runtime.ibl_cubemap = Some(images.add(cubemap));
        runtime.ibl_mode = IblProbeMode::FarboxCubemap;
        runtime.sky_reflect_tint = sky_tint;
        runtime.sky_horizon_tint = horizon_tint;
    } else {
        // Fallback hemisphere probe calibrated to fog / lightgrid so night & indoor maps stay dark.
        let lg_avg = average_lightgrid_linear(bsp).unwrap_or(Vec3::splat(0.18));
        let fog_col = fog_state
            .map
            .map(|f| {
                let l = Color::srgb(f.color.x, f.color.y, f.color.z).to_linear();
                Vec3::new(l.red, l.green, l.blue)
            })
            .or_else(|| {
                sky_def.as_ref().and_then(|d| d.sky_fog).map(|sf| {
                    let l = Color::srgb(sf.color.x, sf.color.y, sf.color.z).to_linear();
                    Vec3::new(l.red, l.green, l.blue)
                })
            });
        let horizon = fog_col.unwrap_or_else(|| lg_avg * 0.9);
        let zenith = if has_sun {
            (horizon * 0.7 + sun_color_linear * 0.25).clamp(Vec3::splat(0.04), Vec3::ONE)
        } else {
            (horizon * 0.85).clamp(Vec3::splat(0.03), Vec3::splat(0.6))
        };
        let ground = (lg_avg * 0.45).clamp(Vec3::splat(0.02), Vec3::splat(0.35));
        let (cubemap, sky_tint) = build_fallback_hemisphere_cubemap(
            zenith,
            horizon,
            ground,
            has_sun.then_some(sun_dir_bevy),
            sun_color_linear,
        );
        runtime.ibl_cubemap = Some(images.add(cubemap));
        runtime.ibl_mode = IblProbeMode::FallbackHemisphere;
        runtime.sky_reflect_tint = sky_tint;
        runtime.sky_horizon_tint = horizon;
    }

    let patch_count = bsp
        .faces
        .iter()
        .filter(|f| f.face_type == FaceType::Patch)
        .count();
    let eff = config.effective(settings.preset, Some(&map_name));
    let patch_subdivisions_used = adaptive_patch_subdivisions(bsp, eff.patch_subdivisions);

    diag.map_name = map_name;
    diag.has_sky_shader = sky_def.is_some();
    diag.has_farbox = runtime.ibl_mode == IblProbeMode::FarboxCubemap;
    diag.has_sky_portal = portal_state.effective().is_some();
    diag.has_sun = has_sun;
    diag.has_fog = fog_state.map.is_some();
    diag.has_water_fog = fog_state.water.is_some();
    diag.has_lightgrid = !bsp.light_grid.is_empty();
    diag.weather_kind = weather.as_ref().map_or(WeatherKind::None, |w| w.kind);
    diag.sky_ceiling_valid = runtime.ceiling_valid;
    diag.patch_count = patch_count;
    diag.patch_subdivisions_used = patch_subdivisions_used;
    diag.ibl_mode = if eff.ibl {
        runtime.ibl_mode
    } else {
        IblProbeMode::Off
    };
    diag.sidecar_dir = runtime.sidecar_dir.as_ref().map_or_else(
        || "<homepath>/etgold_pbr".to_owned(),
        |p| p.display().to_string(),
    );
    diag.sidecar_hits = runtime.sidecar_hits;
}
