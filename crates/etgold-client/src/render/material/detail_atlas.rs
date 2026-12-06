//! Shared zero-mean tiled close-up detail atlas (`Q3_DETAIL_ATLAS_TEXTURE_HANDLE`).
//!
//! Synthesizes an 8-tile (`4×2`, `1024×512`) clean-room linear `Rgba8Unorm` micro-detail atlas
//! indexed by `Q3_SURF_*` material category (`0..=7`):
//! - `R`: tangent-space detail normal `dX` (`0.5` = flat, zero-mean)
//! - `G`: tangent-space detail normal `dY` (`0.5` = flat, zero-mean)
//! - `B`: achromatic micro-albedo grain (`0.5` = neutral `1.0x`, strictly zero-mean so original
//!   map color schemes and average brightness never drift)
//! - `A`: micro-roughness delta (`0.5` = neutral `0.0`, strictly zero-mean)
//!
//! Each `256×256` tile packs a `224×224` seamless periodic domain surrounded by a `16px` wrapped
//! border gutter, and every mip level (`256 → 128 → 64 → 32 → 16`) is downsampled per-tile with
//! its own periodic border (`16 → 8 → 4 → 2 → 1 px`) so triplanar `textureSampleGrad` never
//! bleeds across tile edges or shows wrap seams even with clamped base samplers.

use std::f32::consts::TAU;

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::tasks::{AsyncComputeTaskPool, Task};

use crate::render::bsp_loader::{LoadedMapAssets, MapLoadState};
use crate::render::presets::{RenderSettings, VisualPreset};

use super::extension::{
    Q3_SURF_CLOTH, Q3_SURF_DIRT, Q3_SURF_FOLIAGE, Q3_SURF_METAL, Q3_SURF_NEUTRAL, Q3_SURF_SNOW,
    Q3_SURF_STONE, Q3_SURF_WOOD,
};

/// Stable UUID handle for the shared `1024×512` `Rgba8Unorm` close-up detail-map atlas.
pub const Q3_DETAIL_ATLAS_TEXTURE_HANDLE: Handle<Image> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001107");

/// Atlas grid width in material tiles (`4` columns × `2` rows = `8` `Q3_SURF_*` categories).
pub const Q3_DETAIL_ATLAS_COLS: u32 = 4;
/// Atlas grid height in material tiles.
pub const Q3_DETAIL_ATLAS_ROWS: u32 = 2;
/// Full slot edge length (px) including the periodic wrap gutter.
pub const Q3_DETAIL_TILE_SIZE: u32 = 256;
/// Periodic wrap gutter width (px) on each side of a slot (`16px` at mip 0 → `1px` at mip 4).
pub const Q3_DETAIL_TILE_BORDER: u32 = 16;
/// Inner seamless periodic tile edge length (px): `256 - 2 * 16 = 224`.
pub const Q3_DETAIL_TILE_INNER: u32 = Q3_DETAIL_TILE_SIZE - 2 * Q3_DETAIL_TILE_BORDER;
/// Full atlas width (px): `4 × 256 = 1024`.
pub const Q3_DETAIL_ATLAS_WIDTH: u32 = Q3_DETAIL_ATLAS_COLS * Q3_DETAIL_TILE_SIZE;
/// Full atlas height (px): `2 × 256 = 512`.
pub const Q3_DETAIL_ATLAS_HEIGHT: u32 = Q3_DETAIL_ATLAS_ROWS * Q3_DETAIL_TILE_SIZE;
/// Number of bleed-free per-tile mip levels (`256, 128, 64, 32, 16`).
pub const Q3_DETAIL_ATLAS_MIP_LEVELS: u32 = 5;

#[inline]
fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

#[inline]
fn hash2_f32(ix: i32, iy: i32, px: i32, py: i32, seed: u32) -> f32 {
    let wx = ix.rem_euclid(px) as u32;
    let wy = iy.rem_euclid(py) as u32;
    let h = hash_u32(wx.wrapping_mul(374_761_393) ^ wy.wrapping_mul(668_265_263) ^ seed);
    (h & 0x00ff_ffff) as f32 * (1.0 / 16_777_216.0)
}

#[inline]
fn smooth(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Seamless periodic 2D value noise over `[0, 1)^2` with integer frequency `(fx, fy)`.
fn periodic_value(u: f32, v: f32, fx: i32, fy: i32, seed: u32) -> f32 {
    let x = u * fx as f32;
    let y = v * fy as f32;
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let tx = smooth(x - x0 as f32);
    let ty = smooth(y - y0 as f32);

    let a = hash2_f32(x0, y0, fx, fy, seed);
    let b = hash2_f32(x0 + 1, y0, fx, fy, seed);
    let c = hash2_f32(x0, y0 + 1, fx, fy, seed);
    let d = hash2_f32(x0 + 1, y0 + 1, fx, fy, seed);
    let top = a + (b - a) * tx;
    let bot = c + (d - c) * tx;
    top + (bot - top) * ty
}

/// Seamless periodic 2D Worley cellular noise returning `(f1, f2 - f1)` in `[0, ~1.4]`.
fn periodic_worley(u: f32, v: f32, cx: i32, cy: i32, seed: u32) -> (f32, f32) {
    let x = u * cx as f32;
    let y = v * cy as f32;
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;

    let mut d1 = f32::INFINITY;
    let mut d2 = f32::INFINITY;
    for dy in -1..=1 {
        for dx in -1..=1 {
            let jx = hash2_f32(ix + dx, iy + dy, cx, cy, seed ^ 0x1357_9bdf);
            let jy = hash2_f32(ix + dx, iy + dy, cx, cy, seed ^ 0x2468_ace1);
            let px = dx as f32 + 0.12 + jx * 0.76 - fx;
            let py = dy as f32 + 0.12 + jy * 0.76 - fy;
            let dist_sq = px * px + py * py;
            if dist_sq < d1 {
                d2 = d1;
                d1 = dist_sq;
            } else if dist_sq < d2 {
                d2 = dist_sq;
            }
        }
    }
    let f1 = d1.sqrt();
    let f2 = d2.sqrt();
    (f1, (f2 - f1).max(0.0))
}

/// Enforces exact zero-mean and normalizes RMS spread of `buf` to `target_std`, clamping spikes.
fn normalize_zero_mean(buf: &mut [f32], target_std: f32, max_abs: f32) {
    if buf.is_empty() {
        return;
    }
    let inv_n = 1.0 / buf.len() as f32;
    let mean = buf.iter().copied().sum::<f32>() * inv_n;
    for v in buf.iter_mut() {
        *v -= mean;
    }
    let var = buf.iter().map(|&v| v * v).sum::<f32>() * inv_n;
    let std = var.sqrt();
    if std > 1e-6 {
        let scale = target_std / std;
        for v in buf.iter_mut() {
            *v = (*v * scale).clamp(-max_abs, max_abs);
        }
        // Second mean subtraction after clamping so the serialized byte mean stays centered at 0.5.
        let mean2 = buf.iter().copied().sum::<f32>() * inv_n;
        for v in buf.iter_mut() {
            *v = (*v - mean2).clamp(-max_abs, max_abs);
        }
    }
}

#[inline]
fn encode_centered_u8(delta: f32) -> u8 {
    ((delta.clamp(-1.0, 1.0) * 0.5 + 0.5) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Synthesizes one seamless `Q3_DETAIL_TILE_INNER × Q3_DETAIL_TILE_INNER` RGBA8 linear detail tile
/// for surface category `cat`.
fn synthesize_detail_tile(cat: u32) -> Vec<[u8; 4]> {
    let n = Q3_DETAIL_TILE_INNER as usize;
    let inv_n = 1.0 / n as f32;
    let mut height = vec![0.0_f32; n * n];
    let mut rough_extra = vec![0.0_f32; n * n];

    for y in 0..n {
        let v = y as f32 * inv_n;
        let row = y * n;
        for x in 0..n {
            let u = x as f32 * inv_n;
            let (h, r_ext) = match cat {
                Q3_SURF_STONE => {
                    // Chiseled mineral aggregate + Worley micro-pores + sharp hairline micro-ridges.
                    let (w1, e1) = periodic_worley(u, v, 14, 14, 0x101);
                    let (w2, e2) = periodic_worley(u, v, 32, 32, 0x203);
                    let grit = periodic_value(u, v, 56, 56, 0x307) - 0.5;
                    let micro = periodic_value(u, v, 112, 112, 0x409) - 0.5;
                    let pores = -(1.0 - (w2 * 2.1).min(1.0)).powf(2.2) * 0.55;
                    let cracks = (e1.min(0.28) / 0.28) * 0.42 + (e2.min(0.24) / 0.24) * 0.25;
                    let h = cracks + pores + (0.5 - w1) * 0.28 + grit * 0.42 + micro * 0.26;
                    let r = -pores * 0.9 - cracks * 0.5 + grit.abs() * 0.25;
                    (h, r)
                }
                Q3_SURF_WOOD => {
                    // Crisp elongated wood fibers with gentle grain meander + fine vessel pores.
                    let warp = (periodic_value(u, v, 4, 4, 0x501) - 0.5) * 0.045;
                    let uw = (u + warp).rem_euclid(1.0);
                    let fiber0 = periodic_value(uw, v, 36, 4, 0x503) - 0.5;
                    let fiber1 = periodic_value(uw, v, 72, 10, 0x507) - 0.5;
                    let pores = periodic_value(uw, v, 112, 24, 0x50b) - 0.5;
                    let ridge = (uw * 28.0 * TAU + fiber0 * 2.4).sin() * 0.16;
                    let h = fiber0 * 0.55 + fiber1 * 0.42 + pores * 0.28 + ridge;
                    let r = -fiber1 * 0.45 - pores * 0.35;
                    (h, r)
                }
                Q3_SURF_DIRT => {
                    // Crisp fine sand grains & tight mineral gravel aggregate (avoids large
                    // low-frequency Worley blotches up close on beach sand, #213).
                    let (w1, _) = periodic_worley(u, v, 32, 32, 0x601);
                    let (w2, _) = periodic_worley(u, v, 64, 64, 0x607);
                    let pebble1 = (1.0 - (w1 * 1.55).min(1.0)).powf(1.6);
                    let pebble2 = (1.0 - (w2 * 1.65).min(1.0)).powf(1.6);
                    let sand0 = periodic_value(u, v, 84, 84, 0x60d) - 0.5;
                    let sand1 = periodic_value(u, v, 140, 140, 0x613) - 0.5;
                    let h = pebble1 * 0.34 + pebble2 * 0.36 + sand0 * 0.42 + sand1 * 0.34;
                    let r = -pebble2 * 0.35 + sand1 * 0.30;
                    (h, r)
                }
                Q3_SURF_METAL => {
                    // Anisotropic rolled/brushed steel micro-scratches + faint forged pitting.
                    let brush0 = periodic_value(u, v, 6, 48, 0x701) - 0.5;
                    let brush1 = periodic_value(u, v, 14, 96, 0x709) - 0.5;
                    let (pit, _) = periodic_worley(u, v, 24, 24, 0x713);
                    let pits = -(1.0 - (pit * 2.8).min(1.0)).powf(2.4) * 0.35;
                    let h = brush0 * 0.45 + brush1 * 0.42 + pits;
                    let r = -brush1 * 0.65 - pits * 0.9;
                    (h, r)
                }
                Q3_SURF_CLOTH => {
                    // Tight woven canvas/burlap warp-and-weft thread relief.
                    let jitter = (periodic_value(u, v, 12, 12, 0x801) - 0.5) * 0.012;
                    let warp = ((u + jitter) * 56.0 * TAU).sin();
                    let weft = ((v - jitter) * 56.0 * TAU).sin();
                    let twill = ((u + v) * 28.0 * TAU).sin() * 0.22;
                    let fuzz = periodic_value(u, v, 96, 96, 0x809) - 0.5;
                    let h = warp * weft * 0.52 + twill + fuzz * 0.26;
                    let r = -(warp * weft) * 0.40 + fuzz * 0.20;
                    (h, r)
                }
                Q3_SURF_FOLIAGE => {
                    // Organic fine leaf/bark micro-vein & cellular grain.
                    let (_, e1) = periodic_worley(u, v, 22, 22, 0x901);
                    let grain = periodic_value(u, v, 64, 64, 0x907) - 0.5;
                    let h = (e1.min(0.32) / 0.32) * 0.55 + grain * 0.45;
                    let r = -grain * 0.35;
                    (h, r)
                }
                Q3_SURF_SNOW => {
                    // Crisp wind-packed snow clumps + granular ice crystals.
                    let (w1, _) = periodic_worley(u, v, 20, 20, 0xa01);
                    let (w2, _) = periodic_worley(u, v, 48, 48, 0xa07);
                    let wind = periodic_value(u, v, 8, 20, 0xa0d) - 0.5;
                    let h = (0.5 - w1) * 0.36 + (0.5 - w2) * 0.44 + wind * 0.30;
                    let r = (w2 - 0.5) * 0.55 - wind * 0.25;
                    (h, r)
                }
                // `Q3_SURF_NEUTRAL` (plaster / stucco / generic matte architectural surfaces)
                _ => {
                    let (w1, _) = periodic_worley(u, v, 24, 24, 0x001);
                    let pores = -(1.0 - (w1 * 2.3).min(1.0)).powf(2.0) * 0.42;
                    let grain0 = periodic_value(u, v, 36, 36, 0x007) - 0.5;
                    let grain1 = periodic_value(u, v, 88, 88, 0x00d) - 0.5;
                    let h = pores + grain0 * 0.45 + grain1 * 0.38;
                    let r = -pores * 0.75 - grain0 * 0.30;
                    (h, r)
                }
            };
            height[row + x] = h;
            rough_extra[row + x] = r_ext;
        }
    }

    // Center & calibrate height so micro-albedo is strictly zero-mean achromatic.
    normalize_zero_mean(&mut height, 0.28, 0.92);

    // Derive tangent-space slopes from periodic central differences (inherently zero-mean).
    let mut grad_x = vec![0.0_f32; n * n];
    let mut grad_y = vec![0.0_f32; n * n];
    for y in 0..n {
        let ym1 = if y == 0 { n - 1 } else { y - 1 };
        let yp1 = if y + 1 == n { 0 } else { y + 1 };
        let row = y * n;
        let row_m1 = ym1 * n;
        let row_p1 = yp1 * n;
        for x in 0..n {
            let xm1 = if x == 0 { n - 1 } else { x - 1 };
            let xp1 = if x + 1 == n { 0 } else { x + 1 };
            grad_x[row + x] = height[row + xm1] - height[row + xp1];
            grad_y[row + x] = height[row_m1 + x] - height[row_p1 + x];
        }
    }
    normalize_zero_mean(&mut grad_x, 0.34, 0.96);
    normalize_zero_mean(&mut grad_y, 0.34, 0.96);

    // Combine crevice roughness (recesses slightly rougher, ridges slightly smoother) with zero mean.
    let mut rough = vec![0.0_f32; n * n];
    for ((r, &h), &re) in rough.iter_mut().zip(&height).zip(&rough_extra) {
        *r = -h * 0.65 + re * 0.35;
    }
    normalize_zero_mean(&mut rough, 0.28, 0.92);

    let mut pixels = vec![[128_u8; 4]; n * n];
    for (i, px) in pixels.iter_mut().enumerate() {
        *px = [
            encode_centered_u8(grad_x[i]),
            encode_centered_u8(grad_y[i]),
            encode_centered_u8(height[i]),
            encode_centered_u8(rough[i]),
        ];
    }
    pixels
}

/// Downsamples a square `size × size` periodic RGBA8 tile by 2×2 with rounded linear averaging.
fn downsample_tile_2x(src: &[[u8; 4]], size: usize) -> Vec<[u8; 4]> {
    let next = (size / 2).max(1);
    let mut dst = vec![[128_u8; 4]; next * next];
    for y in 0..next {
        let y0 = (y * 2) % size;
        let y1 = (y * 2 + 1) % size;
        for x in 0..next {
            let x0 = (x * 2) % size;
            let x1 = (x * 2 + 1) % size;
            let p00 = src[y0 * size + x0];
            let p10 = src[y0 * size + x1];
            let p01 = src[y1 * size + x0];
            let p11 = src[y1 * size + x1];
            let mut out = [0_u8; 4];
            for (c, ch) in out.iter_mut().enumerate() {
                let sum =
                    u32::from(p00[c]) + u32::from(p10[c]) + u32::from(p01[c]) + u32::from(p11[c]);
                *ch = ((sum + 2) / 4) as u8;
            }
            dst[y * next + x] = out;
        }
    }
    dst
}

#[derive(Clone, Copy)]
struct TileMipLayout {
    atlas_w: usize,
    slot_size: usize,
    border: usize,
    inner_size: usize,
}

/// Writes one periodic `inner × inner` tile into an atlas mip level at `(col, row)` with a
/// `border`-pixel seamless wrap gutter on all four sides.
fn blit_wrapped_tile(
    mip_bytes: &mut [u8],
    layout: TileMipLayout,
    col: usize,
    row: usize,
    tile: &[[u8; 4]],
) {
    let origin_x = col * layout.slot_size;
    let origin_y = row * layout.slot_size;
    let inner_i = layout.inner_size as isize;
    let border_i = layout.border as isize;
    for sy in 0..layout.slot_size {
        let ty = (sy as isize - border_i).rem_euclid(inner_i) as usize;
        let dst_row = (origin_y + sy) * layout.atlas_w + origin_x;
        let src_row = ty * layout.inner_size;
        for sx in 0..layout.slot_size {
            let tx = (sx as isize - border_i).rem_euclid(inner_i) as usize;
            let px = tile[src_row + tx];
            let off = (dst_row + sx) * 4;
            mip_bytes[off..off + 4].copy_from_slice(&px);
        }
    }
}

/// Builds the `1024×512` `Rgba8Unorm` linear close-up detail atlas backing
/// [`Q3_DETAIL_ATLAS_TEXTURE_HANDLE`], complete with 5 bleed-free per-tile mip levels.
#[must_use]
pub fn build_q3_detail_atlas_image() -> Image {
    let categories = [
        Q3_SURF_NEUTRAL,
        Q3_SURF_STONE,
        Q3_SURF_METAL,
        Q3_SURF_WOOD,
        Q3_SURF_DIRT,
        Q3_SURF_CLOTH,
        Q3_SURF_FOLIAGE,
        Q3_SURF_SNOW,
    ];
    let mut tile_mips: Vec<Vec<Vec<[u8; 4]>>> = Vec::with_capacity(categories.len());
    for cat in categories {
        let mut chain = Vec::with_capacity(Q3_DETAIL_ATLAS_MIP_LEVELS as usize);
        let mut cur = synthesize_detail_tile(cat);
        let mut cur_inner = Q3_DETAIL_TILE_INNER as usize;
        chain.push(cur.clone());
        for _ in 1..Q3_DETAIL_ATLAS_MIP_LEVELS {
            cur = downsample_tile_2x(&cur, cur_inner);
            cur_inner = (cur_inner / 2).max(1);
            chain.push(cur.clone());
        }
        tile_mips.push(chain);
    }

    let mut total_bytes = 0usize;
    for mip in 0..Q3_DETAIL_ATLAS_MIP_LEVELS {
        let mw = (Q3_DETAIL_ATLAS_WIDTH >> mip).max(1) as usize;
        let mh = (Q3_DETAIL_ATLAS_HEIGHT >> mip).max(1) as usize;
        total_bytes += mw * mh * 4;
    }
    let mut data = Vec::with_capacity(total_bytes);
    for mip in 0..Q3_DETAIL_ATLAS_MIP_LEVELS as usize {
        let atlas_w = (Q3_DETAIL_ATLAS_WIDTH >> mip).max(1) as usize;
        let atlas_h = (Q3_DETAIL_ATLAS_HEIGHT >> mip).max(1) as usize;
        let layout = TileMipLayout {
            atlas_w,
            slot_size: (Q3_DETAIL_TILE_SIZE >> mip).max(1) as usize,
            border: (Q3_DETAIL_TILE_BORDER >> mip).max(1) as usize,
            inner_size: (Q3_DETAIL_TILE_INNER >> mip).max(1) as usize,
        };
        let mut level = vec![128_u8; atlas_w * atlas_h * 4];
        for (idx, chain) in tile_mips.iter().enumerate() {
            let col = idx % Q3_DETAIL_ATLAS_COLS as usize;
            let row = idx / Q3_DETAIL_ATLAS_COLS as usize;
            blit_wrapped_tile(&mut level, layout, col, row, &chain[mip]);
        }
        data.extend_from_slice(&level);
    }

    let mut image = Image::new_uninit(
        Extent3d {
            width: Q3_DETAIL_ATLAS_WIDTH,
            height: Q3_DETAIL_ATLAS_HEIGHT,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = Q3_DETAIL_ATLAS_MIP_LEVELS;
    image.data = Some(data);
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("q3_detail_atlas_sampler".into()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..Default::default()
    });
    image
}

/// Tracks lazy background generation of the `1024×512` close-up detail atlas so startup never
/// blocks `Plugin::build()` on 4M+ procedural Worley/noise evaluations, and Classic/Low SDR
/// sessions never pay for it at all.
#[derive(Resource, Default)]
struct Q3DetailAtlasState {
    ready: bool,
    task: Option<Task<Image>>,
}

/// Builds a tiny 1×1 neutral (`[128, 128, 128, 128]`) placeholder for
/// [`Q3_DETAIL_ATLAS_TEXTURE_HANDLE`] registered instantaneously during startup.
fn build_q3_detail_atlas_placeholder() -> Image {
    let mut image = Image::new_fill(
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        &[128, 128, 128, 128],
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("q3_detail_atlas_placeholder_sampler".into()),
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

/// Lazily synthesizes the full `1024×512` detail atlas on [`AsyncComputeTaskPool`] once an
/// `ET Gold` map starts loading (never running on Main Menu or Classic/Low SDR).
fn sync_q3_detail_atlas_system(
    mut state: ResMut<Q3DetailAtlasState>,
    settings: Option<Res<RenderSettings>>,
    map_load: Option<Res<MapLoadState>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut images: Option<ResMut<Assets<Image>>>,
) {
    if state.ready {
        return;
    }
    if let Some(task) = state.task.as_mut() {
        let Some(atlas) = bevy::tasks::futures::check_ready(task) else {
            return;
        };
        state.task = None;
        state.ready = true;
        if let Some(images) = images.as_deref_mut() {
            let _ = images.insert(&Q3_DETAIL_ATLAS_TEXTURE_HANDLE, atlas);
        }
        return;
    }
    let needs_atlas = settings
        .as_deref()
        .is_some_and(|s| s.preset == VisualPreset::EtGold)
        && (map_load.as_deref().is_some_and(MapLoadState::is_loading)
            || loaded_map.as_deref().is_some_and(|m| m.bsp.is_some()));
    if !needs_atlas {
        return;
    }
    if let Some(pool) = AsyncComputeTaskPool::try_get() {
        state.task = Some(pool.spawn(async { build_q3_detail_atlas_image() }));
    } else if let Some(images) = images.as_deref_mut() {
        let _ = images.insert(
            &Q3_DETAIL_ATLAS_TEXTURE_HANDLE,
            build_q3_detail_atlas_image(),
        );
        state.ready = true;
    }
}

/// Registers the shared close-up detail atlas placeholder under [`Q3_DETAIL_ATLAS_TEXTURE_HANDLE`]
/// and wires lazy async synthesis so `Plugin::build()` stays instantaneous.
pub fn register_q3_detail_atlas_texture(app: &mut App) {
    if let Some(mut images) = app.world_mut().get_resource_mut::<Assets<Image>>() {
        let _ = images.insert(
            &Q3_DETAIL_ATLAS_TEXTURE_HANDLE,
            build_q3_detail_atlas_placeholder(),
        );
    }
    app.init_resource::<Q3DetailAtlasState>()
        .add_systems(Update, sync_q3_detail_atlas_system);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_atlas_tiles_are_strictly_zero_mean_and_bleed_free() {
        for cat in 0..8 {
            let tile = synthesize_detail_tile(cat);
            assert_eq!(
                tile.len(),
                (Q3_DETAIL_TILE_INNER * Q3_DETAIL_TILE_INNER) as usize
            );
            for ch in 0..4 {
                let sum: f64 = tile.iter().map(|px| f64::from(px[ch])).sum();
                let mean = sum / tile.len() as f64;
                assert!(
                    (mean - 127.5).abs() <= 1.5,
                    "cat {cat} channel {ch} mean drifted from neutral 127.5: {mean:.3}"
                );
            }
            // Verify non-degenerate surface variance (actual detail present).
            let var_b: f64 = tile
                .iter()
                .map(|px| {
                    let d = f64::from(px[2]) - 127.5;
                    d * d
                })
                .sum::<f64>()
                / tile.len() as f64;
            assert!(
                var_b.sqrt() > 12.0,
                "cat {cat} micro-albedo channel has too little contrast"
            );
        }

        let img = build_q3_detail_atlas_image();
        assert_eq!(img.texture_descriptor.size.width, Q3_DETAIL_ATLAS_WIDTH);
        assert_eq!(img.texture_descriptor.size.height, Q3_DETAIL_ATLAS_HEIGHT);
        assert_eq!(
            img.texture_descriptor.mip_level_count,
            Q3_DETAIL_ATLAS_MIP_LEVELS
        );
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba8Unorm);
        assert_eq!(img.data.as_ref().map(Vec::len), Some(2_793_472));
    }
}
