//! Original procedural Iron Valley textures: seamless terrain layer textures, per-tile RGBA
//! splat maps and the hill-shaded command map.
//!
//! Splat channel order matches each tile's `material_layers`: `R` dirt, `G` grass, `B` rock,
//! `A` gravel (roads, yards, river bed). Splat texel `(sx, sy)` covers world
//! `origin + ((sx, sy) + 0.5) / size * tile_size` (row 0 at the tile's minimum Y), matching the
//! client's terrain UVs (`u` along +X, `v` along +Y).
//!
//! The command map is a top-down render with north (+Y) up: pixel `(0, 0)` is the world corner
//! `(world_mins_xy.x, world_maxs_xy.y)`, matching `MapCoords::new(top_left, bottom_right)`.

use glam::{Vec2, Vec3};
use image::{Rgba, RgbaImage};

use super::IRON_VALLEY_HALF_EXTENT as HALF;
use super::props::PropKind;
use super::scatter::Scattered;
use super::terrain::{Field, Terrain, channel_depth};
use crate::noise::{fbm, fbm_periodic, hash2_unit, perlin2_periodic, smoothstep};
use crate::texture::encode_tga;

/// Terrain layers in splat channel order.
pub(super) const LAYERS: [&str; 4] = ["dirt", "grass", "rock", "gravel"];
/// Side of every layer texture (seamlessly tileable).
const LAYER_SIZE: u32 = 512;
/// Side of every per-tile splat map.
pub(super) const SPLAT_SIZE: u32 = 512;
/// Side of the command map image.
pub(super) const COMMAND_MAP_SIZE: u32 = 1024;

pub(super) fn material_name(layer: &str) -> String {
    format!("terrain/iron_valley_{layer}")
}

pub(super) fn layer_texture_path(layer: &str) -> String {
    format!("textures/iron_valley/{layer}.tga")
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

/// Tileable pebble field: distance-based stones from one jittered point per cell.
fn pebbles(px: u32, py: u32, cells: u32, seed: u32) -> (f32, f32) {
    let cell = LAYER_SIZE as f32 / cells as f32;
    let fx = px as f32 / cell;
    let fy = py as f32 / cell;
    let cx = fx.floor() as i32;
    let cy = fy.floor() as i32;
    let mut best = f32::INFINITY;
    let mut tone = 0.0;
    for dy in -1..=1 {
        for dx in -1..=1 {
            let gx = (cx + dx).rem_euclid(cells as i32);
            let gy = (cy + dy).rem_euclid(cells as i32);
            let jx = hash2_unit(gx, gy, seed);
            let jy = hash2_unit(gx, gy, seed ^ 0x77);
            let r = 0.25 + 0.3 * hash2_unit(gx, gy, seed ^ 0x99);
            let d = Vec2::new(
                cx as f32 + dx as f32 + jx - fx,
                cy as f32 + dy as f32 + jy - fy,
            )
            .length()
                / r;
            if d < best {
                best = d;
                tone = hash2_unit(gx, gy, seed ^ 0x55);
            }
        }
    }
    (best, tone)
}

fn layer_pixel(layer: &str, px: u32, py: u32) -> [f32; 3] {
    let u = px as f32 / LAYER_SIZE as f32;
    let v = py as f32 / LAYER_SIZE as f32;
    let grain = hash2_unit(px as i32, py as i32, 5) - 0.5;
    match layer {
        "grass" => {
            let n = fbm_periodic(u * 8.0, v * 8.0, 4, 0.55, 8, 61);
            let dry = smoothstep(0.15, 0.5, fbm_periodic(u * 3.0, v * 3.0, 3, 0.5, 3, 62));
            let blades = perlin2_periodic(u * 128.0, v * 32.0, 32, 63).abs();
            let base = mix([0.27, 0.40, 0.15], [0.38, 0.50, 0.20], n * 0.8 + 0.5);
            let c = mix(base, [0.52, 0.50, 0.26], dry * 0.55);
            scale3(c, 0.9 + 0.18 * blades + grain * 0.12)
        }
        "dirt" => {
            let n = fbm_periodic(u * 6.0, v * 6.0, 4, 0.5, 6, 71);
            let (d, tone) = pebbles(px, py, 40, 72);
            let base = mix([0.36, 0.27, 0.18], [0.48, 0.37, 0.25], n * 0.8 + 0.5);
            let c = if d < 1.0 {
                mix(base, [0.55, 0.50, 0.44], 0.35 + tone * 0.4)
            } else {
                base
            };
            scale3(c, 0.95 + grain * 0.12)
        }
        "rock" => {
            // Periodic domain warp keeps the texture seamless while breaking up the cracks.
            let wu = u + 0.06 * fbm_periodic(u * 4.0, v * 4.0, 3, 0.5, 4, 84);
            let wv = v + 0.06 * fbm_periodic(u * 4.0 + 5.2, v * 4.0 + 1.3, 3, 0.5, 4, 85);
            let n = fbm_periodic(wu * 5.0, wv * 5.0, 5, 0.55, 5, 81);
            let c1 = 1.0 - perlin2_periodic(wu * 9.0, wv * 9.0, 9, 82).abs();
            let c2 = 1.0 - perlin2_periodic(wu * 23.0, wv * 23.0, 23, 86).abs();
            let mask = smoothstep(-0.1, 0.3, fbm_periodic(u * 3.0, v * 3.0, 2, 0.5, 3, 87));
            let crack =
                smoothstep(0.955, 0.995, c1) * 0.3 * mask + smoothstep(0.96, 0.995, c2) * 0.18;
            let lichen = smoothstep(0.35, 0.55, fbm_periodic(u * 9.0, v * 9.0, 3, 0.5, 9, 83));
            let base = mix([0.40, 0.39, 0.37], [0.57, 0.56, 0.53], n * 0.9 + 0.5);
            let c = mix(base, [0.46, 0.48, 0.30], lichen * 0.35);
            scale3(c, (1.0 - crack) * (0.95 + grain * 0.1))
        }
        _ => {
            // Gravel: dense pebbles on a dusty bed.
            let (d, tone) = pebbles(px, py, 96, 91);
            let n = fbm_periodic(u * 4.0, v * 4.0, 3, 0.5, 4, 92);
            let bed = mix([0.46, 0.42, 0.35], [0.56, 0.52, 0.45], n * 0.8 + 0.5);
            let c = if d < 1.0 {
                mix([0.52, 0.50, 0.46], [0.70, 0.67, 0.60], tone)
            } else {
                scale3(bed, 0.8)
            };
            let shade = if d < 1.0 { 1.0 - d * d * 0.25 } else { 1.0 };
            scale3(c, shade * (0.95 + grain * 0.1))
        }
    }
}

/// Seamless `512²` TGA layer textures `(vfs_path, bytes)` in [`LAYERS`] order.
pub(super) fn build_layer_textures() -> Vec<(String, Vec<u8>)> {
    LAYERS
        .iter()
        .map(|&layer| {
            let img = RgbaImage::from_fn(LAYER_SIZE, LAYER_SIZE, |x, y| {
                to_rgba(layer_pixel(layer, x, y))
            });
            (layer_texture_path(layer), encode_tga(&img))
        })
        .collect()
}

fn field_weight(fields: &[&Field], p: Vec2) -> Option<(bool, f32)> {
    for f in fields {
        if f.obb.contains(p, 0.0) {
            let d = p - f.obb.c;
            let along = d.dot(f.obb.u);
            // Furrows / mown stripes.
            let stripe = (along / 48.0 * std::f32::consts::PI).sin() * 0.5 + 0.5;
            return Some((f.plowed, stripe));
        }
    }
    None
}

/// Normalised layer weights `[dirt, grass, rock, gravel]` at world `(x, y)`.
pub(super) fn splat_weights(t: &Terrain, fields: &[&Field], x: f32, y: f32) -> [f32; 4] {
    let h = t.height.sample(x, y);
    let nz = t.height.normal(x, y).z;
    let n1 = fbm(x / 900.0, y / 900.0, 3, 0.5, 41);
    let n2 = fbm(x / 260.0, y / 260.0, 2, 0.5, 42);
    let mut rock = smoothstep(0.88, 0.72, nz) * 1.6 + smoothstep(1_500.0, 2_300.0, h) * 0.9;
    rock += smoothstep(0.25, 0.55, n1) * smoothstep(0.97, 0.86, nz) * 0.6;
    let mut dirt = 0.12 + 0.45 * smoothstep(0.0, 0.45, n1 + 0.35 * n2);
    let mut grass = 1.0 - 0.75 * smoothstep(1_300.0, 2_100.0, h);
    let mut gravel = 0.0;

    let road = t.road.sample(x, y);
    let core = smoothstep(0.35 + 0.2 * n2, 0.75 + 0.2 * n2, t.road_core.sample(x, y));
    gravel += core * 4.0;
    dirt += (road - core).max(0.0) * 0.8;
    grass *= 1.0 - core;

    let ch = (channel_depth(x, y) / 150.0).clamp(0.0, 1.0);
    gravel += smoothstep(0.25, 0.85, ch) * 2.5;
    rock += ch * 0.5;
    dirt += smoothstep(0.0, 0.3, ch) * 0.6;
    grass *= 1.0 - ch;

    let pad = t.pad.sample(x, y) * (1.0 - core);
    dirt += pad * (0.9 + 0.4 * n2);
    gravel += pad * 0.35;
    grass *= 1.0 - 0.7 * pad;

    if let Some((plowed, stripe)) = field_weight(fields, Vec2::new(x, y)) {
        if plowed {
            dirt += 2.0 * (0.6 + 0.4 * stripe);
            grass *= 0.2 + 0.3 * stripe;
        } else {
            grass += 0.8 * stripe;
        }
    }

    let w = [
        dirt.max(0.0),
        grass.max(0.0),
        rock.max(0.0),
        gravel.max(0.0),
    ];
    let sum = w.iter().sum::<f32>().max(1e-4);
    w.map(|v| v / sum)
}

/// RGBA splat map TGA for the tile with world `origin` and side `tile_size`.
pub(super) fn build_splat(t: &Terrain, origin: Vec2, tile_size: f32) -> Vec<u8> {
    let margin = 200.0;
    let fields: Vec<&Field> = t
        .fields
        .iter()
        .filter(|f| {
            let r = f.obb.half.length() + margin;
            f.obb.c.x + r >= origin.x
                && f.obb.c.x - r <= origin.x + tile_size
                && f.obb.c.y + r >= origin.y
                && f.obb.c.y - r <= origin.y + tile_size
        })
        .collect();
    let texel = tile_size / SPLAT_SIZE as f32;
    let img = RgbaImage::from_fn(SPLAT_SIZE, SPLAT_SIZE, |sx, sy| {
        let x = origin.x + (sx as f32 + 0.5) * texel;
        let y = origin.y + (sy as f32 + 0.5) * texel;
        let w = splat_weights(t, &fields, x, y);
        // Quantise so channels sum to exactly 255.
        let mut q = w.map(|v| (v * 255.0).floor() as i32);
        let rest = 255 - q.iter().sum::<i32>();
        let max_i = (0..4).max_by(|&a, &b| w[a].total_cmp(&w[b])).unwrap_or(1);
        q[max_i] += rest;
        Rgba(q.map(|v| v.clamp(0, 255) as u8))
    });
    encode_tga(&img)
}

const PALETTE: [[f32; 3]; 4] = [
    [0.50, 0.41, 0.29],
    [0.38, 0.49, 0.25],
    [0.55, 0.54, 0.51],
    [0.70, 0.66, 0.57],
];

/// Hill-shaded top-down command map (north up) with roads, river, forests, rocks, buildings
/// and bridges. `size` x `size` 24-bit TGA.
pub(super) fn build_command_map(t: &Terrain, props: &[Scattered]) -> Vec<u8> {
    let size = COMMAND_MAP_SIZE;
    let px_world = 2.0 * HALF / size as f32;
    let fields: Vec<&Field> = t.fields.iter().collect();
    let light = Vec3::new(-0.55, 0.6, 0.75).normalize();
    let world_of = |px: f32, py: f32| Vec2::new(-HALF + px * px_world, HALF - py * px_world);
    let pixel_of = |p: Vec2| Vec2::new((p.x + HALF) / px_world, (HALF - p.y) / px_world);

    let mut img = RgbaImage::from_fn(size, size, |px, py| {
        let p = world_of(px as f32 + 0.5, py as f32 + 0.5);
        let w = splat_weights(t, &fields, p.x, p.y);
        let mut c = [0.0f32; 3];
        for (wi, pal) in w.iter().zip(PALETTE.iter()) {
            for (ck, pk) in c.iter_mut().zip(pal) {
                *ck += wi * pk;
            }
        }
        let h = t.height.sample(p.x, p.y);
        let n = t.height.normal(p.x, p.y);
        // Exaggerate relief for readability.
        let n_ex = Vec3::new(n.x * 3.0, n.y * 3.0, n.z).normalize();
        let shade = 0.55 + 0.6 * n_ex.dot(light).max(0.0);
        let tint = 0.9 + 0.2 * smoothstep(-200.0, 2_400.0, h);
        c = scale3(c, shade * tint);
        // Subtle 160-unit contours.
        let k = h / 160.0;
        if (k - k.round()).abs() * 160.0 < 6.0 * (1.0 + (1.0 - n.z) * 6.0).min(3.0) {
            c = scale3(c, 0.9);
        }
        // Roads and water on top.
        let core = t.road_core.sample(p.x, p.y);
        c = mix(c, [0.82, 0.76, 0.60], core * 0.9);
        let ch = channel_depth(p.x, p.y);
        if ch > 30.0 {
            c = mix(c, [0.22, 0.38, 0.55], smoothstep(30.0, 90.0, ch));
        }
        to_rgba(c)
    });

    let mut blend = |x: i32, y: i32, col: [f32; 3], a: f32| {
        let range = 0..size as i32;
        if !range.contains(&x) || !range.contains(&y) {
            return;
        }
        let px = img.get_pixel_mut(x as u32, y as u32);
        let cur = [
            f32::from(px.0[0]) / 255.0,
            f32::from(px.0[1]) / 255.0,
            f32::from(px.0[2]) / 255.0,
        ];
        *px = to_rgba(mix(cur, col, a));
    };

    // Vegetation and rocks as soft dots.
    for s in props {
        let (col, radius, a) = if s.kind.is_tree() {
            let r = match s.kind {
                PropKind::OakSpread => 150.0,
                PropKind::OakRound | PropKind::PineWide => 120.0,
                _ => 90.0,
            };
            ([0.12, 0.24, 0.10], r * s.scale, 0.8)
        } else if matches!(
            s.kind,
            PropKind::RockBoulder | PropKind::RockSlab | PropKind::RockMossy
        ) {
            ([0.62, 0.61, 0.58], 90.0 * s.scale, 0.7)
        } else {
            ([0.20, 0.32, 0.14], 50.0 * s.scale, 0.5)
        };
        let c = pixel_of(s.pos.truncate());
        let r = (radius / px_world).max(0.8);
        let ri = r.ceil() as i32;
        for dy in -ri..=ri {
            for dx in -ri..=ri {
                let d = Vec2::new(dx as f32, dy as f32).length();
                if d <= r {
                    blend(
                        c.x as i32 + dx,
                        c.y as i32 + dy,
                        col,
                        a * (1.0 - (d / r) * 0.4),
                    );
                }
            }
        }
    }

    // Buildings (roof colours with dark outlines) and bridges.
    let mut boxes: Vec<(super::terrain::Obb, [f32; 3])> = t
        .plots
        .iter()
        .map(|p| {
            let col = match p.kind {
                PropKind::House | PropKind::Farmhouse => [0.62, 0.30, 0.20],
                PropKind::Cottage | PropKind::Church => [0.30, 0.31, 0.34],
                PropKind::Barn => [0.50, 0.24, 0.17],
                PropKind::Bunker => [0.55, 0.55, 0.52],
                PropKind::Watchtower | PropKind::Sandbags => [0.42, 0.34, 0.24],
                _ => [0.40, 0.42, 0.43],
            };
            (p.obb(), col)
        })
        .collect();
    for b in &t.bridges {
        let dir = (b.b - b.a).normalize_or_zero();
        boxes.push((
            super::terrain::Obb::new(
                (b.a + b.b) * 0.5,
                Vec2::new((b.b - b.a).length() * 0.5, b.half_width + 24.0),
                dir.y.atan2(dir.x),
            ),
            [0.78, 0.77, 0.74],
        ));
    }
    for (obb, col) in boxes {
        let r = (obb.half.length() / px_world).ceil() as i32 + 1;
        let c = pixel_of(obb.c);
        for dy in -r..=r {
            for dx in -r..=r {
                let x = c.x as i32 + dx;
                let y = c.y as i32 + dy;
                let p = world_of(x as f32 + 0.5, y as f32 + 0.5);
                if obb.contains(p, 0.0) {
                    let edge = !obb.contains(p, -px_world * 0.9);
                    let shade = if edge { scale3(col, 0.45) } else { col };
                    blend(x, y, shade, 1.0);
                }
            }
        }
    }

    // 1-pixel dark frame.
    for i in 0..size as i32 {
        for (x, y) in [(i, 0), (i, size as i32 - 1), (0, i), (size as i32 - 1, i)] {
            blend(x, y, [0.08, 0.08, 0.08], 1.0);
        }
    }
    encode_tga(&img)
}
