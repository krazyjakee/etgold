//! Iron Valley terrain splat maps and the hill-shaded command map (original data), plus the
//! stock `pak0.pk3` terrain layer textures they blend.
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
    Crater, CrossingKind, Field, Obb, RIVER_WATER_Z, STRONGPOINT_HALF, Terrain, depot_rail_tracks,
    gully_weight, river_beach_weight, river_carve_weight,
};
use crate::noise::{fbm, smoothstep};
use crate::texture::{encode_tga, mix_rgb as mix, rgb_to_rgba as to_rgba, scale_rgb as scale3};

/// Terrain layers in splat channel order: `(material name, stock texture)`.
pub(super) const LAYERS: [(&str, StockTex); 4] = [
    ("ironvalley/dirt", stock::TERRAIN_DIRT),
    ("ironvalley/grass", stock::TERRAIN_GRASS),
    ("ironvalley/rock", stock::TERRAIN_ROCK),
    ("ironvalley/gravel", stock::TERRAIN_GRAVEL),
];
/// Side of every per-tile splat map.
pub(super) const SPLAT_SIZE: u32 = 512;
/// Side of the world-aligned grass density/edge/moisture mask.
pub(super) const GRASS_MAP_SIZE: u32 = 512;
/// Side of the command map image.
pub(super) const COMMAND_MAP_SIZE: u32 = 1024;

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

/// Masonry footprint (the plot includes 24 u of eaves), plus the actual
/// front, rear and side door offsets from the three residential GLBs.
struct Yard {
    walls: Obb,
    kind: PropKind,
}

fn yards(t: &Terrain) -> Vec<Yard> {
    t.plots
        .iter()
        .filter(|p| {
            matches!(
                p.kind,
                PropKind::House | PropKind::Farmhouse | PropKind::Cottage
            )
        })
        .map(|p| {
            let mut walls = p.obb();
            walls.half -= Vec2::splat(24.0);
            Yard {
                walls,
                kind: p.kind,
            }
        })
        .collect()
}

#[derive(Default)]
struct Wear {
    footfall: f32,
    drip: f32,
    verge: f32,
}

fn yard_wear(yards: &[Yard], p: Vec2, noise: f32) -> Wear {
    let mut wear = Wear::default();
    for yard in yards {
        let wall = yard.walls;
        let delta = p - wall.c;
        if delta.length_squared() > 660.0 * 660.0 {
            continue;
        }
        let x = delta.dot(wall.u);
        let y = delta.dot(wall.u.perp());
        let edge = (x.abs() - wall.half.x).max(y.abs() - wall.half.y);
        if !(-36.0..=320.0).contains(&edge) {
            continue;
        }
        // Broader at the step, tapering and bending slightly out into the yard.
        let trail = |across: f32, out: f32, length: f32, bend: f32| {
            let t = (out / length).clamp(0.0, 1.0);
            let d = (across - bend * t * t + noise * 12.0).abs();
            smoothstep(-36.0, 0.0, out)
                * smoothstep(length, length * 0.55, out)
                * smoothstep(72.0 - 18.0 * t, 18.0, d)
        };
        let front = -y - wall.half.y;
        let rear = y - wall.half.y;
        let path = match yard.kind {
            PropKind::Cottage => trail(x + 96.0, front, 228.0, 48.0).max(trail(
                y - 30.0,
                x - wall.half.x,
                156.0,
                -34.0,
            )),
            PropKind::House => {
                trail(x, front, 290.0, -20.0).max(trail(x - 130.0, rear, 174.0, -46.0))
            }
            PropKind::Farmhouse => trail(x + 60.0, front, 308.0, 64.0)
                .max(trail(x - 180.0, front, 230.0, -66.0))
                .max(trail(x - 190.0, rear, 206.0, -38.0)),
            _ => 0.0,
        };
        wear.footfall = wear.footfall.max(path);
        let d = edge + 16.0 * noise;
        wear.drip = wear.drip.max(smoothstep(46.0, 8.0, (d - 20.0).abs()));
        let bank = smoothstep(26.0, 76.0, d) * smoothstep(166.0, 90.0, d);
        wear.verge = wear
            .verge
            .max(bank * smoothstep(-0.38, 0.30, noise + y / 480.0));
    }
    wear
}

/// Normalised layer weights `[dirt, grass, rock, gravel]` at world `(x, y)`.
fn splat_weights(
    t: &Terrain,
    yards: &[Yard],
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

    // Traffic wins over regrowth and runoff. Do not repaint the road core.
    let wear = yard_wear(yards, p2, n2);
    let traffic = wear.footfall * (1.0 - core);
    let wet = wear.drip * (1.0 - core) * (1.0 - traffic);
    let weeds = wear.verge * (1.0 - road) * (1.0 - traffic) * (1.0 - wet);
    dirt += 4.6 * traffic + 3.4 * wet;
    gravel *= 1.0 - 0.68 * wet;
    gravel += 0.9 * traffic;
    grass = (grass + 2.7 * weeds) * (1.0 - 0.97 * traffic) * (1.0 - 0.88 * wet);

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
    let mut yards = yards(t);
    yards.retain(|yard| {
        let offset = yard.walls.c - origin;
        offset.min_element() >= -660.0 && offset.max_element() <= tile_size + 660.0
    });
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
        let w = splat_weights(t, &yards, &fields, &craters, x, y);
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
    let yards = yards(t);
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
        let wear = yard_wear(&yards, p, fbm(x / 260.0, y / 260.0, 2, 0.5, 42));
        let pad_growth = 1.0 - smoothstep(0.18, 0.45, pad);
        growth *= pad_growth.max(0.36 * wear.verge)
            * (1.0 - smoothstep(0.02, 0.40, wear.footfall))
            * (1.0 - wear.drip);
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
    let yards = yards(t);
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
        let w = splat_weights(t, &yards, &fields, &craters, p.x, p.y);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wear_follows_rotated_cottage_doors_and_leaves_the_window_clear() {
        let walls = Obb::new(Vec2::new(100.0, -300.0), Vec2::new(192.0, 160.0), 1.4);
        let yards = [Yard {
            walls,
            kind: PropKind::Cottage,
        }];
        let wear =
            |x: f32, y: f32| yard_wear(&yards, walls.c + walls.u * x + walls.u.perp() * y, 0.0);
        assert!(wear(-96.0, -184.0).footfall > 0.95);
        assert!(wear(216.0, 30.0).footfall > 0.95);
        let sill = wear(80.0, -184.0);
        assert!(sill.footfall < 0.01 && sill.drip > 0.95);
        assert!(wear(80.0, 160.0).footfall < 0.01);
    }
}
