//! Deterministic scatter of trees, rocks and bushes over the Iron Valley terrain.
//!
//! Forest groves and open woodland follow a low-frequency noise density mask, tree lines and
//! hedges follow the roads, orchards and shrubs gather around farm buildings, and boulders
//! favour slopes, ridges and the mountain rim. Roads, the river bed, HQ / village pads, building
//! plots, fields, bridge approaches and caller-supplied keep-out circles (spawns, vehicle pads,
//! capture points) stay clear. Bases are sunk below the lowest terrain sample under the
//! footprint.

use glam::{Vec2, Vec3};

use super::IRON_VALLEY_HALF_EXTENT as HALF;
use super::props::PropKind;
use super::terrain::{RIVER_WATER_Z, Terrain, channel_depth, river_carve_weight, river_x};
use crate::noise::{SplitMix64, fbm, hash_u32, hash2_unit, smoothstep};

/// Target maximum counts.
pub(super) const MAX_TREES: usize = 2_600;
pub(super) const MAX_ROCKS: usize = 600;
pub(super) const MAX_BUSHES: usize = 800;

/// One scattered prop.
#[derive(Debug, Clone)]
pub(super) struct Scattered {
    pub(super) kind: PropKind,
    pub(super) pos: Vec3,
    pub(super) angles: [f32; 3],
    pub(super) scale: f32,
    priority: u32,
}

/// Forest density mask in roughly `[-1, 1]`.
pub(super) fn forest_mask(x: f32, y: f32) -> f32 {
    fbm(x / 6_800.0 + 3.1, y / 6_800.0 - 1.7, 4, 0.5, 31) * 1.6
        + 0.25 * fbm(x / 1_600.0, y / 1_600.0, 2, 0.5, 32)
}

struct Ctx<'a> {
    t: &'a Terrain,
    keep_out: &'a [(Vec2, f32)],
}

impl Ctx<'_> {
    /// Whether a prop of footprint radius `r` may stand at `p`.
    fn clear(&self, p: Vec2, r: f32, road_margin: f32, max_slope_nz: f32) -> bool {
        let lim = HALF - 600.0;
        if p.x.abs() > lim || p.y.abs() > lim {
            return false;
        }
        if self.t.road_clear.sample(p.x, p.y) < road_margin + r {
            return false;
        }
        if self.t.pad.sample(p.x, p.y) > 0.25 {
            return false;
        }
        if channel_depth(p.x, p.y) > 2.0
            || river_carve_weight(p.x, p.y) > 0.01
            || (p.x - river_x(p.y)).abs() < 420.0 + r
            || self.t.height.sample(p.x, p.y) < RIVER_WATER_Z + 32.0
        {
            return false;
        }
        if self.t.height.normal(p.x, p.y).z < max_slope_nz {
            return false;
        }
        if self.t.plots.iter().any(|pl| pl.obb().contains(p, r + 64.0))
            || self.t.obstacles.iter().any(|o| o.contains(p, r + 48.0))
            || self.t.fields.iter().any(|f| f.obb.contains(p, r + 24.0))
        {
            return false;
        }
        if self.t.bridges.iter().any(|b| {
            let mid = (b.a + b.b) * 0.5;
            (p - mid).length() < (b.b - b.a).length() * 0.5 + 500.0
        }) {
            return false;
        }
        !self
            .keep_out
            .iter()
            .any(|&(c, rad)| (p - c).length() < rad + r)
    }

    /// Lowest terrain height under a disc of radius `r` around `p`.
    fn ground(&self, p: Vec2, r: f32) -> f32 {
        let mut h = self.t.height.sample(p.x, p.y);
        for k in 0..6 {
            let a = k as f32 * std::f32::consts::TAU / 6.0;
            let q = p + Vec2::new(a.cos(), a.sin()) * r;
            h = h.min(self.t.height.sample(q.x, q.y));
        }
        h
    }
}

/// Jittered grid candidates over the whole map: `(point, cell hash)`.
fn jittered(cell: f32, seed: u32) -> impl Iterator<Item = (Vec2, u32)> {
    let n = (2.0 * HALF / cell).ceil() as i32;
    (0..n).flat_map(move |iy| {
        (0..n).map(move |ix| {
            let jx = hash2_unit(ix, iy, seed);
            let jy = hash2_unit(ix, iy, seed ^ 0x5bd1);
            let p = Vec2::new(
                -HALF + (ix as f32 + jx) * cell,
                -HALF + (iy as f32 + jy) * cell,
            );
            let key = ((ix as u32) << 16) ^ (iy as u32) ^ seed.wrapping_mul(0x9e37_79b9);
            (p, hash_u32(key))
        })
    })
}

fn unit(h: u32) -> f32 {
    (h >> 8) as f32 / (1u32 << 24) as f32
}

fn pick_tree(t: &Terrain, p: Vec2, h: u32) -> PropKind {
    let z = t.height.sample(p.x, p.y);
    let nz = t.height.normal(p.x, p.y).z;
    let u = unit(hash_u32(h ^ 0xa5a5));
    let conifer = fbm(p.x / 5_000.0, p.y / 5_000.0, 2, 0.5, 33);
    if z > 1_050.0 || nz < 0.86 || conifer > 0.18 {
        if u < 0.6 {
            PropKind::TreeTall
        } else {
            PropKind::TreeWide
        }
    } else if (p.x - river_x(p.y)).abs() < 2_600.0 && u < 0.55 {
        PropKind::TreeSlim
    } else if u < 0.5 {
        PropKind::TreeRound
    } else if u < 0.85 {
        PropKind::TreeLarge
    } else {
        PropKind::TreeSlim
    }
}

fn tree_radius(kind: PropKind) -> f32 {
    match kind {
        PropKind::TreeLarge => 150.0,
        PropKind::TreeRound => 120.0,
        PropKind::TreeWide => 110.0,
        _ => 80.0,
    }
}

fn push_tree(ctx: &Ctx<'_>, out: &mut Vec<Scattered>, p: Vec2, h: u32) {
    let kind = pick_tree(ctx.t, p, h);
    let scale = 0.75 + 0.6 * unit(hash_u32(h ^ 0x1234));
    let r = tree_radius(kind) * scale * 0.6;
    if !ctx.clear(p, r, 60.0, 0.78) || ctx.t.height.sample(p.x, p.y) > 2_250.0 {
        return;
    }
    // Quarter-turn yaws keep the square trunk hulls axial (6-plane brushes).
    let yaw = (h % 4) as f32 * 90.0;
    let z = ctx.ground(p, 24.0 * scale) - 6.0;
    out.push(Scattered {
        kind,
        pos: p.extend(z),
        angles: [0.0, yaw, 0.0],
        scale: (scale * 100.0).round() / 100.0,
        priority: hash_u32(h ^ 0x7777),
    });
}

fn rock_kind(p: Vec2, h: u32) -> PropKind {
    let u = unit(hash_u32(h ^ 0x0bad));
    if forest_mask(p.x, p.y) > 0.25 || u < 0.25 {
        PropKind::RockMossy
    } else if u < 0.62 {
        PropKind::RockBoulder
    } else {
        PropKind::RockSlab
    }
}

/// Scatter vegetation and rocks. `keep_out` circles `(centre, radius)` stay clear.
pub(super) fn scatter(t: &Terrain, keep_out: &[(Vec2, f32)]) -> Vec<Scattered> {
    let ctx = Ctx { t, keep_out };
    let mut trees = Vec::new();
    // Dense groves.
    for (p, h) in jittered(250.0, 101) {
        let f = forest_mask(p.x, p.y);
        if f > 0.42 && unit(h) < 0.85 {
            push_tree(&ctx, &mut trees, p, h);
        }
    }
    // Open woodland.
    for (p, h) in jittered(720.0, 102) {
        let f = forest_mask(p.x, p.y);
        if f > 0.12 && f <= 0.42 && unit(h) < 0.55 {
            push_tree(&ctx, &mut trees, p, h);
        }
    }
    // Lone field trees.
    for (p, h) in jittered(2_000.0, 103) {
        if unit(h) < 0.45 {
            push_tree(&ctx, &mut trees, p, h);
        }
    }
    // Tree lines along roads.
    let mut rng = SplitMix64::new(0x7ee5);
    for road in &t.roads {
        for side in [-1.0f32, 1.0] {
            let mut i = 0;
            while i < road.points.len() {
                let p = road.points[i];
                let hedge = fbm(p.x / 2_200.0 + side * 7.0, p.y / 2_200.0, 2, 0.5, 34);
                if hedge > 0.12 {
                    let left = road.tangent(i).perp();
                    let q = p + left * side * (road.half_width + rng.range(250.0, 330.0));
                    let salt = ((side as i32 as u32) << 20) ^ (road.name.len() as u32);
                    let h = hash_u32((i as u32) ^ salt);
                    push_tree(&ctx, &mut trees, q, h);
                }
                i += 5;
            }
        }
    }
    // Orchards beside farmhouses.
    for plot in t.plots.iter().filter(|p| p.kind == PropKind::Farmhouse) {
        let yaw = plot.yaw_deg.to_radians();
        let fwd = Vec2::new(yaw.cos(), yaw.sin());
        let left = fwd.perp();
        let origin = plot.center + left * 640.0;
        for gx in 0..5 {
            for gy in 0..4 {
                let q = origin + fwd * ((gx as f32 - 2.0) * 230.0) + left * (gy as f32 * 230.0);
                let h = hash_u32((gx * 7 + gy) as u32 ^ plot.center.x.to_bits());
                if ctx.clear(q, 60.0, 60.0, 0.85) {
                    let z = ctx.ground(q, 20.0) - 6.0;
                    trees.push(Scattered {
                        kind: PropKind::TreeRound,
                        pos: q.extend(z),
                        angles: [0.0, (h % 4) as f32 * 90.0, 0.0],
                        scale: 0.7,
                        priority: hash_u32(h ^ 0x0c4a),
                    });
                }
            }
        }
    }
    thin(&mut trees, MAX_TREES);

    // Rocks on slopes, ridges, rims and in occasional clusters.
    let mut rocks = Vec::new();
    for (p, h) in jittered(520.0, 201) {
        let z = t.height.sample(p.x, p.y);
        let nz = t.height.normal(p.x, p.y).z;
        let cluster = smoothstep(0.22, 0.45, fbm(p.x / 3_000.0, p.y / 3_000.0, 3, 0.5, 35));
        let prob = 0.03
            + 0.55 * smoothstep(0.97, 0.80, nz)
            + 0.35 * smoothstep(800.0, 1_700.0, z)
            + 0.3 * cluster;
        if unit(h) >= prob {
            continue;
        }
        let kind = rock_kind(p, h);
        let scale = 0.6 + unit(hash_u32(h ^ 0x4444)).powf(1.6);
        let r = 110.0 * scale;
        if !ctx.clear(p, r, 80.0, 0.55) {
            continue;
        }
        let z = ctx.ground(p, r * 0.6) - 14.0 * scale;
        let u = unit(hash_u32(h ^ 0x9999));
        let v = unit(hash_u32(h ^ 0x3131));
        rocks.push(Scattered {
            kind,
            pos: p.extend(z),
            angles: [
                ((u - 0.5) * 12.0).round(),
                (unit(hash_u32(h ^ 0x5151)) * 360.0).round(),
                ((v - 0.5) * 12.0).round(),
            ],
            scale: (scale * 100.0).round() / 100.0,
            priority: hash_u32(h ^ 0x2468),
        });
    }
    thin(&mut rocks, MAX_ROCKS);

    // Bushes: forest edges, road verges, around buildings.
    let mut bushes = Vec::new();
    let push_bush = |out: &mut Vec<Scattered>, p: Vec2, h: u32| {
        if !ctx.clear(p, 40.0, 40.0, 0.75) {
            return;
        }
        let kind = if h.is_multiple_of(3) {
            PropKind::BushLow
        } else {
            PropKind::BushRound
        };
        let scale = 0.7 + 0.7 * unit(hash_u32(h ^ 0x6060));
        let z = ctx.ground(p, 30.0 * scale) - 8.0;
        out.push(Scattered {
            kind,
            pos: p.extend(z),
            angles: [0.0, (unit(hash_u32(h ^ 0x7070)) * 360.0).round(), 0.0],
            scale: (scale * 100.0).round() / 100.0,
            priority: hash_u32(h ^ 0x8080),
        });
    };
    for (p, h) in jittered(400.0, 301) {
        let f = forest_mask(p.x, p.y);
        if (0.28..0.5).contains(&f) && unit(h) < 0.3 {
            push_bush(&mut bushes, p, h);
        }
    }
    for road in &t.roads {
        let mut i = 3;
        while i < road.points.len() {
            let h = hash_u32(i as u32 ^ 0x00b0_5b00 ^ road.points.len() as u32);
            if unit(h) < 0.3 {
                let side = if h & 1 == 0 { 1.0 } else { -1.0 };
                let off = road.half_width + 120.0 + unit(h ^ 5) * 80.0;
                let q = road.points[i] + road.tangent(i).perp() * side * off;
                push_bush(&mut bushes, q, h);
            }
            i += 7;
        }
    }
    for (pi, plot) in t.plots.iter().enumerate() {
        if !plot.kind.is_building() {
            continue;
        }
        let half = plot.kind.half_footprint();
        let yaw = plot.yaw_deg.to_radians();
        let fwd = Vec2::new(yaw.cos(), yaw.sin());
        let left = fwd.perp();
        for k in 0..3u32 {
            let h = hash_u32(pi as u32 * 31 + k);
            // Sides and back only (front door faces -left).
            let (along, across) = match k {
                0 => (-(half.x + 90.0), unit(h) * half.y),
                1 => (half.x + 90.0, -unit(h) * half.y * 0.5),
                _ => ((unit(h) - 0.5) * half.x, half.y + 110.0),
            };
            push_bush(&mut bushes, plot.center + fwd * along + left * across, h);
        }
    }
    thin(&mut bushes, MAX_BUSHES);

    let mut all = trees;
    all.extend(rocks);
    all.extend(bushes);
    all
}

/// Deterministically keep at most `max` entries (lowest priority hash first), preserving the
/// original order of the survivors.
fn thin(items: &mut Vec<Scattered>, max: usize) {
    if items.len() <= max {
        return;
    }
    let mut prio: Vec<u32> = items.iter().map(|s| s.priority).collect();
    prio.sort_unstable();
    let cutoff = prio[max - 1];
    let mut kept = 0;
    items.retain(|s| {
        if s.priority <= cutoff && kept < max {
            kept += 1;
            true
        } else {
            false
        }
    });
}
