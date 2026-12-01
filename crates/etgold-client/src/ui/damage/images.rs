//! Damage overlay images: additive-to-alpha conversion and procedural fallbacks (vignette,
//! sector flashes, view blood, hitmarker) for missing VFS art.

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use super::DamageSector;

/// Converts an additive (`blendFunc GL_ONE GL_ONE`) sprite to straight alpha for `bevy_ui`:
/// alpha = brightness, colour un-premultiplied, so black stays transparent and
/// `dst * (1 - a) + rgb * a` approximates `dst + rgb`.
#[must_use]
pub fn additive_to_alpha(mut rgba: Vec<u8>) -> Vec<u8> {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3] as f32 / 255.0;
        let rgb = [px[0], px[1], px[2]].map(|c| c as f32 * a);
        let lum = rgb.iter().copied().fold(0.0_f32, f32::max);
        if lum <= 0.0 {
            px.copy_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        for (i, c) in rgb.iter().enumerate() {
            px[i] = (c / lum * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        px[3] = lum.round().clamp(0.0, 255.0) as u8;
    }
    rgba
}
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn splat_hash(mut x: u32) -> f32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    (x & 0x00ff_ffff) as f32 / (1u32 << 24) as f32
}

/// Lifts crushed dark-red stock W:ET blood splat TGAs (`models/weaphits/blood201..205.tga` have
/// mean sRGB red ~22, which collapses to near-black in linear UI blending) into rich translucent
/// wet arterial crimson while preserving alpha transparency and internal detail.
pub fn enhance_view_blood_rgba(rgba: &mut [u8]) {
    let mut opaque_count = 0u32;
    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    let mut max_r = 0u8;
    for px in rgba.as_chunks::<4>().0 {
        if px[3] >= 32 {
            opaque_count += 1;
            sum_r += u64::from(px[0]);
            sum_g += u64::from(px[1]);
            sum_b += u64::from(px[2]);
            max_r = max_r.max(px[0]);
        }
    }
    if opaque_count == 0 {
        return;
    }
    let mean_r = sum_r as f32 / opaque_count as f32;
    let mean_g = sum_g as f32 / opaque_count as f32;
    let mean_b = sum_b as f32 / opaque_count as f32;
    if mean_r >= 72.0 || mean_g >= 22.0 || mean_b >= 22.0 {
        return;
    }
    let denom = f32::from(max_r).max(40.0);
    for px in rgba.as_chunks_mut::<4>().0 {
        if px[3] == 0 {
            continue;
        }
        let r_norm = (f32::from(px[0]) / denom).clamp(0.0, 1.0);
        px[0] = (52.0 + r_norm.powf(0.75) * 104.0).clamp(0.0, 255.0) as u8;
        px[1] = (4.0 + r_norm * 9.0 + f32::from(px[1]) * 0.3).clamp(0.0, 255.0) as u8;
        px[2] = (5.0 + r_norm * 8.0 + f32::from(px[2]) * 0.3).clamp(0.0, 255.0) as u8;
    }
}

/// Builds a smooth `256x256` radial elliptical blood vignette texture for low-health and
/// omnidirectional-impact feedback: completely clear central sightline, deep burgundy-to-crimson
/// feathered arterial mist with subtle capillary veining along the screen perimeter.
#[must_use]
pub fn procedural_vignette_image() -> Image {
    const SIZE: u32 = 256;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            let ang = dy.atan2(dx);
            let organic = 0.048 * (ang * 5.0 + 0.7).sin()
                + 0.030 * (ang * 9.0 - 1.1).cos()
                + 0.018 * (ang * 15.0 + 0.3).sin()
                + 0.010 * (ang * 23.0 - 0.5).cos();
            let band = smoothstep(0.58, 1.26, r + organic);
            if band <= 0.003 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let mist = 0.5
                + 0.24 * (dx * 7.0 + 0.4).sin() * (dy * 6.0 - 0.8).cos()
                + 0.16 * ((dx - dy) * 12.0 + 0.9).sin()
                + 0.10 * ((dx + dy) * 19.0 - 0.3).cos();
            // Subtle arterial capillary wisps near the outer perimeter.
            let vein_wave = (ang * 14.0 + r * 6.5 + 0.4 * (ang * 5.0).sin()).sin().abs();
            let vein = (1.0 - smoothstep(0.0, 0.14, vein_wave)) * smoothstep(0.28, 0.85, band);
            let alpha = (band.powf(1.42) * (0.82 + 0.14 * mist + 0.12 * vein) * 238.0)
                .clamp(0.0, 244.0) as u8;
            let outer_darken = smoothstep(0.60, 1.0, band);
            let red = (132.0 + band * 44.0 - outer_darken * 42.0 - vein * 18.0
                + (mist - 0.5) * 16.0)
                .clamp(68.0, 178.0) as u8;
            let green = (6.0 + band * 5.0 - outer_darken * 3.0).clamp(3.0, 14.0) as u8;
            let blue = (8.0 + band * 4.0 - outer_darken * 3.0).clamp(4.0, 14.0) as u8;
            data.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image
}

/// Builds a `128x128` feathered directional crimson blood-mist arc for `sector`, peaking cleanly
/// along its screen edge/corner and dissolving organically inward with zero hard box seams.
#[must_use]
pub fn procedural_sector_flash_image(sector: DamageSector) -> Image {
    const SIZE: u32 = 128;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let u = (x as f32 + 0.5) / SIZE as f32;
            let v = (y as f32 + 0.5) / SIZE as f32;
            let base = match sector {
                DamageSector::Top => {
                    let edge = 1.0 - smoothstep(0.0, 0.96, v);
                    let ends = (u * std::f32::consts::PI).sin().max(0.0).powf(0.85);
                    edge.powf(1.55) * ends
                }
                DamageSector::Bottom => {
                    let edge = 1.0 - smoothstep(0.0, 0.96, 1.0 - v);
                    let ends = (u * std::f32::consts::PI).sin().max(0.0).powf(0.85);
                    edge.powf(1.55) * ends
                }
                DamageSector::Left => {
                    let edge = 1.0 - smoothstep(0.0, 0.96, u);
                    let ends = (v * std::f32::consts::PI).sin().max(0.0).powf(0.85);
                    edge.powf(1.55) * ends
                }
                DamageSector::Right => {
                    let edge = 1.0 - smoothstep(0.0, 0.96, 1.0 - u);
                    let ends = (v * std::f32::consts::PI).sin().max(0.0).powf(0.85);
                    edge.powf(1.55) * ends
                }
                DamageSector::TopLeft => {
                    let d = (u * u + v * v).sqrt();
                    (1.0 - smoothstep(0.0, 0.96, d)).powf(1.5)
                }
                DamageSector::TopRight => {
                    let du = 1.0 - u;
                    let d = (du * du + v * v).sqrt();
                    (1.0 - smoothstep(0.0, 0.96, d)).powf(1.5)
                }
                DamageSector::BottomLeft => {
                    let dv = 1.0 - v;
                    let d = (u * u + dv * dv).sqrt();
                    (1.0 - smoothstep(0.0, 0.96, d)).powf(1.5)
                }
                DamageSector::BottomRight => {
                    let du = 1.0 - u;
                    let dv = 1.0 - v;
                    let d = (du * du + dv * dv).sqrt();
                    (1.0 - smoothstep(0.0, 0.96, d)).powf(1.5)
                }
            };
            if base <= 0.003 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let mist = 0.5
                + 0.22 * (u * 13.0 + 0.5).sin() * (v * 11.0 - 0.3).cos()
                + 0.16 * ((u + v) * 21.0).sin()
                + 0.12 * ((u - v) * 29.0 + 1.1).cos();
            let alpha = (base * (0.84 + 0.16 * mist) * 235.0).clamp(0.0, 240.0) as u8;
            let red = (138.0 + base * 50.0 + (mist - 0.5) * 16.0).clamp(96.0, 198.0) as u8;
            let green = (7.0 + base * 7.0).clamp(4.0, 18.0) as u8;
            let blue = (8.0 + base * 5.0).clamp(4.0, 16.0) as u8;
            data.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image
}

/// Builds a `128x128` organic procedural screen-blood splat fallback for `viewBloodBlend`
/// frame `0..5` (expanding arterial splat with radiating tendrils and satellite droplets).
#[must_use]
pub fn procedural_view_blood_image(frame: usize) -> Image {
    const SIZE: u32 = 128;
    let f = frame.min(4);
    let growth = 0.68 + (f as f32) * 0.08;
    let seed = (f as u32).wrapping_mul(521).wrapping_add(73);

    let tendrils: [(f32, f32, f32); 7] = std::array::from_fn(|i| {
        let s = seed + (i as u32) * 17;
        let ang = (i as f32 / 7.0) * std::f32::consts::TAU + (splat_hash(s) - 0.5) * 0.5;
        let len = (0.44 + splat_hash(s + 1) * 0.36) * growth;
        let width = 0.036 + splat_hash(s + 2) * 0.032;
        (ang, len, width)
    });
    let droplets: [(f32, f32, f32, f32, f32); 14] = std::array::from_fn(|i| {
        let s = seed + 200 + (i as u32) * 29;
        let ang = splat_hash(s) * std::f32::consts::TAU;
        let dist = (0.40 + splat_hash(s + 1) * 0.44) * growth;
        let rmin = 0.018 + splat_hash(s + 2) * 0.034;
        let rmaj = rmin * (1.25 + splat_hash(s + 3) * 1.1);
        (ang.cos() * dist, ang.sin() * dist, rmaj, rmin, ang)
    });

    let p1 = splat_hash(seed + 3) * std::f32::consts::TAU;
    let p2 = splat_hash(seed + 5) * std::f32::consts::TAU;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            if r > 0.94 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let ang = dy.atan2(dx);
            let warp = 0.085 * (ang * 4.0 + p1).sin()
                + 0.055 * (ang * 7.0 + p2).cos()
                + 0.03 * (ang * 13.0 + p1).sin();
            let core_r = 0.36 * growth;
            let pool = 1.0 - smoothstep(core_r - 0.06, core_r + 0.07, r + warp);

            let mut tendril_m = 0.0_f32;
            for &(a, len, w) in &tendrils {
                let (s, c) = a.sin_cos();
                let along = dx * c + dy * s;
                let perp = (-dx * s + dy * c).abs();
                if along > 0.08 && along < len {
                    let t = (along - 0.08) / (len - 0.08).max(1e-3);
                    let hw = w * (1.0 - 0.68 * t);
                    let tip = 1.0 - smoothstep(len - 0.05, len, along);
                    let edge = 1.0 - smoothstep(hw * 0.5, hw + 0.018, perp);
                    tendril_m = tendril_m.max(edge * tip);
                }
            }

            let mut drop_m = 0.0_f32;
            for &(cx, cy, rmaj, rmin, a) in &droplets {
                let (s, c) = a.sin_cos();
                let lx = (dx - cx) * c + (dy - cy) * s;
                let ly = -(dx - cx) * s + (dy - cy) * c;
                let d = ((lx / rmaj).powi(2) + (ly / rmin).powi(2)).sqrt();
                if d < 1.25 {
                    drop_m = drop_m.max(1.0 - smoothstep(0.68, 1.06, d));
                }
            }

            let cov =
                pool.max(tendril_m * 0.92).max(drop_m * 0.9) * (1.0 - smoothstep(0.84, 0.94, r));
            if cov <= 0.01 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let core_shade = (1.0 - smoothstep(0.0, core_r * 1.1, r)) * pool;
            let red = (76.0 + (1.0 - core_shade) * 86.0 + drop_m * 16.0).clamp(54.0, 186.0) as u8;
            let green = (5.0 + (1.0 - core_shade) * 10.0).clamp(3.0, 20.0) as u8;
            let blue = (6.0 + (1.0 - core_shade) * 8.0).clamp(4.0, 18.0) as u8;
            let alpha = (cov * 224.0).clamp(0.0, 236.0) as u8;
            data.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image
}

/// Builds a crisp `128x128` anti-aliased diagonal `X` tactical hitmarker texture with a dark
/// contrast outline and halo-free trilinear mipmaps (tinted by `ImageNode.color` per hit kind).
#[must_use]
pub fn procedural_hitmarker_image() -> Image {
    const SIZE: u32 = 128;
    const HALF: f32 = SIZE as f32 * 0.5;
    const INNER_R: f32 = 17.0;
    const OUTER_R: f32 = 50.0;
    const HALF_LEN: f32 = (OUTER_R - INNER_R) * 0.5;
    const MID_R: f32 = (INNER_R + OUTER_R) * 0.5;
    const HALF_W: f32 = 3.2;
    const OUTLINE_W: f32 = 2.6;
    const AA: f32 = 1.25;

    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = (x as f32 + 0.5 - HALF).abs();
            let py = (y as f32 + 0.5 - HALF).abs();
            let along = (px + py) * std::f32::consts::FRAC_1_SQRT_2;
            let perp = (px - py).abs() * std::f32::consts::FRAC_1_SQRT_2;
            let da = (along - MID_R).abs() - HALF_LEN;
            let dp = perp - HALF_W;
            let d_fill = da.max(0.0).hypot(dp.max(0.0)) + da.max(dp).min(0.0);
            let d_outer = d_fill - OUTLINE_W;

            let fill_cov = (0.5 - d_fill / AA).clamp(0.0, 1.0);
            let outer_cov = (0.5 - d_outer / AA).clamp(0.0, 1.0);
            let out_a = 0.85 * (outer_cov - fill_cov).max(0.0);
            let total_a = fill_cov + out_a;
            if total_a <= 0.002 {
                data.extend_from_slice(&[18, 18, 18, 0]);
                continue;
            }
            let shade = ((fill_cov * 255.0 + out_a * 18.0) / total_a)
                .clamp(0.0, 255.0)
                .round() as u8;
            let alpha = (total_a * 255.0).clamp(0.0, 255.0).round() as u8;
            data.extend_from_slice(&[shade, shade, shade, alpha]);
        }
    }
    let rgba = image::RgbaImage::from_raw(SIZE, SIZE, data).expect("exact hitmarker RGBA buffer");
    crate::ui::vfs_assets::build_alpha_weighted_mip_image(rgba)
}
