//! Reusable top-down hill-shaded command map (TGA) generator for ETGold Worlds (#145).
//!
//! Renders heightfield tiles north-up (`+Y` at row 0) so pixel `(0, 0)` maps to
//! `(world_mins_xy[0], world_maxs_xy[1])`, matching `EgwCommandMap` and `MapCoords`.

use etgold_bsp::{EgwCollisionBrush, EgwSunLight};
use etgold_physics::CONTENTS_SOLID;
use glam::Vec3;
use image::{Rgba, RgbaImage};

use crate::texture::encode_tga;
use crate::world::HeightfieldTileInput;

/// Default side length (in pixels) of auto-generated command map TGAs.
pub const DEFAULT_COMMAND_MAP_SIZE: u32 = 512;

/// Default tactical palette for 4-channel RGBA splat maps (`[dirt, grass, rock, gravel]`).
const SPLAT_PALETTE: [[f32; 3]; 4] = [
    [0.42, 0.33, 0.23],
    [0.32, 0.39, 0.19],
    [0.52, 0.49, 0.44],
    [0.64, 0.60, 0.52],
];

/// Computes the combined world-space XY bounding box (`(mins_xy, maxs_xy)`) of `tiles`.
#[must_use]
pub fn heightfield_bounds_xy(tiles: &[HeightfieldTileInput]) -> Option<([f32; 2], [f32; 2])> {
    if tiles.is_empty() {
        return None;
    }
    let mut mins = [f32::INFINITY; 2];
    let mut maxs = [f32::NEG_INFINITY; 2];
    for tile in tiles {
        mins[0] = mins[0].min(tile.origin_xy[0]);
        mins[1] = mins[1].min(tile.origin_xy[1]);
        maxs[0] = maxs[0].max(tile.origin_xy[0] + tile.tile_size);
        maxs[1] = maxs[1].max(tile.origin_xy[1] + tile.tile_size);
    }
    if mins.iter().chain(maxs.iter()).all(|v| v.is_finite())
        && maxs[0] > mins[0]
        && maxs[1] > mins[1]
    {
        Some((mins, maxs))
    } else {
        None
    }
}

/// Synthesizes a deterministic, north-up (`+Y` top) hill-shaded 24-bit TGA command map from
/// heightfield tiles, optional decoded per-tile splat maps, directional sun lighting, and solid
/// brushwork footprints.
#[must_use]
pub fn generate_command_map_tga(
    tiles: &[HeightfieldTileInput],
    splats: &[Option<RgbaImage>],
    sun: &EgwSunLight,
    brushes: &[EgwCollisionBrush],
    bounds_xy: ([f32; 2], [f32; 2]),
    size: u32,
) -> Vec<u8> {
    let size = size.clamp(16, crate::texture::MAX_TEXTURE_DIM);
    let (mins, maxs) = bounds_xy;
    let span_x = (maxs[0] - mins[0]).max(1.0);
    let span_y = (maxs[1] - mins[1]).max(1.0);

    let (z_min, z_max) = elevation_range(tiles);
    let z_span = (z_max - z_min).max(0.0);
    let light = hillshade_light_dir(sun);

    let mut img = RgbaImage::from_fn(size, size, |px, py| {
        let wx = mins[0] + (px as f32 + 0.5) / size as f32 * span_x;
        let wy = maxs[1] - (py as f32 + 0.5) / size as f32 * span_y;
        let Some((tile_idx, tile, u, v)) = find_tile(tiles, wx, wy) else {
            return to_rgba([0.16, 0.18, 0.16]);
        };
        let h = sample_height(tile, u, v);
        let n = sample_normal(tile, u, v);

        let splat_col = splats
            .get(tile_idx)
            .and_then(Option::as_ref)
            .and_then(|splat| sample_splat_color(splat, u, v));
        let mut c = splat_col.unwrap_or_else(|| elevation_color(h, n.z, z_min, z_span));

        let n_ex = Vec3::new(n.x * 2.5, n.y * 2.5, n.z).normalize_or_zero();
        let ndotl = if n_ex == Vec3::ZERO {
            light.z.max(0.0)
        } else {
            n_ex.dot(light).max(0.0)
        };
        let shade = 0.52 + 0.58 * ndotl;
        c = scale3(c, shade);

        if z_span >= 160.0 {
            let k = h / 160.0;
            let band = 5.0 * (1.0 + (1.0 - n.z) * 5.0).min(3.0);
            if (k - k.round()).abs() * 160.0 < band {
                c = scale3(c, 0.90);
            }
        }
        to_rgba(c)
    });

    // Overlay solid brushwork footprints so bunkers, walls, and bridges are legible overhead.
    for brush in brushes {
        if brush.contents & CONTENTS_SOLID == 0 {
            continue;
        }
        let bw = brush.maxs[0] - brush.mins[0];
        let bh = brush.maxs[1] - brush.mins[1];
        if bw <= 0.0 || bh <= 0.0 || bw > span_x * 0.4 || bh > span_y * 0.4 {
            continue;
        }
        let x0 = (((brush.mins[0] - mins[0]) / span_x) * size as f32).floor() as i32;
        let x1 = (((brush.maxs[0] - mins[0]) / span_x) * size as f32).ceil() as i32;
        let y0 = (((maxs[1] - brush.maxs[1]) / span_y) * size as f32).floor() as i32;
        let y1 = (((maxs[1] - brush.mins[1]) / span_y) * size as f32).ceil() as i32;
        let px0 = x0.clamp(1, size as i32 - 2);
        let px1 = x1.clamp(1, size as i32 - 2);
        let py0 = y0.clamp(1, size as i32 - 2);
        let py1 = y1.clamp(1, size as i32 - 2);
        if px0 > px1 || py0 > py1 {
            continue;
        }
        for py in py0..=py1 {
            for px in px0..=px1 {
                let border = px == px0 || px == px1 || py == py0 || py == py1;
                let col = if border {
                    [0.24, 0.24, 0.24]
                } else {
                    [0.54, 0.52, 0.50]
                };
                img.put_pixel(px as u32, py as u32, to_rgba(col));
            }
        }
    }

    // Crisp 1-pixel frame matching Iron Valley's command map presentation.
    let last = size - 1;
    let frame = to_rgba([0.08, 0.08, 0.08]);
    for i in 0..size {
        img.put_pixel(i, 0, frame);
        img.put_pixel(i, last, frame);
        img.put_pixel(0, i, frame);
        img.put_pixel(last, i, frame);
    }

    encode_tga(&img)
}

fn hillshade_light_dir(sun: &EgwSunLight) -> Vec3 {
    let toward_sun = -Vec3::from_array(sun.direction);
    if toward_sun.is_finite() && toward_sun.length_squared() > 1e-6 {
        let mut dir = toward_sun.normalize();
        if dir.z < 0.25 {
            dir.z = 0.5;
            dir = dir.normalize();
        }
        dir
    } else {
        Vec3::new(0.45, 0.35, 0.82).normalize()
    }
}

fn elevation_range(tiles: &[HeightfieldTileInput]) -> (f32, f32) {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for tile in tiles {
        lo = lo.min(tile.min_z);
        hi = hi.max(tile.max_z);
    }
    if lo.is_finite() && hi.is_finite() && hi >= lo {
        (lo, hi)
    } else {
        (0.0, 0.0)
    }
}

fn find_tile<'a>(
    tiles: &'a [HeightfieldTileInput],
    wx: f32,
    wy: f32,
) -> Option<(usize, &'a HeightfieldTileInput, f32, f32)> {
    for (idx, tile) in tiles.iter().enumerate() {
        let max_x = tile.origin_xy[0] + tile.tile_size;
        let max_y = tile.origin_xy[1] + tile.tile_size;
        if (tile.origin_xy[0]..=max_x).contains(&wx) && (tile.origin_xy[1]..=max_y).contains(&wy) {
            let u = ((wx - tile.origin_xy[0]) / tile.tile_size).clamp(0.0, 1.0);
            let v = ((wy - tile.origin_xy[1]) / tile.tile_size).clamp(0.0, 1.0);
            return Some((idx, tile, u, v));
        }
    }
    None
}

fn sample_splat_color(splat: &RgbaImage, u: f32, v: f32) -> Option<[f32; 3]> {
    let (w, h) = splat.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let sx = ((u.clamp(0.0, 1.0) * (w - 1) as f32).round() as u32).min(w - 1);
    let sy = ((v.clamp(0.0, 1.0) * (h - 1) as f32).round() as u32).min(h - 1);
    let px = splat.get_pixel(sx, sy).0;
    let weights = [
        f32::from(px[0]),
        f32::from(px[1]),
        f32::from(px[2]),
        f32::from(px[3]),
    ];
    let sum: f32 = weights.iter().sum();
    if sum <= 0.0 {
        return None;
    }
    let mut col = [0.0f32; 3];
    for (w_ch, pal) in weights.iter().zip(&SPLAT_PALETTE) {
        let f = w_ch / sum;
        for (dst, src) in col.iter_mut().zip(pal) {
            *dst += f * src;
        }
    }
    Some(col)
}

fn elevation_color(h: f32, normal_z: f32, z_min: f32, z_span: f32) -> [f32; 3] {
    let t = if z_span > 1.0 {
        ((h - z_min) / z_span).clamp(0.0, 1.0)
    } else {
        0.35
    };
    let low = [0.30, 0.39, 0.20];
    let mid = [0.46, 0.44, 0.29];
    let high = [0.60, 0.57, 0.53];
    let base = if t < 0.55 {
        mix(low, mid, t / 0.55)
    } else {
        mix(mid, high, (t - 0.55) / 0.45)
    };
    let slope = ((1.0 - normal_z) * 2.5).clamp(0.0, 1.0);
    mix(base, [0.48, 0.46, 0.43], slope * 0.7)
}

fn grid_height(tile: &HeightfieldTileInput, x: usize, y: usize) -> f32 {
    let res = tile.resolution as usize;
    if res == 0 || tile.samples.is_empty() {
        return tile.min_z;
    }
    let cx = x.min(res - 1);
    let cy = y.min(res - 1);
    let Some(&raw) = tile.samples.get(cy * res + cx) else {
        return tile.min_z;
    };
    tile.min_z + (f32::from(raw) / f32::from(u16::MAX)) * (tile.max_z - tile.min_z)
}

fn sample_height(tile: &HeightfieldTileInput, u: f32, v: f32) -> f32 {
    let res = tile.resolution as usize;
    if res < 2 || tile.samples.len() < res * res {
        return tile.min_z;
    }
    let max_idx = res - 1;
    let fx = u.clamp(0.0, 1.0) * max_idx as f32;
    let fy = v.clamp(0.0, 1.0) * max_idx as f32;
    let x0 = (fx.floor() as usize).min(max_idx);
    let y0 = (fy.floor() as usize).min(max_idx);
    let x1 = (x0 + 1).min(max_idx);
    let y1 = (y0 + 1).min(max_idx);
    let tx = (fx - x0 as f32).clamp(0.0, 1.0);
    let ty = (fy - y0 as f32).clamp(0.0, 1.0);
    let h00 = grid_height(tile, x0, y0);
    let h10 = grid_height(tile, x1, y0);
    let h01 = grid_height(tile, x0, y1);
    let h11 = grid_height(tile, x1, y1);
    let hx0 = h00 + (h10 - h00) * tx;
    let hx1 = h01 + (h11 - h01) * tx;
    hx0 + (hx1 - hx0) * ty
}

fn sample_normal(tile: &HeightfieldTileInput, u: f32, v: f32) -> Vec3 {
    if tile.resolution < 2 || !tile.tile_size.is_finite() || tile.tile_size <= 0.0 {
        return Vec3::Z;
    }
    let uc = u.clamp(0.0, 1.0);
    let vc = v.clamp(0.0, 1.0);
    let step = 1.0 / (tile.resolution - 1) as f32;
    let u0 = (uc - step).max(0.0);
    let u1 = (uc + step).min(1.0);
    let v0 = (vc - step).max(0.0);
    let v1 = (vc + step).min(1.0);
    let dx = (u1 - u0) * tile.tile_size;
    let dy = (v1 - v0) * tile.tile_size;
    let dh_dx = if dx > 0.0 {
        (sample_height(tile, u1, vc) - sample_height(tile, u0, vc)) / dx
    } else {
        0.0
    };
    let dh_dy = if dy > 0.0 {
        (sample_height(tile, uc, v1) - sample_height(tile, uc, v0)) / dy
    } else {
        0.0
    };
    let n = Vec3::new(-dh_dx, -dh_dy, 1.0).normalize_or_zero();
    if n == Vec3::ZERO { Vec3::Z } else { n }
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn scale3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn to_rgba(c: [f32; 3]) -> Rgba<u8> {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgba([q(c[0]), q(c[1]), q(c[2]), 255])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_hillshaded_tga_with_directional_relief() {
        // Sloped west-to-east ridge tile so hill-shading differs across the crest.
        let res = 9u32;
        let mut samples = Vec::with_capacity((res * res) as usize);
        for _y in 0..res {
            for x in 0..res {
                let dist = (x as f32 - 4.0).abs();
                let norm = (1.0 - dist / 4.0).clamp(0.0, 1.0);
                samples.push((norm * f32::from(u16::MAX)).round() as u16);
            }
        }
        let tile = HeightfieldTileInput {
            origin_xy: [-1024.0, -1024.0],
            tile_size: 2048.0,
            min_z: 0.0,
            max_z: 512.0,
            resolution: res,
            samples,
            surface_flags: 0,
            splat_path: None,
            material_layers: Vec::new(),
        };
        let bounds = heightfield_bounds_xy(std::slice::from_ref(&tile)).expect("bounds");
        assert_eq!(bounds, ([-1024.0, -1024.0], [1024.0, 1024.0]));

        let sun = EgwSunLight {
            direction: [0.6, 0.0, -0.8],
            ..EgwSunLight::default()
        };
        let tga = generate_command_map_tga(&[tile], &[], &sun, &[], bounds, 64);
        let decoded = image::load_from_memory_with_format(&tga, image::ImageFormat::Tga)
            .expect("valid tga")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (64, 64));

        // Sun shines from -X toward +X, so the west slope (x=16) is brighter than the east (x=48).
        let west = decoded.get_pixel(16, 32).0;
        let east = decoded.get_pixel(48, 32).0;
        let west_lum = u16::from(west[0]) + u16::from(west[1]) + u16::from(west[2]);
        let east_lum = u16::from(east[0]) + u16::from(east[1]) + u16::from(east[2]);
        assert!(
            west_lum > east_lum,
            "west slope ({west_lum}) should be brighter than east slope ({east_lum})"
        );
    }
}
