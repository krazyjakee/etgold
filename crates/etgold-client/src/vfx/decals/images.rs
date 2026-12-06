//! Decal textures: stock VFS art (validated, luminance-to-alpha / blood-lifted) and
//! procedural fallbacks, uploaded with an alpha-weighted linear-space mip chain.

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use image::RgbaImage;

use super::DecalKind;
use super::assets::PROCEDURAL_BLOOD_VARIANTS;
use crate::render::MapVfsResource;
use crate::render::coords::smoothstep;
use crate::render::image_quality::{
    linear_to_srgb_u8, mip_chain_total_bytes, mip_level_count, srgb_u8_to_linear,
};
use crate::ui::vfs_assets::{decode_rgba, resolve_image_path};

/// Lifts crushed dark-red stock W:ET blood TGAs (`sprites/blood_dot1..5.tga` have mean sRGB red
/// ~6..22, which collapses to ~0.004 linear pitch-black under Bevy PBR) into rich arterial-to-
/// coagulated crimson while preserving internal shade variation and alpha transparency.
fn enhance_blood_decal_rgba(rgba: &mut RgbaImage) {
    let mut opaque_count = 0u32;
    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    let mut max_r = 0u8;
    for p in rgba.pixels() {
        if p[3] >= 32 {
            opaque_count += 1;
            sum_r += u64::from(p[0]);
            sum_g += u64::from(p[1]);
            sum_b += u64::from(p[2]);
            max_r = max_r.max(p[0]);
        }
    }
    if opaque_count == 0 {
        return;
    }
    let mean_r = sum_r as f32 / opaque_count as f32;
    let mean_g = sum_g as f32 / opaque_count as f32;
    let mean_b = sum_b as f32 / opaque_count as f32;
    // Only lift crushed dark-red stock blood sprites; leave already-calibrated custom art intact.
    if mean_r >= 72.0 || mean_g >= 22.0 || mean_b >= 22.0 {
        return;
    }
    let norm_denom = f32::from(max_r).max(48.0);
    for p in rgba.pixels_mut() {
        if p[3] == 0 {
            continue;
        }
        let r_norm = (f32::from(p[0]) / norm_denom).clamp(0.0, 1.0);
        let a_norm = f32::from(p[3]) / 255.0;
        // Deep coagulated crimson: lifts pitch-black stock TGAs into readable dark blood without
        // washing bright pixels into ketchup/pink under Bevy PBR.
        let r = (30.0 + r_norm.powf(0.55) * 54.0).clamp(0.0, 84.0) as u8;
        let g = (f32::from(p[1]) * 0.15).clamp(0.0, 4.0) as u8;
        let b = (f32::from(p[2]) * 0.15).clamp(0.0, 4.0) as u8;
        let a = (a_norm.powf(0.86) * 255.0).round().clamp(0.0, 255.0) as u8;
        p.0 = [r, g, b, a];
    }
}

/// Converts stock opaque luminance-masked decal textures (e.g. `burn_med_mrk.jpg` and
/// `shadow_foot.jpg`, which stock Q3/W:ET shaders blend via `GL_ZERO GL_ONE_MINUS_SRC_COLOR`)
/// into proper alpha-blended RGBA decals. Alpha-bearing blood decals get their crushed dark-red
/// sRGB values lifted for Bevy's linear PBR pipeline; other alpha-bearing decals are untouched.
pub(super) fn prepare_decal_rgba(rgba: &mut RgbaImage, kind: DecalKind) {
    let has_alpha = rgba.pixels().any(|p| p[3] < 250);
    if has_alpha {
        if kind == DecalKind::Blood {
            enhance_blood_decal_rgba(rgba);
        }
        return;
    }
    let tint: [u8; 3] = match kind {
        DecalKind::BulletHole => [22, 22, 24],
        DecalKind::BulletHoleMetal => [48, 52, 56],
        DecalKind::BulletHoleWood => [34, 24, 16],
        DecalKind::BulletHoleGlass => [200, 210, 220],
        DecalKind::ScorchMark => [14, 12, 10],
        DecalKind::Footprint => [36, 32, 28],
        DecalKind::Blood => [76, 5, 5],
    };
    for pixel in rgba.pixels_mut() {
        let lum = ((u16::from(pixel[0]) * 77
            + u16::from(pixel[1]) * 150
            + u16::from(pixel[2]) * 29)
            >> 8) as u8;
        pixel.0 = [tint[0], tint[1], tint[2], lum];
    }
}

fn blood_hash(mut x: u32) -> f32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    (x & 0x00ff_ffff) as f32 / (1u32 << 24) as f32
}

/// Builds a GPU-only sRGB decal [`Image`] with a full alpha-weighted linear-space mipmap chain
/// (preventing dark halos along transparent margins) and 4× anisotropic trilinear filtering.
fn build_decal_image(width: u32, height: u32, level0_srgba: Vec<u8>) -> Image {
    let w = width.max(1);
    let h = height.max(1);
    let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    let levels = mip_level_count(w, h);
    let total_bytes = mip_chain_total_bytes(w, h);

    let mut data = Vec::with_capacity(total_bytes);
    if level0_srgba.len() == expected {
        data.extend_from_slice(&level0_srgba);
    } else {
        data.resize(expected, 0);
    }

    // Working buffer in linear RGB + linear alpha for halo-free alpha-weighted mip generation.
    let mut cur_w = w as usize;
    let mut cur_h = h as usize;
    let (pixels, _) = data.as_chunks::<4>();
    let mut cur_lin: Vec<[f32; 4]> = pixels
        .iter()
        .map(|px| {
            [
                srgb_u8_to_linear(px[0]),
                srgb_u8_to_linear(px[1]),
                srgb_u8_to_linear(px[2]),
                f32::from(px[3]) / 255.0,
            ]
        })
        .collect();

    for _ in 1..levels {
        let next_w = (cur_w / 2).max(1);
        let next_h = (cur_h / 2).max(1);
        let max_x = cur_w - 1;
        let max_y = cur_h - 1;
        let mut next_lin = Vec::with_capacity(next_w * next_h);
        for y in 0..next_h {
            let y0 = (y * 2).min(max_y) * cur_w;
            let y1 = (y * 2 + 1).min(max_y) * cur_w;
            for x in 0..next_w {
                let x0 = (x * 2).min(max_x);
                let x1 = (x * 2 + 1).min(max_x);
                let s00 = cur_lin[y0 + x0];
                let s01 = cur_lin[y0 + x1];
                let s10 = cur_lin[y1 + x0];
                let s11 = cur_lin[y1 + x1];
                let sum_a = s00[3] + s01[3] + s10[3] + s11[3];
                let avg_a = sum_a * 0.25;
                let (r, g, b) = if sum_a > 1e-6 {
                    let inv = 1.0 / sum_a;
                    (
                        (s00[0] * s00[3] + s01[0] * s01[3] + s10[0] * s10[3] + s11[0] * s11[3])
                            * inv,
                        (s00[1] * s00[3] + s01[1] * s01[3] + s10[1] * s10[3] + s11[1] * s11[3])
                            * inv,
                        (s00[2] * s00[3] + s01[2] * s01[3] + s10[2] * s10[3] + s11[2] * s11[3])
                            * inv,
                    )
                } else {
                    (0.0, 0.0, 0.0)
                };
                next_lin.push([r, g, b, avg_a]);
                data.extend_from_slice(&[
                    linear_to_srgb_u8(r),
                    linear_to_srgb_u8(g),
                    linear_to_srgb_u8(b),
                    (avg_a.clamp(0.0, 1.0) * 255.0).round() as u8,
                ]);
            }
        }
        cur_lin = next_lin;
        cur_w = next_w;
        cur_h = next_h;
    }

    let mut image = Image::new_uninit(
        Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        // GPU-only: decal textures are never read back on the CPU after upload.
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = levels;
    image.data = Some(data);
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 4,
        ..default()
    });
    image
}

/// Builds a crisp `128x128` organic procedural blood splatter decal for `variant` (`0..4`):
/// multi-lobe impact pool, radiating streaks/tendrils, elongated satellite droplets, rich
/// arterial-to-coagulated internal shading, and clean transparent margins.
#[must_use]
pub(super) fn procedural_blood_decal_image(variant: usize) -> Image {
    const SIZE: u32 = 128;
    let v = (variant % PROCEDURAL_BLOOD_VARIANTS) as u32;
    let seed_base = v.wrapping_mul(977).wrapping_add(131);

    // 3 overlapping off-center lobes forming the irregular impact pool.
    let lobes: [(f32, f32, f32, f32, f32); 3] = std::array::from_fn(|i| {
        let s = seed_base + (i as u32) * 19;
        let ang = blood_hash(s) * std::f32::consts::TAU;
        let dist = if i == 0 {
            0.04
        } else {
            0.08 + blood_hash(s + 1) * 0.14
        };
        let rx = if i == 0 {
            0.34 + blood_hash(s + 2) * 0.08
        } else {
            0.18 + blood_hash(s + 2) * 0.12
        };
        let ry = rx * (0.72 + blood_hash(s + 3) * 0.42);
        (ang.cos() * dist, ang.sin() * dist, rx, ry, ang)
    });

    // 8 radiating spatter tendrils tapering outward from the central pool.
    let tendrils: [(f32, f32, f32); 8] = std::array::from_fn(|i| {
        let s = seed_base + 100 + (i as u32) * 23;
        let base_ang = (i as f32 / 8.0) * std::f32::consts::TAU;
        let ang = base_ang + (blood_hash(s) - 0.5) * 0.52;
        let len = 0.46 + blood_hash(s + 1) * 0.34;
        let width = 0.032 + blood_hash(s + 2) * 0.036;
        (ang, len, width)
    });

    // 18 elongated satellite micro-droplets scattered around the impact periphery.
    let droplets: [(f32, f32, f32, f32, f32); 18] = std::array::from_fn(|i| {
        let s = seed_base + 300 + (i as u32) * 31;
        let ang = blood_hash(s) * std::f32::consts::TAU;
        let dist = 0.42 + blood_hash(s + 1) * 0.42;
        let r_minor = 0.018 + blood_hash(s + 2) * 0.038;
        let r_major = r_minor * (1.25 + blood_hash(s + 3) * 1.15);
        (ang.cos() * dist, ang.sin() * dist, r_major, r_minor, ang)
    });

    let p1 = blood_hash(seed_base + 7) * std::f32::consts::TAU;
    let p2 = blood_hash(seed_base + 11) * std::f32::consts::TAU;
    let p3 = blood_hash(seed_base + 13) * std::f32::consts::TAU;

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
            let angle = dy.atan2(dx);

            // Multi-harmonic edge irregularity so the pool never looks geometric.
            let warp = 0.09 * (angle * 3.0 + p1).sin()
                + 0.06 * (angle * 5.0 + p2).cos()
                + 0.04 * (angle * 9.0 + p3).sin()
                + 0.025 * (angle * 15.0 + p1 * 1.7).cos();

            // Distance field to main multi-lobe pool (negative inside, 0 at boundary).
            let mut pool_d = 10.0_f32;
            for &(cx, cy, rx, ry, rot) in &lobes {
                let (s, c) = rot.sin_cos();
                let lx = (dx - cx) * c + (dy - cy) * s;
                let ly = -(dx - cx) * s + (dy - cy) * c;
                let d = ((lx / rx).powi(2) + (ly / ry).powi(2)).sqrt() - 1.0 + warp;
                pool_d = pool_d.min(d);
            }

            // Radiating splatter streaks/tendrils.
            let mut tendril_mask = 0.0_f32;
            for &(ang, len, width) in &tendrils {
                let (s, c) = ang.sin_cos();
                let along = dx * c + dy * s;
                let perp = (-dx * s + dy * c).abs();
                if along > 0.10 && along < len {
                    let t = (along - 0.10) / (len - 0.10);
                    // Taper toward the tip with a slight bulbous droplet bead at the end.
                    let tip_bead =
                        1.0 + 0.35 * smoothstep(0.72, 0.92, t) * (1.0 - smoothstep(0.92, 1.0, t));
                    let half_w = width * (1.0 - 0.72 * t) * tip_bead;
                    let tip_fade = 1.0 - smoothstep(len - 0.045, len, along);
                    let edge = 1.0 - smoothstep(half_w * 0.55, half_w + 0.015, perp);
                    tendril_mask = tendril_mask.max(edge * tip_fade);
                }
            }

            // Satellite droplets elongated radially along impact trajectory.
            let mut drop_mask = 0.0_f32;
            for &(cx, cy, rmaj, rmin, ang) in &droplets {
                let (s, c) = ang.sin_cos();
                let lx = (dx - cx) * c + (dy - cy) * s;
                let ly = -(dx - cx) * s + (dy - cy) * c;
                let d = ((lx / rmaj).powi(2) + (ly / rmin).powi(2)).sqrt();
                if d < 1.25 {
                    let m = 1.0 - smoothstep(0.72, 1.08, d);
                    drop_mask = drop_mask.max(m);
                }
            }

            let pool_mask = 1.0 - smoothstep(-0.06, 0.05, pool_d);
            let outer_fade = 1.0 - smoothstep(0.84, 0.94, r);
            let coverage = pool_mask.max(tendril_mask * 0.95).max(drop_mask * 0.92) * outer_fade;

            if coverage <= 0.01 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            // Organic liquid shading: very dark coagulated core with scorched/clotted flecks,
            // deep venous crimson mid-body, and restrained dark-wet outer droplets (never pink).
            let mottle = 0.5
                + 0.25 * (dx * 13.0 + p1).sin() * (dy * 11.0 + p2).cos()
                + 0.25 * ((dx + dy) * 19.0 + p3).sin();
            let char_speck = ((dx * 29.0 + p2).sin() * (dy * 23.0 - p1).cos()).max(0.0);
            let char_darken = smoothstep(0.68, 0.92, char_speck) * 0.52;
            let core_depth = (1.0 - smoothstep(0.0, 0.48, r)) * pool_mask;
            let rim_factor = (1.0 - core_depth).clamp(0.0, 1.0);
            let base_red = 46.0 + rim_factor * 38.0 + drop_mask * 10.0 + (mottle - 0.5) * 14.0;
            let red = (base_red * (1.0 - char_darken)).clamp(18.0, 96.0) as u8;
            let green = (2.0 + rim_factor * 3.0 + drop_mask * 1.5).clamp(1.0, 6.0) as u8;
            let blue = (2.0 + rim_factor * 2.5 + drop_mask * 1.0).clamp(1.0, 5.0) as u8;
            let alpha = (coverage * (238.0 + core_depth * 14.0)).clamp(0.0, 252.0) as u8;
            data.extend_from_slice(&[red, green, blue, alpha]);
        }
    }

    build_decal_image(SIZE, SIZE, data)
}

/// Builds a crisp `128x128` production-grade procedural fallback texture for `kind` so decals
/// never render as flat blocks or low-res `32x32` placeholders when VFS art is absent (#332).
#[must_use]
pub(super) fn procedural_decal_image(kind: DecalKind) -> Image {
    if kind == DecalKind::Blood {
        return procedural_blood_decal_image(0);
    }
    const SIZE: u32 = 128;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            let angle = dy.atan2(dx);
            let grit =
                0.5 + 0.25 * (dx * 27.0 + dy * 13.0).sin() + 0.25 * (dx * 19.0 - dy * 31.0).cos();
            let px = match kind {
                DecalKind::BulletHole => {
                    let jitter = 0.08 * (angle * 7.0).sin()
                        + 0.05 * (angle * 13.0 + 0.6).cos()
                        + 0.03 * (angle * 21.0 - 0.4).sin();
                    let eff_r = r + jitter;
                    let cracks = (angle * 6.0 + 0.4 * r).cos().abs().powf(18.0)
                        * (1.0 - smoothstep(0.32, 0.90, r));
                    let pit = 1.0 - smoothstep(0.24, 0.40, eff_r);
                    let spall = (1.0 - smoothstep(0.38, 0.82, eff_r)) * (0.78 + 0.22 * grit);
                    let alpha =
                        (pit.max(spall * 0.88).max(cracks * 0.72) * 244.0).clamp(0.0, 248.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else {
                        let tone = 16.0 + (1.0 - pit) * (46.0 + grit * 26.0) - cracks * 20.0;
                        let v = tone.clamp(10.0, 108.0) as u8;
                        [v, v.saturating_sub(2), v.saturating_sub(5), alpha]
                    }
                }
                DecalKind::BulletHoleWood => {
                    // Elongated splintered wood-grain tear along horizontal fibers.
                    let grain = (dy * 34.0 + 0.9 * (dx * 6.0).sin()).sin() * 0.5 + 0.5;
                    let stretched = ((dx * 0.85).powi(2) + (dy * 1.35).powi(2)).sqrt();
                    let jitter = 0.09 * (angle * 9.0).sin() + 0.04 * grain;
                    let eff_r = stretched + jitter;
                    let pit = 1.0 - smoothstep(0.22, 0.36, eff_r);
                    let tear = (1.0 - smoothstep(0.34, 0.86, eff_r)) * (0.7 + 0.3 * grain);
                    let alpha = (pit.max(tear * 0.9) * 242.0).clamp(0.0, 246.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else {
                        let base = 1.0 - pit;
                        let r_c = (18.0 + base * (56.0 + grain * 24.0)).clamp(12.0, 110.0) as u8;
                        let g_c = (12.0 + base * (36.0 + grain * 18.0)).clamp(8.0, 78.0) as u8;
                        let b_c = (8.0 + base * (20.0 + grain * 10.0)).clamp(6.0, 48.0) as u8;
                        [r_c, g_c, b_c, alpha]
                    }
                }
                DecalKind::BulletHoleMetal => {
                    let jitter = 0.05 * (angle * 9.0).cos() + 0.03 * (angle * 17.0 + 0.5).sin();
                    let eff_r = r + jitter;
                    let hole = 1.0 - smoothstep(0.26, 0.36, eff_r);
                    let burr =
                        smoothstep(0.30, 0.42, eff_r) * (1.0 - smoothstep(0.46, 0.66, eff_r));
                    let halo = (1.0 - smoothstep(0.56, 0.86, eff_r)) * 0.55;
                    let alpha = (hole.max(burr * 0.95).max(halo) * 246.0).clamp(0.0, 248.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else {
                        let sheen = burr * (132.0 + grit * 44.0);
                        let dark = 14.0 + (1.0 - hole) * 26.0;
                        let r_c = (dark + sheen * 0.96).clamp(10.0, 210.0) as u8;
                        let g_c = (dark + sheen * 1.00).clamp(10.0, 216.0) as u8;
                        let b_c = (dark + 4.0 + sheen * 1.06).clamp(12.0, 226.0) as u8;
                        [r_c, g_c, b_c, alpha]
                    }
                }
                DecalKind::BulletHoleGlass => {
                    let radial = (angle * 7.0 + 0.25 * (r * 9.0).sin())
                        .cos()
                        .abs()
                        .powf(28.0)
                        * (1.0 - smoothstep(0.18, 0.94, r));
                    let web_ring = ((r * 15.0 + 0.6 * (angle * 7.0).sin()).sin().abs()).powf(18.0)
                        * smoothstep(0.18, 0.26, r)
                        * (1.0 - smoothstep(0.55, 0.82, r));
                    let core = 1.0 - smoothstep(0.12, 0.20, r);
                    let frost = (1.0 - smoothstep(0.16, 0.34, r)) * 0.65;
                    let crack_m = radial.max(web_ring * 0.72);
                    let alpha =
                        (core.max(crack_m * 0.92).max(frost) * 238.0).clamp(0.0, 244.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else if core > 0.6 {
                        [18, 22, 26, alpha]
                    } else {
                        [218, 228, 238, alpha]
                    }
                }
                DecalKind::ScorchMark => {
                    let wobble = 0.08 * (angle * 5.0).sin()
                        + 0.05 * (angle * 11.0 - 0.7).cos()
                        + 0.03 * (angle * 19.0).sin();
                    let streaks = 0.82 + 0.18 * (angle * 12.0 + 0.4).sin().abs();
                    let eff_r = (r + wobble).clamp(0.0, 1.0);
                    let core = (1.0 - eff_r * eff_r).max(0.0).powf(2.1) * streaks;
                    let alpha = (core * (0.86 + 0.14 * grit) * 232.0).clamp(0.0, 238.0) as u8;
                    if alpha <= 2 {
                        [0, 0, 0, 0]
                    } else {
                        let ash = (12.0 + (1.0 - core) * 18.0 + grit * 8.0).clamp(8.0, 42.0) as u8;
                        [ash, ash.saturating_sub(2), ash.saturating_sub(4), alpha]
                    }
                }
                DecalKind::Footprint => {
                    // Detailed combat-boot sole + heel silhouette with tread lugs.
                    let heel = ((dx * 2.35).powi(2) + ((dy + 0.44) * 3.1).powi(2)).sqrt();
                    let sole = ((dx * 1.95).powi(2) + ((dy - 0.24) * 2.15).powi(2)).sqrt();
                    let d = heel.min(sole);
                    if d > 0.96 {
                        [0, 0, 0, 0]
                    } else {
                        let edge = 1.0 - smoothstep(0.68, 0.96, d);
                        let tread = 0.72 + 0.28 * ((dy * 26.0).sin() * 0.5 + 0.5);
                        let a = (edge * tread * 168.0).clamp(0.0, 178.0) as u8;
                        [38, 33, 28, a]
                    }
                }
                DecalKind::Blood => unreachable!("handled by procedural_blood_decal_image"),
            };
            data.extend_from_slice(&px);
        }
    }
    build_decal_image(SIZE, SIZE, data)
}

/// Maximum accepted width or height for untrusted VFS decal images (#360).
pub(super) const MAX_DECAL_IMAGE_DIM: u32 = 4096;

pub(super) fn validate_decal_image_dims(width: u32, height: u32, byte_len: usize) -> bool {
    if width == 0 || height == 0 || width > MAX_DECAL_IMAGE_DIM || height > MAX_DECAL_IMAGE_DIM {
        return false;
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        == Some(byte_len)
}

pub(super) fn load_vfs_image_candidate(
    candidate: &str,
    kind: DecalKind,
    vfs: &MapVfsResource,
    images: &mut Assets<Image>,
) -> Option<Handle<Image>> {
    let resolved = resolve_image_path(candidate, |p| vfs.vfs.exists(p))?;
    let bytes = vfs.vfs.read_bytes(&resolved).ok()?;
    let mut rgba = decode_rgba(&bytes, &resolved)?;
    let (width, height) = rgba.dimensions();
    if !validate_decal_image_dims(width, height, rgba.as_raw().len()) {
        return None;
    }
    prepare_decal_rgba(&mut rgba, kind);
    let raw = rgba.into_raw();
    if !validate_decal_image_dims(width, height, raw.len()) {
        return None;
    }
    Some(images.add(build_decal_image(width, height, raw)))
}

pub(super) fn load_vfs_decal_texture(
    kind: DecalKind,
    vfs: &MapVfsResource,
    images: &mut Assets<Image>,
) -> Option<Handle<Image>> {
    for candidate in kind.vfs_candidates() {
        if let Some(handle) = load_vfs_image_candidate(candidate, kind, vfs, images) {
            return Some(handle);
        }
    }
    None
}
