//! Iron Valley terrain splat maps and the hill-shaded command map (original data), plus the
//! stock `pak0.pk3` terrain layer textures they blend (#138).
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
use super::scatter::{Scattered, forest_mask};
use super::stock::{self, StockTex};
use super::terrain::{
    Crater, CrossingKind, Field, RIVER_WATER_Z, STRONGPOINT_HALF, Terrain, depot_rail_tracks,
    gully_weight, river_beach_weight, river_carve_weight,
};
use crate::noise::{fbm, smoothstep};
use crate::texture::encode_tga;

/// Terrain layers in splat channel order: `(material name, stock texture)`.
pub(super) const LAYERS: [(&str, StockTex); 4] = [
    ("iron_valley/dirt", stock::TERRAIN_DIRT),
    ("iron_valley/grass", stock::TERRAIN_GRASS),
    ("iron_valley/rock", stock::TERRAIN_ROCK),
    ("iron_valley/gravel", stock::TERRAIN_GRAVEL),
];
/// Side of every per-tile splat map.
pub(super) const SPLAT_SIZE: u32 = 512;
/// Side of the world-aligned grass density/edge/moisture mask.
pub(super) const GRASS_MAP_SIZE: u32 = 512;
/// Side of the command map image.
pub(super) const COMMAND_MAP_SIZE: u32 = 1024;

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
pub(super) fn splat_weights(
    t: &Terrain,
    fields: &[&Field],
    craters: &[&Crater],
    x: f32,
    y: f32,
) -> [f32; 4] {
    let h = t.height.sample(x, y);
    let nz = t.height.normal(x, y).z;
    let n1 = fbm(x / 900.0, y / 900.0, 3, 0.5, 41);
    let n2 = fbm(x / 260.0, y / 260.0, 2, 0.5, 42);
    let forest = forest_mask(x, y);

    // Craggy grey Alpine rock on steep cliffs (Radar Hill, HQ bluffs, Westbrook ridge, mountain
    // wall) and the high peaks; Alpine meadows survive on the gentler benches up to ~2,400u, with
    // dark forest-floor soil on the lower mountain slopes.
    let high = smoothstep(1_500.0, 2_600.0, h);
    let bench = smoothstep(0.80, 0.90, nz);
    let mut rock = smoothstep(0.90, 0.74, nz) * 2.4 + high * (1.6 - 0.9 * bench);
    rock += smoothstep(0.22, 0.52, n1) * smoothstep(0.96, 0.85, nz) * 0.75;
    rock += smoothstep(0.30, 0.62, n1 + 0.5 * n2) * smoothstep(900.0, 1_600.0, h) * 0.9;
    let lower_slopes = smoothstep(500.0, 900.0, h) * (1.0 - smoothstep(1_500.0, 2_100.0, h));
    let mut dirt = 0.08
        + 0.32 * smoothstep(0.08, 0.50, n1 + 0.35 * n2)
        + 0.28 * smoothstep(0.18, 0.55, forest)
        + 0.45 * lower_slopes * smoothstep(0.93, 0.82, nz);
    let mut grass = 1.15
        - 0.80 * smoothstep(1_250.0, 2_050.0, h) * (1.0 - 0.75 * bench)
        - 0.6 * smoothstep(2_300.0, 2_900.0, h);
    let mut gravel = 0.0;

    // Roads: crisp pale gravel carriageway with worn dirt shoulders. Cut banks of sunken lanes
    // and road cuttings stay earthy/grassy rather than turning to cliff rock.
    let road = t.road.sample(x, y);
    let core = smoothstep(0.32 + 0.18 * n2, 0.72 + 0.18 * n2, t.road_core.sample(x, y));
    gravel += core * 5.2;
    let cut_bank = (road - core).max(0.0) * smoothstep(0.95, 0.80, nz);
    dirt += (road - core).max(0.0) * 1.25 + cut_bank * 1.6;
    grass *= 1.0 - core;
    rock *= (1.0 - 0.85 * core) * (1.0 - 0.8 * smoothstep(0.1, 0.5, road) * (1.0 - high));

    // Riverbanks: pale pebbly shingle along the waterline & bed, earthy bank above it, and bright
    // gravel/shingle beaches on walkable off-ramps so swimmers spot exits immediately.
    let cw = river_carve_weight(x, y);
    let bw = river_beach_weight(x, y);
    if cw > 0.01 {
        let shingle = smoothstep(0.28, 0.70, cw);
        let bank_earth = smoothstep(0.02, 0.24, cw) * (1.0 - smoothstep(0.42, 0.72, cw));
        gravel += shingle * 3.6 + bw * smoothstep(0.04, 0.65, cw) * 2.8;
        rock += cw * 0.45 * (1.0 - 0.55 * bw);
        dirt += bank_earth * (1.85 - 0.65 * bw);
        grass *= 1.0 - (smoothstep(0.08, 0.45, cw) * (1.0 + 0.35 * bw)).min(1.0);
    }

    // Drainage swales: damp earthy floor with washed gravel in the trough.
    let gw = gully_weight(x, y) * smoothstep(180.0, 480.0, t.road_clear.sample(x, y));
    if gw > 0.01 {
        dirt += gw * 1.35;
        gravel += gw * 0.40;
        grass *= 1.0 - 0.55 * gw;
    }

    // Shell craters: blast-churned soil and exposed rock fragments.
    let p2 = Vec2::new(x, y);
    for cr in craters {
        let d = (p2 - cr.center).length() / cr.radius;
        if d < 1.28 {
            let blast = 1.0 - smoothstep(0.55, 1.25, d);
            dirt += blast * 3.4;
            rock += blast * 0.75;
            grass *= 1.0 - 0.88 * blast;
        }
    }

    // Flattened site pads (HQ motor pools, Rail Depot yard, Radar summit, village squares):
    // packed military/town gravel with worn dirt patches.
    let pad = t.pad.sample(x, y) * (1.0 - core);
    if pad > 0.01 {
        gravel += pad * (1.95 + 0.35 * n2);
        dirt += pad * (0.65 + 0.35 * n1);
        grass *= 1.0 - 0.88 * pad;
    }

    // Rectangular plowed dark-brown soil fields & mown pasture plots (concept art 01, 03, 04).
    if let Some((plowed, stripe)) = field_weight(fields, p2) {
        if plowed {
            dirt += 4.8 * (0.72 + 0.28 * stripe);
            gravel += 0.22 * stripe;
            grass *= 0.06;
            rock *= 0.1;
        } else {
            grass += 2.6 * (0.75 + 0.25 * stripe);
            dirt += 0.20 * (1.0 - stripe);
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
    let craters: Vec<&Crater> = t
        .craters
        .iter()
        .filter(|c| {
            let r = c.radius * 1.4 + margin;
            c.center.x + r >= origin.x
                && c.center.x - r <= origin.x + tile_size
                && c.center.y + r >= origin.y
                && c.center.y - r <= origin.y + tile_size
        })
        .collect();
    let texel = tile_size / SPLAT_SIZE as f32;
    let img = RgbaImage::from_fn(SPLAT_SIZE, SPLAT_SIZE, |sx, sy| {
        let x = origin.x + (sx as f32 + 0.5) * texel;
        let y = origin.y + (sy as f32 + 0.5) * texel;
        let w = splat_weights(t, &fields, &craters, x, y);
        // Quantise so channels sum to exactly 255.
        let mut q = w.map(|v| (v * 255.0).floor() as i32);
        let rest = 255 - q.iter().sum::<i32>();
        let max_i = (0..4).max_by(|&a, &b| w[a].total_cmp(&w[b])).unwrap_or(1);
        q[max_i] += rest;
        Rgba(q.map(|v| v.clamp(0, 255) as u8))
    });
    encode_tga(&img)
}

/// World-aligned grass mask TGA (`R` = growth, `G` = edge/verge/skirt, `B` = moisture/shelter).
pub(super) fn build_grass_map(t: &Terrain) -> Vec<u8> {
    let texel = (2.0 * HALF) / GRASS_MAP_SIZE as f32;
    let img = RgbaImage::from_fn(GRASS_MAP_SIZE, GRASS_MAP_SIZE, |sx, sy| {
        let x = -HALF + (sx as f32 + 0.5) * texel;
        let y = -HALF + (sy as f32 + 0.5) * texel;
        let p = Vec2::new(x, y);
        let h = t.height.sample(x, y);
        let nz = t.height.normal(x, y).z;
        let rc = t.road_clear.sample(x, y);
        let pad = t.pad.sample(x, y);
        let cw = river_carve_weight(x, y);
        let bw = river_beach_weight(x, y);
        let gw = gully_weight(x, y);
        let forest = forest_mask(x, y);

        let mut growth = 1.0_f32;
        // Keep roads, paved/gravel HQ & depot pads, river water/shingle, beaches, buildings, and bridges clear.
        growth *= smoothstep(28.0, 88.0, rc);
        growth *= 1.0 - smoothstep(0.18, 0.45, pad);
        growth *= 1.0 - smoothstep(0.08, 0.34, cw);
        growth *= 1.0 - smoothstep(0.25, 0.75, bw) * smoothstep(0.04, 0.28, cw);
        growth *= smoothstep(RIVER_WATER_Z + 8.0, RIVER_WATER_Z + 34.0, h);
        if t.plots.iter().any(|pl| pl.obb().contains(p, 28.0))
            || t.obstacles.iter().any(|o| o.contains(p, 24.0))
            || t.bridges.iter().any(|b| {
                let mid = (b.a + b.b) * 0.5;
                (p - mid).length() < (b.b - b.a).length() * 0.5 + 80.0
            })
        {
            growth = 0.0;
        }

        let mut edge = 0.0_f32;
        if (24.0..=240.0).contains(&rc) {
            edge = edge.max(1.0 - smoothstep(80.0, 240.0, (rc - 90.0).abs()));
        }
        if t.plots
            .iter()
            .any(|pl| !pl.obb().contains(p, 16.0) && pl.obb().contains(p, 160.0))
        {
            edge = edge.max(0.85);
        }
        for f in &t.fields {
            let d = p - f.obb.c;
            let lx = d.dot(f.obb.u).abs() - f.obb.half.x;
            let ly = d.dot(f.obb.u.perp()).abs() - f.obb.half.y;
            let ed = lx.max(ly);
            if ed <= 130.0 && lx <= 130.0 && ly <= 130.0 {
                if ed < -36.0 {
                    // Field interior: bare soil if plowed, trimmed turf if pasture.
                    growth *= if f.plowed { 0.05 } else { 0.72 };
                } else {
                    // Field fence / bocage border: dense verge weeds & wildflowers.
                    edge = edge.max(1.0 - smoothstep(20.0, 130.0, ed.abs()));
                }
            }
        }
        for cr in &t.craters {
            let d = (p - cr.center).length() / cr.radius;
            if d < 1.3 {
                if d < 0.75 {
                    growth *= 0.08;
                } else {
                    edge = edge.max(1.0 - smoothstep(0.05, 0.32, (d - 0.98).abs()));
                }
            }
        }
        // Steep rock-to-grass transition skirt.
        edge = edge.max(smoothstep(0.95, 0.87, nz) * smoothstep(0.70, 0.84, nz) * 0.8);

        let river_moist = smoothstep(0.01, 0.14, cw) * (1.0 - smoothstep(0.28, 0.50, cw)) * 0.95;
        let ridge_dry = smoothstep(700.0, 1_500.0, h) * 0.40;
        let moisture = (0.40 + 0.45 * gw + 0.35 * smoothstep(0.15, 0.55, forest) + river_moist
            - ridge_dry)
            .clamp(0.05, 1.0);

        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        Rgba([q(growth), q(edge), q(moisture), 255])
    });
    encode_tga(&img)
}

/// Command map colour of each splat layer: its stock texture's average, lifted like ET's
/// overbright lightmapped terrain.
fn palette() -> [[f32; 3]; 4] {
    let mut p = LAYERS.map(|(_, t)| scale3(t.avg, 2.5));
    // The lichen rock's warm average reads tan when lifted; show cliffs as the grey they render.
    p[2] = mix(p[2], [0.55, 0.56, 0.54], 0.6);
    p
}

/// Hill-shaded top-down command map (north up) with roads, river, forests, rocks, buildings
/// and bridges. `size` x `size` 24-bit TGA.
pub(super) fn build_command_map(t: &Terrain, props: &[Scattered]) -> Vec<u8> {
    let size = COMMAND_MAP_SIZE;
    let px_world = 2.0 * HALF / size as f32;
    let fields: Vec<&Field> = t.fields.iter().collect();
    let craters: Vec<&Crater> = t.craters.iter().collect();
    let light = Vec3::new(-0.55, 0.6, 0.75).normalize();
    let world_of = |px: f32, py: f32| Vec2::new(-HALF + px * px_world, HALF - py * px_world);
    let pixel_of = |p: Vec2| Vec2::new((p.x + HALF) / px_world, (HALF - p.y) / px_world);
    let palette = palette();

    let mut img = RgbaImage::from_fn(size, size, |px, py| {
        let p = world_of(px as f32 + 0.5, py as f32 + 0.5);
        let w = splat_weights(t, &fields, &craters, p.x, p.y);
        let mut c = [0.0f32; 3];
        for (wi, pal) in w.iter().zip(palette.iter()) {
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
        // Roads and river water surface on top (matching RIVER_WATER_Z).
        let core = t.road_core.sample(p.x, p.y);
        c = mix(c, [0.80, 0.76, 0.64], core * 0.88);
        if h < RIVER_WATER_Z + 10.0 && river_carve_weight(p.x, p.y) > 0.15 {
            let depth_t = smoothstep(RIVER_WATER_Z + 10.0, RIVER_WATER_Z - 40.0, h);
            c = mix(c, [0.24, 0.40, 0.54], depth_t);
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
                PropKind::TreeLarge => 150.0,
                PropKind::TreeRound | PropKind::TreeWide => 120.0,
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
                PropKind::House | PropKind::Church => [0.48, 0.50, 0.50],
                PropKind::Farmhouse => [0.60, 0.54, 0.48],
                PropKind::Cottage | PropKind::Barn => [0.30, 0.25, 0.24],
                PropKind::Bunker | PropKind::HqGarage => [0.50, 0.50, 0.53],
                PropKind::RadarDishLarge | PropKind::RadioMast => [0.36, 0.40, 0.44],
                PropKind::CamoNetCanopy => [0.24, 0.30, 0.18],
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
    for track in depot_rail_tracks() {
        boxes.push((track, [0.34, 0.31, 0.29]));
    }
    // River crossings: pale ford bars, timber footbridges, the weir sill and the wrecked rail
    // bridge drawn across the channel.
    for c in &t.crossings {
        let yaw = c.across.y.atan2(c.across.x);
        let (half, col) = match c.kind {
            CrossingKind::Ford => (Vec2::new(560.0, c.half_width * 0.7), [0.72, 0.69, 0.58]),
            CrossingKind::Footbridge => (Vec2::new(300.0, 56.0), [0.46, 0.36, 0.24]),
            CrossingKind::Weir => (Vec2::new(420.0, 64.0), [0.66, 0.66, 0.64]),
            CrossingKind::WreckedRailBridge => (Vec2::new(520.0, 80.0), [0.30, 0.28, 0.27]),
            CrossingKind::Beach => continue,
        };
        boxes.push((super::terrain::Obb::new(c.center, half, yaw), col));
    }
    // Minor strongpoints: sandbagged olive squares.
    for sp in &t.strongpoints {
        boxes.push((
            super::terrain::Obb::new(sp.center, STRONGPOINT_HALF * 0.55, sp.yaw),
            [0.40, 0.42, 0.24],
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
