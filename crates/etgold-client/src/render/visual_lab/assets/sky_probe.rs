//! Sky-derived HDR IBL probe synthesis: `skyParms` farbox cubemaps, cloud-dome / fog /
//! lightgrid calibrated fallback hemispheres, and the HDR sun disk.

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{
    Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension,
};
use etgold_bsp::BspMap;
use etgold_shader::sky::skybox_face_paths;
use image::RgbaImage;

use super::VisualLabRuntimeAssets;
use crate::render::bsp_loader::{MapVfsResource, decode_rgba_from_vfs};
use crate::render::fog::GlobalFogState;
use crate::render::lighting::{f32_to_f16_bits, sun_base_illuminance_from_intensity};
use crate::render::sky::{PrefetchedSkyFarbox, sky_cloud_stages};
use crate::render::visual_lab::IblProbeMode;

/// Power-of-two edge size for runtime HDR sky IBL cubemaps (`64×64×6` `Rgba16Float`):
/// fast CPU synthesis (~196 KiB) with crisp GPU GGX prefiltering for metallic reflections.
pub const IBL_CUBEMAP_FACE_SIZE: u32 = 64;

/// Maximum linear HDR radiance encoded into sky IBL cubemap texels (prevents f16 overflow or
/// fireflies during GPU GGX prefiltering).
const IBL_HDR_MAX_RADIANCE: f32 = 32.0;

/// Reference daylight illuminance matching `lighting::REFERENCE_SUN_BASE_LUX` (`1_650` lux).
const IBL_REFERENCE_SUN_LUX: f32 = 1_650.0;

fn srgb_u8_to_linear(v: u8) -> f32 {
    let x = f32::from(v) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Smooth Hermite interpolation mirroring WGSL `smoothstep`.
#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Appends one linear HDR RGB texel as `Rgba16Float` (little-endian half floats, alpha = `1.0`).
#[inline]
fn push_f16_rgba(bytes: &mut Vec<u8>, rgb: Vec3) {
    let sanitize = |c: f32| {
        if c.is_finite() {
            c.clamp(0.0, IBL_HDR_MAX_RADIANCE)
        } else {
            0.0
        }
    };
    let one = f32_to_f16_bits(1.0);
    for bits in [
        f32_to_f16_bits(sanitize(rgb.x)),
        f32_to_f16_bits(sanitize(rgb.y)),
        f32_to_f16_bits(sanitize(rgb.z)),
        one,
    ] {
        bytes.extend_from_slice(&bits.to_le_bytes());
    }
}

/// Calibrates the HDR sun disk peak radiance injected into the sky IBL cubemap from a map's raw
/// `q3map_sun` / `q3map_sunExt` intensity.
///
/// Uses [`sun_base_illuminance_from_intensity`] so desert maps (`oasis = 180` -> `~10.0` linear)
/// produce crisp, sparkling HDR specular highlights on bare steel while stormy night maps
/// (`radar = 10` -> `~0.57` linear) stay moody and restrained.
#[must_use]
pub fn hdr_sun_radiance_scale(raw_sun_intensity: f32) -> f32 {
    let rel = (sun_base_illuminance_from_intensity(raw_sun_intensity) / IBL_REFERENCE_SUN_LUX)
        .clamp(0.08, 1.80);
    (rel.powf(1.35) * 8.0).clamp(0.45, 16.0)
}

/// Evaluates the HDR solar disk + atmospheric corona radiance added to a cubemap direction `dir`.
#[inline]
fn eval_hdr_sun_radiance(dir: Vec3, sun: Vec3, sun_color_linear: Vec3, sun_hdr_scale: f32) -> Vec3 {
    let scale = if sun_hdr_scale.is_finite() {
        sun_hdr_scale.clamp(0.0, 20.0)
    } else {
        0.0
    };
    if scale <= 1e-4 {
        return Vec3::ZERO;
    }
    let cos_a = dir.dot(sun).max(0.0);
    // Compact ~3.5° solar disk (cleanly resolved on a 64×64 cubemap face without aliasing)
    // plus soft atmospheric forward-scattering corona so rough metals show a warm sheen too.
    let disk = smoothstep(0.9965, 0.9992, cos_a);
    let corona = cos_a.powf(96.0) * 0.28 + cos_a.powf(14.0) * 0.06;
    sun_color_linear.max(Vec3::ZERO) * (disk * scale + corona * (scale * 0.45 + 0.35))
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

/// Bilinear linear-RGB sample from an [`RgbaImage`] with either clamped or wrapped UVs.
fn sample_rgba_linear_bilinear(img: &RgbaImage, u: f32, v: f32, wrap: bool) -> Vec3 {
    let w = img.width();
    let h = img.height();
    if w == 0 || h == 0 {
        return Vec3::splat(0.18);
    }
    let (fu, fv) = if wrap {
        (
            u.rem_euclid(1.0) * w as f32 - 0.5,
            v.rem_euclid(1.0) * h as f32 - 0.5,
        )
    } else {
        (
            u.clamp(0.0, 1.0) * (w.saturating_sub(1)) as f32,
            v.clamp(0.0, 1.0) * (h.saturating_sub(1)) as f32,
        )
    };
    let ix0 = fu.floor() as i32;
    let iy0 = fv.floor() as i32;
    let fx = fu - ix0 as f32;
    let fy = fv - iy0 as f32;
    let coord = |i: i32, limit: u32| -> u32 {
        if wrap {
            i.rem_euclid(limit as i32) as u32
        } else {
            i.clamp(0, limit.saturating_sub(1) as i32) as u32
        }
    };
    let px = |x: i32, y: i32| -> Vec3 {
        let p = img.get_pixel(coord(x, w), coord(y, h));
        Vec3::new(
            srgb_u8_to_linear(p[0]),
            srgb_u8_to_linear(p[1]),
            srgb_u8_to_linear(p[2]),
        )
    };
    let c00 = px(ix0, iy0);
    let c10 = px(ix0 + 1, iy0);
    let c01 = px(ix0, iy0 + 1);
    let c11 = px(ix0 + 1, iy0 + 1);
    c00.lerp(c10, fx).lerp(c01.lerp(c11, fx), fy)
}

/// Samples a Q3 curved cloud-dome texture for an upper-hemisphere Bevy direction
/// (`dir_bevy.y > 0`) so skyboxless cloud maps (`railgun`, `radar`, `fueldump`) produce rich
/// cloud reflections.
fn sample_cloud_dome(img: &RgbaImage, dir_bevy: Vec3) -> Vec3 {
    let elev = dir_bevy.y.max(0.0);
    let denom = elev + 0.35;
    let u = (dir_bevy.x / denom) * 0.45 + 0.5;
    let v = (-dir_bevy.z / denom) * 0.45 + 0.5;
    sample_rgba_linear_bilinear(img, u, v, true)
}

/// Samples the 6-face ET Z-up farbox array (in `SKYBOX_SUFFIXES` order:
/// `rt, bk, lf, ft, up, dn`) for a direction vector in ET Z-up space using bilinear filtering.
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
    sample_rgba_linear_bilinear(img, u, v, false)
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
        TextureFormat::Rgba16Float,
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

/// Builds a 6-layer `64×64` `Rgba16Float` HDR Bevy Y-up cubemap [`Image`] from an ET `skyParms`
/// farbox (with optional cloud-dome blend and calibrated HDR sun disk/corona), returning
/// `(cubemap_image, avg_upper_sky_linear, avg_horizon_linear)`.
#[must_use]
pub fn build_sky_ibl_cubemap_from_farbox_hdr(
    faces: &[Option<RgbaImage>; 6],
    cloud_layer: Option<&RgbaImage>,
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
    sun_hdr_scale: f32,
) -> Option<(Image, Vec3, Vec3)> {
    if faces.iter().all(Option::is_none) {
        return None;
    }
    let size = IBL_CUBEMAP_FACE_SIZE;
    let mut bytes = Vec::with_capacity((size * size * 6 * 8) as usize);
    let mut upper_sum = Vec3::ZERO;
    let mut upper_count = 0.0_f32;
    let mut horizon_sum = Vec3::ZERO;
    let mut horizon_count = 0.0_f32;
    let sun_norm = sun_dir_bevy.map(|s| s.normalize_or(Vec3::Y));

    for layer in 0..6 {
        for y in 0..size {
            let v = ((y as f32 + 0.5) / size as f32) * 2.0 - 1.0;
            for x in 0..size {
                let u = ((x as f32 + 0.5) / size as f32) * 2.0 - 1.0;
                let dir_bevy = cubemap_layer_dir_bevy(layer, u, v);
                let dir_et = Vec3::new(dir_bevy.x, -dir_bevy.z, dir_bevy.y);
                let mut base_col = sample_et_farbox(faces, dir_et);
                if let Some(clouds) = cloud_layer
                    && dir_bevy.y > 0.02
                {
                    let cloud_col = sample_cloud_dome(clouds, dir_bevy);
                    let cloud_w = smoothstep(0.02, 0.35, dir_bevy.y) * 0.25;
                    base_col = base_col.lerp(cloud_col.max(base_col), cloud_w);
                }
                let mut hdr_col = base_col;
                if let Some(sun) = sun_norm {
                    hdr_col +=
                        eval_hdr_sun_radiance(dir_bevy, sun, sun_color_linear, sun_hdr_scale);
                }
                // Keep diffuse water/horizon tints grounded to sky-dome radiance (excluding the
                // intense solar disk spike so water reflections keep natural sky hue).
                let tint_sample = base_col.clamp(Vec3::ZERO, Vec3::ONE);
                if dir_bevy.y > 0.15 {
                    upper_sum += tint_sample;
                    upper_count += 1.0;
                }
                if dir_bevy.y.abs() <= 0.2 {
                    horizon_sum += tint_sample;
                    horizon_count += 1.0;
                }
                push_f16_rgba(&mut bytes, hdr_col);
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

/// Builds a `64×64` `Rgba16Float` HDR fallback hemisphere cubemap for maps that lack a 6-face
/// farbox (cloud-only skies like `railgun`/`radar`/`fueldump`, `CS_SKYBOXORG` sky portals, or
/// indoor-only custom maps).
#[must_use]
pub fn build_fallback_hemisphere_cubemap_hdr(
    zenith_linear: Vec3,
    horizon_linear: Vec3,
    ground_linear: Vec3,
    cloud_layer: Option<&RgbaImage>,
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
    sun_hdr_scale: f32,
) -> (Image, Vec3) {
    let size = IBL_CUBEMAP_FACE_SIZE;
    let mut bytes = Vec::with_capacity((size * size * 6 * 8) as usize);
    let sun_norm = sun_dir_bevy.map(|s| s.normalize_or(Vec3::Y));
    let mut upper_sum = Vec3::ZERO;
    let mut upper_count = 0.0_f32;

    for layer in 0..6 {
        for y in 0..size {
            let v = ((y as f32 + 0.5) / size as f32) * 2.0 - 1.0;
            for x in 0..size {
                let u = ((x as f32 + 0.5) / size as f32) * 2.0 - 1.0;
                let dir = cubemap_layer_dir_bevy(layer, u, v);
                let mut col = if dir.y >= 0.0 {
                    // Physical sky gradient with subtle horizon scattering band.
                    let grad = horizon_linear.lerp(zenith_linear, dir.y.powf(0.62));
                    let horizon_band = (1.0 - dir.y).powf(4.0) * 0.18;
                    grad + horizon_linear * horizon_band
                } else {
                    horizon_linear.lerp(ground_linear, (-dir.y).powf(0.48))
                };
                if let Some(clouds) = cloud_layer
                    && dir.y > 0.02
                {
                    let cloud_col = sample_cloud_dome(clouds, dir);
                    // Preserve map brightness calibration: modulate sky luminance with cloud
                    // contrast so stormy night clouds stay dark while overcast clouds stay rich.
                    let dome_scale = (horizon_linear.max(zenith_linear) * 1.45)
                        .clamp(Vec3::splat(0.06), Vec3::splat(1.2));
                    let cloud_hdr = cloud_col * dome_scale;
                    let cloud_w = smoothstep(0.02, 0.32, dir.y) * 0.55;
                    col = col.lerp(cloud_hdr.max(col * 0.65), cloud_w);
                }
                if dir.y > 0.15 {
                    upper_sum += col.clamp(Vec3::ZERO, Vec3::ONE);
                    upper_count += 1.0;
                }
                if let Some(sun) = sun_norm {
                    col += eval_hdr_sun_radiance(dir, sun, sun_color_linear, sun_hdr_scale);
                }
                push_f16_rgba(&mut bytes, col);
            }
        }
    }

    let sky_tint = if cloud_layer.is_some() && upper_count > 0.0 {
        (upper_sum / upper_count).clamp(Vec3::splat(0.04), Vec3::ONE)
    } else {
        horizon_linear
            .lerp(zenith_linear, 0.5)
            .clamp(Vec3::splat(0.04), Vec3::ONE)
    };
    (
        finalize_cubemap_image(bytes, size, "etgold_sky_ibl_fallback"),
        sky_tint,
    )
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

/// Synthesizes the map's HDR sky probe into `runtime`: a `64×64` `Rgba16Float`
/// cubemap of the `skyParms` farbox when its faces decode (with calibrated HDR sun disk), else a
/// cloud-layer / calibrated hemisphere probe tuned to the map fog, sky fog, cloud dome, and
/// average lightgrid (cloud-only maps like `railgun`/`radar`/`fueldump`, sky portals, and
/// indoor-only custom maps).
pub(super) fn synthesize_sky_probe(
    bsp: &BspMap,
    vfs_res: Option<&MapVfsResource>,
    sky_def: Option<&etgold_shader::ShaderDef>,
    prefetched_sky: Option<&mut PrefetchedSkyFarbox>,
    fog_state: &GlobalFogState,
    images: &mut Assets<Image>,
    runtime: &mut VisualLabRuntimeAssets,
) {
    let has_sun = runtime.has_sun;
    let sun_dir_bevy = runtime.sun_dir_bevy;
    let sun_color_linear = runtime.sun_color_linear;
    let sun_hdr_scale = if has_sun {
        hdr_sun_radiance_scale(runtime.sun_intensity)
    } else {
        0.0
    };
    let cloud_layer = sky_def.and_then(|def| {
        let res = vfs_res?;
        sky_cloud_stages(def)
            .into_iter()
            .find_map(|st| st.map.as_ref()?.primary_texture())
            .and_then(|path| decode_rgba_from_vfs(&res.vfs, path))
    });

    let farbox_result = sky_def
        .and_then(|d| d.sky_parms.as_ref()?.farbox.as_deref())
        .and_then(|base| {
            // Reuse the faces already decoded on the background map-load worker when available.
            let faces = match prefetched_sky {
                Some(pre) if pre.base == base => pre.faces.take(),
                _ => None,
            }
            .or_else(|| {
                let res = vfs_res?;
                let paths = skybox_face_paths(base);
                Some(std::array::from_fn(|i| {
                    decode_rgba_from_vfs(&res.vfs, &paths[i])
                }))
            })?;
            build_sky_ibl_cubemap_from_farbox_hdr(
                &faces,
                cloud_layer.as_ref(),
                has_sun.then_some(sun_dir_bevy),
                sun_color_linear,
                sun_hdr_scale,
            )
        });

    if let Some((cubemap, sky_tint, horizon_tint)) = farbox_result {
        runtime.ibl_cubemap = Some(images.add(cubemap));
        runtime.ibl_mode = IblProbeMode::FarboxCubemap;
        runtime.sky_reflect_tint = sky_tint;
        runtime.sky_horizon_tint = horizon_tint;
    } else {
        // Fallback HDR hemisphere probe calibrated to fog / lightgrid / cloud dome so night &
        // indoor maps stay dark while skyboxless cloud maps keep rich reflections.
        let lg_avg = average_lightgrid_linear(bsp).unwrap_or(Vec3::splat(0.18));
        let fog_col = fog_state
            .map
            .map(|f| {
                let l = Color::srgb(f.color.x, f.color.y, f.color.z).to_linear();
                Vec3::new(l.red, l.green, l.blue)
            })
            .or_else(|| {
                sky_def.and_then(|d| d.sky_fog).map(|sf| {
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
        let (cubemap, sky_tint) = build_fallback_hemisphere_cubemap_hdr(
            zenith,
            horizon,
            ground,
            cloud_layer.as_ref(),
            has_sun.then_some(sun_dir_bevy),
            sun_color_linear,
            sun_hdr_scale,
        );
        runtime.ibl_cubemap = Some(images.add(cubemap));
        runtime.ibl_mode = IblProbeMode::FallbackHemisphere;
        runtime.sky_reflect_tint = sky_tint;
        runtime.sky_horizon_tint = horizon;
    }
}

